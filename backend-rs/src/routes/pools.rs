//! `/pools`（Java: controller/FundPoolController.java, service/FundPoolService.java,
//! service/CardSettlementService.java, service/FixedCostPostingService.java）

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{
    de_opt_bool, de_opt_date, de_opt_decimal, de_opt_i32, de_opt_i64, de_opt_string, path_id, JsonBody, UserId,
    Violations,
};
use crate::javafmt::{is_blank, trim};
use crate::models::{Entry, FundPool, FundTransfer, ENTRY_COLS, POOL_COLS};
use crate::routes::entries::{entry_dtos, EntryResponseDto};
use crate::services::{posting, settlement};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/pools", get(list).post(create))
        .route("/pools/settle", post(settle))
        .route("/pools/transfers", get(list_transfers).post(create_transfer))
        .route("/pools/transfers/{id}", delete(delete_transfer))
        .route("/pools/{id}", patch(update).delete(remove))
        .route("/pools/{id}/entries", get(pool_entries))
}

const DEFAULT_POOL_NAME: &str = "メイン口座";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FundPoolResponseDto {
    id: i64,
    name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    initial_balance: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    balance: Decimal,
    primary: bool,
    sort_order: i32,
    kind: String,
    color: Option<String>,
    closing_day: Option<i32>,
    payment_day: Option<i32>,
    settlement_pool_id: Option<i64>,
    auto_settle: bool,
    settlement_offset_months: i32,
}

fn to_dto(p: FundPool, balance: Decimal) -> FundPoolResponseDto {
    FundPoolResponseDto {
        id: p.id,
        name: p.name,
        initial_balance: p.initial_balance,
        balance,
        primary: p.is_primary,
        sort_order: p.sort_order,
        kind: p.kind,
        color: p.color,
        closing_day: p.closing_day,
        payment_day: p.payment_day,
        settlement_pool_id: p.settlement_pool_id,
        auto_settle: p.auto_settle,
        settlement_offset_months: p.settlement_offset_months,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferResponseDto {
    id: i64,
    from_pool_id: i64,
    from_pool_name: String,
    to_pool_id: i64,
    to_pool_name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    amount: Decimal,
    transfer_date: NaiveDate,
    memo: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct FundPoolRequest {
    #[serde(deserialize_with = "de_opt_string")]
    name: Option<String>,
    #[serde(deserialize_with = "de_opt_decimal")]
    initial_balance: Option<Decimal>,
    #[serde(deserialize_with = "de_opt_bool")]
    primary: Option<bool>,
    #[serde(deserialize_with = "de_opt_string")]
    kind: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    color: Option<String>,
    #[serde(deserialize_with = "de_opt_i32")]
    closing_day: Option<i32>,
    #[serde(deserialize_with = "de_opt_i32")]
    payment_day: Option<i32>,
    #[serde(deserialize_with = "de_opt_i64")]
    settlement_pool_id: Option<i64>,
    #[serde(deserialize_with = "de_opt_bool")]
    auto_settle: Option<bool>,
    #[serde(deserialize_with = "de_opt_i32")]
    settlement_offset_months: Option<i32>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct TransferRequest {
    #[serde(deserialize_with = "de_opt_i64")]
    from_pool_id: Option<i64>,
    #[serde(deserialize_with = "de_opt_i64")]
    to_pool_id: Option<i64>,
    #[serde(deserialize_with = "de_opt_decimal")]
    amount: Option<Decimal>,
    #[serde(deserialize_with = "de_opt_date")]
    transfer_date: Option<NaiveDate>,
    #[serde(deserialize_with = "de_opt_string")]
    memo: Option<String>,
}

// ---------------------------------------------------------------------------
// サービス
// ---------------------------------------------------------------------------

async fn pools_ordered<'e, E: sqlx::PgExecutor<'e>>(ex: E, uid: i64) -> AppResult<Vec<FundPool>> {
    Ok(sqlx::query_as::<_, FundPool>(&format!(
        "SELECT {POOL_COLS} FROM fund_pool WHERE user_id = $1 ORDER BY sort_order ASC, id ASC"
    ))
    .bind(uid)
    .fetch_all(ex)
    .await?)
}

async fn set_primary(tx: &mut Transaction<'_, Postgres>, id: i64, primary: bool) -> AppResult<()> {
    sqlx::query("UPDATE fund_pool SET is_primary = $1, updated_at = $2 WHERE id = $3")
        .bind(primary)
        .bind(crate::time::db_stamp())
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn clear_pool_refs(tx: &mut Transaction<'_, Postgres>, id: i64) -> AppResult<()> {
    sqlx::query("UPDATE entry SET fund_pool_id = NULL WHERE fund_pool_id = $1").bind(id).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM fund_transfer WHERE from_pool_id = $1 OR to_pool_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// プールが無ければ「メイン口座」を作成。あれば重複を自己修復する。ユーザー行をロックして直列化。
async fn ensure_default_pool(tx: &mut Transaction<'_, Postgres>, uid: i64) -> AppResult<()> {
    sqlx::query(r#"SELECT id FROM "user" WHERE id = $1 FOR UPDATE"#).bind(uid).fetch_optional(&mut **tx).await?;
    let mut pools = pools_ordered(&mut **tx, uid).await?;
    if pools.is_empty() {
        let now = crate::time::db_stamp();
        sqlx::query(
            "INSERT INTO fund_pool (user_id, name, initial_balance, is_primary, sort_order, kind, color, closing_day,
                payment_day, settlement_pool_id, auto_settle, settlement_offset_months, created_at, updated_at)
             VALUES ($1, $2, 0, true, 0, 'BANK', NULL, NULL, NULL, NULL, false, 0, $3, $3)",
        )
        .bind(uid)
        .bind(DEFAULT_POOL_NAME)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        return Ok(());
    }
    // 1) 重複した空のメイン口座を集約
    let mut empty_defaults: Vec<i64> = pools
        .iter()
        .filter(|p| p.name == DEFAULT_POOL_NAME && p.initial_balance.is_zero())
        .map(|p| p.id)
        .collect();
    empty_defaults.sort_unstable();
    if empty_defaults.len() > 1 && pools.len() > 1 {
        let mut remaining = pools.len();
        for dup in empty_defaults.iter().skip(1) {
            if remaining <= 1 {
                break;
            }
            clear_pool_refs(tx, *dup).await?;
            sqlx::query("DELETE FROM fund_pool WHERE id = $1").bind(dup).execute(&mut **tx).await?;
            remaining -= 1;
        }
        pools = pools_ordered(&mut **tx, uid).await?;
    }
    // 2) 主口座をちょうど1つに
    let primaries: Vec<i64> = pools.iter().filter(|p| p.is_primary).map(|p| p.id).collect();
    if primaries.len() != 1 {
        let keep = primaries.first().copied().unwrap_or(pools[0].id);
        for p in &pools {
            let should = p.id == keep;
            if p.is_primary != should {
                set_primary(tx, p.id, should).await?;
            }
        }
    }
    Ok(())
}

/// `listPools`: 全プールを計算済み残高付きで返す。
async fn list_pools(db: &PgPool, uid: i64) -> AppResult<Vec<(FundPool, Decimal)>> {
    let mut tx = db.begin().await?;
    ensure_default_pool(&mut tx, uid).await?;
    let pools = pools_ordered(&mut *tx, uid).await?;
    let user_exists: bool = sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "user" WHERE id = $1)"#)
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
    if !user_exists {
        // Java 版は例外でロールバック（自動作成したプールも消える）
        return Err(AppError::bad(format!("ユーザーが見つかりません: {uid}")));
    }
    let primary_id = pools.iter().find(|p| p.is_primary).map(|p| p.id).unwrap_or(pools[0].id);
    let mut balance: HashMap<i64, Decimal> = pools.iter().map(|p| (p.id, p.initial_balance)).collect();

    let sums: Vec<(Option<i64>, String, Option<Decimal>)> = sqlx::query_as(
        "SELECT fund_pool_id, type, SUM(amount) FROM entry WHERE user_id = $1 GROUP BY fund_pool_id, type",
    )
    .bind(uid)
    .fetch_all(&mut *tx)
    .await?;
    for (pool_id, kind, sum) in sums {
        let Some(sum) = sum else { continue };
        let eff = match pool_id {
            Some(p) if balance.contains_key(&p) => p,
            _ => primary_id,
        };
        let cur = balance.get(&eff).copied().unwrap_or(Decimal::ZERO);
        balance.insert(eff, if kind == "INCOME" { cur + sum } else { cur - sum });
    }
    let transfers: Vec<(i64, i64, Decimal)> =
        sqlx::query_as("SELECT from_pool_id, to_pool_id, amount FROM fund_transfer WHERE user_id = $1")
            .bind(uid)
            .fetch_all(&mut *tx)
            .await?;
    for (from, to, amount) in transfers {
        if let Some(b) = balance.get_mut(&from) {
            *b -= amount;
        }
        if let Some(b) = balance.get_mut(&to) {
            *b += amount;
        }
    }
    tx.commit().await?;
    Ok(pools
        .into_iter()
        .map(|p| {
            let b = balance.get(&p.id).copied().unwrap_or(Decimal::ZERO);
            (p, b)
        })
        .collect())
}

async fn find_dto(db: &PgPool, uid: i64, id: i64) -> AppResult<FundPoolResponseDto> {
    list_pools(db, uid)
        .await?
        .into_iter()
        .find(|(p, _)| p.id == id)
        .map(|(p, b)| to_dto(p, b))
        .ok_or_else(|| AppError::bad(format!("口座が見つかりません: {id}")))
}

async fn owned_pool<'e, E: sqlx::PgExecutor<'e>>(ex: E, uid: i64, id: i64) -> AppResult<FundPool> {
    sqlx::query_as::<_, FundPool>(&format!("SELECT {POOL_COLS} FROM fund_pool WHERE id = $1 AND user_id = $2"))
        .bind(id)
        .bind(uid)
        .fetch_optional(ex)
        .await?
        .ok_or_else(|| AppError::bad(format!("口座が見つかりません: {id}")))
}

async fn unset_primary(tx: &mut Transaction<'_, Postgres>, uid: i64) -> AppResult<()> {
    for p in pools_ordered(&mut **tx, uid).await? {
        if p.is_primary {
            set_primary(tx, p.id, false).await?;
        }
    }
    Ok(())
}

fn normalize_kind(kind: Option<&str>) -> String {
    match kind {
        None => "BANK".into(),
        Some(k) => {
            let k = trim(k).to_uppercase();
            if k == "BANK" || k == "CASH" || k == "CARD" {
                k
            } else {
                "BANK".into()
            }
        }
    }
}

fn clean_color(c: &Option<String>) -> Option<String> {
    c.as_deref().filter(|c| !is_blank(c)).map(|c| trim(c).to_string())
}

fn clamp_day(d: i32) -> i32 {
    d.clamp(1, 31)
}

/// カードの引き落とし設定を反映する。CARD 以外はカード用フィールドをクリア。
fn apply_card_settings(p: &mut FundPool, req: &FundPoolRequest) {
    if p.kind != "CARD" {
        p.closing_day = None;
        p.payment_day = None;
        p.settlement_pool_id = None;
        p.auto_settle = false;
        p.settlement_offset_months = 0;
        return;
    }
    if let Some(d) = req.closing_day {
        p.closing_day = Some(clamp_day(d));
    }
    if let Some(d) = req.payment_day {
        p.payment_day = Some(clamp_day(d));
    }
    if let Some(s) = req.settlement_pool_id {
        p.settlement_pool_id = Some(s);
    }
    if let Some(o) = req.settlement_offset_months {
        p.settlement_offset_months = o.max(0);
    }
    if let Some(a) = req.auto_settle {
        let can_auto = p.payment_day.is_some() && p.settlement_pool_id.is_some();
        p.auto_settle = a && can_auto;
    }
}

async fn save_pool(tx: &mut Transaction<'_, Postgres>, p: &FundPool) -> AppResult<()> {
    sqlx::query(
        "UPDATE fund_pool SET name=$1, initial_balance=$2, is_primary=$3, sort_order=$4, kind=$5, color=$6, closing_day=$7,
            payment_day=$8, settlement_pool_id=$9, auto_settle=$10, settlement_offset_months=$11, updated_at=$12
         WHERE id=$13",
    )
    .bind(&p.name)
    .bind(p.initial_balance)
    .bind(p.is_primary)
    .bind(p.sort_order)
    .bind(&p.kind)
    .bind(&p.color)
    .bind(p.closing_day)
    .bind(p.payment_day)
    .bind(p.settlement_pool_id)
    .bind(p.auto_settle)
    .bind(p.settlement_offset_months)
    .bind(crate::time::db_stamp())
    .bind(p.id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// ハンドラ
// ---------------------------------------------------------------------------

async fn list(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<FundPoolResponseDto>>> {
    Ok(Json(list_pools(&st.db, uid).await?.into_iter().map(|(p, b)| to_dto(p, b)).collect()))
}

async fn create(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(req): JsonBody<FundPoolRequest>,
) -> AppResult<(StatusCode, Json<FundPoolResponseDto>)> {
    let name = match &req.name {
        Some(n) if !is_blank(n) => trim(n).to_string(),
        _ => return Err(AppError::bad("口座名を入力してください。")),
    };
    let mut tx = st.db.begin().await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM fund_pool WHERE user_id = $1")
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
    let make_primary = req.primary == Some(true) || count == 0;
    if make_primary {
        unset_primary(&mut tx, uid).await?;
    }
    let now = crate::time::db_stamp();
    let mut p = FundPool {
        id: 0,
        user_id: uid,
        name,
        initial_balance: req.initial_balance.unwrap_or(Decimal::ZERO),
        is_primary: make_primary,
        sort_order: count as i32,
        kind: normalize_kind(req.kind.as_deref()),
        color: clean_color(&req.color),
        closing_day: None,
        payment_day: None,
        settlement_pool_id: None,
        auto_settle: false,
        settlement_offset_months: 0,
        created_at: now,
        updated_at: Some(now),
    };
    apply_card_settings(&mut p, &req);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fund_pool (user_id, name, initial_balance, is_primary, sort_order, kind, color, closing_day,
            payment_day, settlement_pool_id, auto_settle, settlement_offset_months, created_at, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$13) RETURNING id",
    )
    .bind(uid)
    .bind(&p.name)
    .bind(p.initial_balance)
    .bind(p.is_primary)
    .bind(p.sort_order)
    .bind(&p.kind)
    .bind(&p.color)
    .bind(p.closing_day)
    .bind(p.payment_day)
    .bind(p.settlement_pool_id)
    .bind(p.auto_settle)
    .bind(p.settlement_offset_months)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(find_dto(&st.db, uid, id).await?)))
}

async fn update(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    JsonBody(req): JsonBody<FundPoolRequest>,
) -> AppResult<Json<FundPoolResponseDto>> {
    let id = path_id("id", &id)?;
    let mut tx = st.db.begin().await?;
    let mut p = owned_pool(&mut *tx, uid, id).await?;
    if let Some(n) = req.name.as_deref().filter(|n| !is_blank(n)) {
        p.name = trim(n).to_string();
    }
    if let Some(b) = req.initial_balance {
        p.initial_balance = b;
    }
    if req.primary == Some(true) && !p.is_primary {
        unset_primary(&mut tx, uid).await?;
        p.is_primary = true;
    }
    if req.kind.is_some() {
        p.kind = normalize_kind(req.kind.as_deref());
    }
    if req.color.is_some() {
        p.color = clean_color(&req.color);
    }
    apply_card_settings(&mut p, &req);
    save_pool(&mut tx, &p).await?;
    tx.commit().await?;
    Ok(Json(find_dto(&st.db, uid, p.id).await?))
}

async fn settle(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Value>> {
    let posted = posting::apply(&st.db, uid).await?;
    let settled = settlement::apply(&st.db, uid).await?;
    Ok(Json(json!({ "postedFixedCosts": posted, "cardSettlements": settled })))
}

async fn pool_entries(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<Json<Vec<EntryResponseDto>>> {
    let id = path_id("id", &id)?;
    let pool = owned_pool(&st.db, uid, id).await?;
    crate::routes::users::require_user(&st.db, uid, format!("ユーザーが見つかりません: {uid}")).await?;
    let last_settle: Option<NaiveDate> =
        sqlx::query_scalar("SELECT MAX(transfer_date) FROM fund_transfer WHERE auto_card_id = $1")
            .bind(pool.id)
            .fetch_one(&st.db)
            .await?;
    let entries = match last_settle {
        None => sqlx::query_as::<_, Entry>(&format!(
            "SELECT {ENTRY_COLS} FROM entry WHERE user_id = $1 AND fund_pool_id = $2 ORDER BY entry_date DESC, id DESC"
        ))
        .bind(uid)
        .bind(id)
        .fetch_all(&st.db)
        .await?,
        Some(last) => sqlx::query_as::<_, Entry>(&format!(
            "SELECT {ENTRY_COLS} FROM entry WHERE user_id = $1 AND fund_pool_id = $2 AND entry_date > $3
             ORDER BY entry_date DESC, id DESC"
        ))
        .bind(uid)
        .bind(id)
        .bind(last)
        .fetch_all(&st.db)
        .await?,
    };
    Ok(Json(entry_dtos(&st.db, entries).await?))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("id", &id)?;
    let mut tx = st.db.begin().await?;
    let p = owned_pool(&mut *tx, uid, id).await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM fund_pool WHERE user_id = $1")
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
    if count <= 1 {
        return Err(AppError::bad("最後の口座は削除できません。"));
    }
    clear_pool_refs(&mut tx, id).await?;
    sqlx::query("UPDATE fixed_cost SET payment_pool_id = NULL WHERE payment_pool_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE fund_pool SET settlement_pool_id = NULL, auto_settle = false WHERE settlement_pool_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM fund_pool WHERE id = $1").bind(id).execute(&mut *tx).await?;
    if p.is_primary {
        if let Some(next) = pools_ordered(&mut *tx, uid).await?.into_iter().next() {
            set_primary(&mut tx, next.id, true).await?;
        }
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

fn transfer_dto(t: FundTransfer, names: &HashMap<i64, String>) -> TransferResponseDto {
    let name = |id: i64| names.get(&id).cloned().unwrap_or_else(|| "(削除済み)".into());
    TransferResponseDto {
        id: t.id,
        from_pool_id: t.from_pool_id,
        from_pool_name: name(t.from_pool_id),
        to_pool_id: t.to_pool_id,
        to_pool_name: name(t.to_pool_id),
        amount: t.amount,
        transfer_date: t.transfer_date,
        memo: t.memo,
    }
}

async fn pool_names(db: &PgPool, uid: i64) -> AppResult<HashMap<i64, String>> {
    Ok(list_pools(db, uid).await?.into_iter().map(|(p, _)| (p.id, p.name)).collect())
}

const TRANSFER_COLS: &str = "id, user_id, from_pool_id, to_pool_id, amount, transfer_date, memo, auto_card_id, created_at";

async fn list_transfers(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<TransferResponseDto>>> {
    let names = pool_names(&st.db, uid).await?;
    let rows = sqlx::query_as::<_, FundTransfer>(&format!(
        "SELECT {TRANSFER_COLS} FROM fund_transfer WHERE user_id = $1 ORDER BY transfer_date DESC, id DESC"
    ))
    .bind(uid)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows.into_iter().map(|t| transfer_dto(t, &names)).collect()))
}

async fn create_transfer(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(req): JsonBody<TransferRequest>,
) -> AppResult<(StatusCode, Json<TransferResponseDto>)> {
    let mut v = Violations::new();
    v.not_null("fromPoolId", &req.from_pool_id, "振替元を選択してください。");
    v.not_null("toPoolId", &req.to_pool_id, "振替先を選択してください。");
    v.not_null("amount", &req.amount, "金額を入力してください。");
    v.not_null("transferDate", &req.transfer_date, "日付を入力してください。");
    v.finish()?;
    let (from, to, amount, date) =
        (req.from_pool_id.unwrap(), req.to_pool_id.unwrap(), req.amount.unwrap(), req.transfer_date.unwrap());
    if from == to {
        return Err(AppError::bad("振替元と振替先には別の口座を選んでください。"));
    }
    if amount <= Decimal::ZERO {
        return Err(AppError::bad("金額は1以上を入力してください。"));
    }
    owned_pool(&st.db, uid, from).await?;
    owned_pool(&st.db, uid, to).await?;
    let memo = req.memo.as_deref().filter(|m| !is_blank(m)).map(|m| trim(m).to_string());
    let now = crate::time::db_stamp();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fund_transfer (user_id, from_pool_id, to_pool_id, amount, transfer_date, memo, auto_card_id, created_at)
         VALUES ($1,$2,$3,$4,$5,$6,NULL,$7) RETURNING id",
    )
    .bind(uid)
    .bind(from)
    .bind(to)
    .bind(amount)
    .bind(date)
    .bind(&memo)
    .bind(now)
    .fetch_one(&st.db)
    .await?;
    let names = pool_names(&st.db, uid).await?;
    let t = FundTransfer {
        id,
        user_id: uid,
        from_pool_id: from,
        to_pool_id: to,
        amount,
        transfer_date: date,
        memo,
        auto_card_id: None,
        created_at: now,
    };
    Ok((StatusCode::CREATED, Json(transfer_dto(t, &names))))
}

async fn delete_transfer(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("id", &id)?;
    let res = sqlx::query("DELETE FROM fund_transfer WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(uid)
        .execute(&st.db)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::bad(format!("振替が見つかりません: {id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}
