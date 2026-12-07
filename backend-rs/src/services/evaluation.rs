//! 評価バッチ（Java: service/EvaluationService.java）。
//! 頻度設定に応じて、毎時 0 分に「分析する」と同じコードベース分析を実行し結果を記録する。

use std::time::Duration;

use chrono::{Datelike, NaiveDateTime, Timelike};
use sqlx::{PgExecutor, PgPool};

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::models::UserEvaluation;
use crate::routes::analytics::analyze_for;

pub const VALID: [&str; 4] = ["OFF", "DAILY", "WEEKLY", "MONTHLY"];
const COLS: &str = "id, user_id, frequency, last_run_at, result_json, updated_at";

pub async fn find<'e, E: PgExecutor<'e>>(ex: E, uid: i64) -> AppResult<Option<UserEvaluation>> {
    Ok(sqlx::query_as::<_, UserEvaluation>(&format!("SELECT {COLS} FROM user_evaluation WHERE user_id = $1"))
        .bind(uid)
        .fetch_optional(ex)
        .await?)
}

pub async fn get_or_create<'c>(tx: &mut sqlx::Transaction<'c, sqlx::Postgres>, uid: i64) -> AppResult<UserEvaluation> {
    if let Some(e) = find(&mut **tx, uid).await? {
        return Ok(e);
    }
    let now = crate::time::db_stamp();
    Ok(sqlx::query_as::<_, UserEvaluation>(&format!(
        "INSERT INTO user_evaluation (user_id, frequency, last_run_at, result_json, updated_at)
         VALUES ($1, 'OFF', NULL, NULL, $2) RETURNING {COLS}"
    ))
    .bind(uid)
    .bind(now)
    .fetch_one(&mut **tx)
    .await?)
}

pub async fn save<'e, E: PgExecutor<'e>>(ex: E, e: &mut UserEvaluation) -> AppResult<()> {
    let now = crate::time::db_stamp();
    sqlx::query("UPDATE user_evaluation SET frequency=$1, last_run_at=$2, result_json=$3, updated_at=$4 WHERE id=$5")
        .bind(&e.frequency)
        .bind(e.last_run_at)
        .bind(&e.result_json)
        .bind(now)
        .bind(e.id)
        .execute(ex)
        .await?;
    e.updated_at = Some(now);
    Ok(())
}

/// 最終実行の先頭ハイライト。
pub fn summary_of(e: &UserEvaluation) -> Option<String> {
    let json = e.result_json.as_deref()?;
    if crate::javafmt::is_blank(json) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    match v.get("highlights")?.as_array()?.first()? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 現在月の分析を計算して結果と最終実行時刻を書き込む。
pub async fn run_into(db: &PgPool, e: &mut UserEvaluation, uid: i64) -> AppResult<()> {
    let today = crate::time::today();
    let result = analyze_for(db, uid, today.year(), today.month() as i32).await?;
    match serde_json::to_string(&result) {
        Ok(s) => e.result_json = Some(s),
        Err(err) => tracing::warn!("評価結果のシリアライズに失敗: {err}"),
    }
    e.last_run_at = Some(crate::time::now());
    Ok(())
}

pub async fn update_frequency(db: &PgPool, uid: i64, frequency: &str) -> AppResult<UserEvaluation> {
    let f = crate::javafmt::trim(frequency).to_uppercase();
    if !VALID.contains(&f.as_str()) {
        return Err(AppError::bad("頻度は OFF / DAILY / WEEKLY / MONTHLY で指定してください。"));
    }
    let mut tx = db.begin().await?;
    let mut e = get_or_create(&mut tx, uid).await?;
    e.frequency = f;
    save(&mut *tx, &mut e).await?;
    tx.commit().await?;
    Ok(e)
}

pub async fn run_now(db: &PgPool, uid: i64) -> AppResult<UserEvaluation> {
    let mut tx = db.begin().await?;
    let mut e = get_or_create(&mut tx, uid).await?;
    run_into(db, &mut e, uid).await?;
    save(&mut *tx, &mut e).await?;
    tx.commit().await?;
    Ok(e)
}

fn is_due(e: &UserEvaluation, now: NaiveDateTime) -> bool {
    if e.frequency == "OFF" {
        return false;
    }
    let Some(last) = e.last_run_at else { return true };
    let hours = (now - last).num_hours();
    match e.frequency.as_str() {
        "DAILY" => hours >= 24,
        "WEEKLY" => hours >= 24 * 7,
        "MONTHLY" => hours >= 24 * 28,
        _ => false,
    }
}

pub async fn run_due_batches(db: &PgPool) -> AppResult<()> {
    let now = crate::time::now();
    let targets = sqlx::query_as::<_, UserEvaluation>(&format!(
        "SELECT {COLS} FROM user_evaluation WHERE frequency <> 'OFF'"
    ))
    .fetch_all(db)
    .await?;
    for mut e in targets {
        if !is_due(&e, now) {
            continue;
        }
        let uid = e.user_id;
        let res = async {
            run_into(db, &mut e, uid).await?;
            save(db, &mut e).await
        }
        .await;
        match res {
            Ok(()) => tracing::info!("評価バッチ実行: userId={}, frequency={}", uid, e.frequency),
            Err(err) => tracing::warn!("評価バッチ失敗: userId={}, {}", uid, err.message()),
        }
    }
    Ok(())
}

/// 毎時 0 分（JST）に評価バッチを回す（Java の `@Scheduled(cron = "0 0 * * * *")`）。
pub fn spawn_scheduler(state: AppState) {
    tokio::spawn(async move {
        loop {
            let now = crate::time::now();
            let secs_into_hour = now.minute() as u64 * 60 + now.second() as u64;
            let wait = 3600 - secs_into_hour;
            tokio::time::sleep(Duration::from_secs(wait.max(1))).await;
            if let Err(e) = run_due_batches(&state.db).await {
                tracing::warn!("評価バッチ失敗: {}", e.message());
            }
        }
    });
}
