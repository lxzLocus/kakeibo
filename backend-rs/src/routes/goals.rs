//! `/goals`（Java: controller/GoalController.java, service/GoalService.java）

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_date, de_opt_decimal, de_opt_string, JsonBody, UserId};
use crate::javafmt::{is_blank, trim};
use crate::models::Goal;

pub fn router() -> Router<AppState> {
    Router::new().route("/goals", get(get_goal).put(upsert).delete(remove))
}

pub const GOAL_COLS: &str = "id, user_id, target_name, target_amount, current_savings, target_date, created_at, updated_at";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GoalResponseDto {
    id: i64,
    target_name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    target_amount: Decimal,
    target_date: NaiveDate,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    current_savings: Decimal,
}

impl From<Goal> for GoalResponseDto {
    fn from(g: Goal) -> Self {
        GoalResponseDto {
            id: g.id,
            target_name: g.target_name,
            target_amount: g.target_amount,
            target_date: g.target_date,
            current_savings: g.current_savings,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct GoalRequest {
    #[serde(deserialize_with = "de_opt_string")]
    target_name: Option<String>,
    #[serde(deserialize_with = "de_opt_decimal")]
    target_amount: Option<Decimal>,
    #[serde(deserialize_with = "de_opt_date")]
    target_date: Option<NaiveDate>,
    #[serde(deserialize_with = "de_opt_decimal")]
    current_savings: Option<Decimal>,
}

pub async fn find_goal(db: &PgPool, uid: i64) -> AppResult<Option<Goal>> {
    Ok(sqlx::query_as::<_, Goal>(&format!("SELECT {GOAL_COLS} FROM goal WHERE user_id = $1"))
        .bind(uid)
        .fetch_optional(db)
        .await?)
}

async fn get_goal(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Response> {
    Ok(match find_goal(&st.db, uid).await? {
        Some(g) => Json(GoalResponseDto::from(g)).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn upsert(State(st): State<AppState>, UserId(uid): UserId, JsonBody(req): JsonBody<GoalRequest>) -> AppResult<Json<GoalResponseDto>> {
    let name = match &req.target_name {
        Some(n) if !is_blank(n) => trim(n).to_string(),
        _ => return Err(AppError::bad("目標名を入力してください。")),
    };
    let amount = match req.target_amount {
        Some(a) if a > Decimal::ZERO => a,
        _ => return Err(AppError::bad("目標金額は正の数で入力してください。")),
    };
    let date = req.target_date.ok_or_else(|| AppError::bad("目標日を入力してください。"))?;
    let savings = req.current_savings.unwrap_or(Decimal::ZERO);
    let now = crate::time::db_stamp();
    let mut tx = st.db.begin().await?;
    let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM goal WHERE user_id = $1")
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await?;
    let id = match existing {
        Some(id) => {
            sqlx::query(
                "UPDATE goal SET target_name=$1, target_amount=$2, target_date=$3, current_savings=$4, updated_at=$5 WHERE id=$6",
            )
            .bind(&name)
            .bind(amount)
            .bind(date)
            .bind(savings)
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            id
        }
        None => {
            sqlx::query_scalar(
                "INSERT INTO goal (user_id, target_name, target_amount, current_savings, target_date, created_at, updated_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$6) RETURNING id",
            )
            .bind(uid)
            .bind(&name)
            .bind(amount)
            .bind(savings)
            .bind(date)
            .bind(now)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    tx.commit().await?;
    Ok(Json(GoalResponseDto { id, target_name: name, target_amount: amount, target_date: date, current_savings: savings }))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<StatusCode> {
    sqlx::query("DELETE FROM goal WHERE user_id = $1").bind(uid).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}
