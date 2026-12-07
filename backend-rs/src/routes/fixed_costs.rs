//! `/fixed-costs`（Java: controller/FixedCostController.java, service/FixedCostService.java）

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_bool, de_opt_decimal, de_opt_i32, de_opt_i64, de_opt_string, path_id, JsonBody, UserId};
use crate::javafmt::{is_blank, trim};
use crate::models::FixedCost;
use crate::services::posting::{self, FIXED_COST_COLS};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/fixed-costs", get(list).post(create))
        .route("/fixed-costs/apply", post(apply))
        .route("/fixed-costs/{id}", put(update).delete(remove))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FixedCostResponseDto {
    id: i64,
    name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    amount: Decimal,
    payment_day: Option<i32>,
    auto_post: bool,
    category_id: Option<i64>,
    payment_pool_id: Option<i64>,
}

impl From<FixedCost> for FixedCostResponseDto {
    fn from(f: FixedCost) -> Self {
        FixedCostResponseDto {
            id: f.id,
            name: f.name,
            amount: f.amount,
            payment_day: f.payment_day,
            auto_post: f.auto_post,
            category_id: f.category_id,
            payment_pool_id: f.payment_pool_id,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct FixedCostRequest {
    #[serde(deserialize_with = "de_opt_string")]
    name: Option<String>,
    #[serde(deserialize_with = "de_opt_decimal")]
    amount: Option<Decimal>,
    #[serde(deserialize_with = "de_opt_i32")]
    payment_day: Option<i32>,
    #[serde(deserialize_with = "de_opt_bool")]
    auto_post: Option<bool>,
    #[serde(deserialize_with = "de_opt_i64")]
    category_id: Option<i64>,
    #[serde(deserialize_with = "de_opt_i64")]
    payment_pool_id: Option<i64>,
}

impl FixedCostRequest {
    fn validate(&self) -> AppResult<(String, Decimal)> {
        let name = match &self.name {
            Some(n) if !is_blank(n) => trim(n).to_string(),
            _ => return Err(AppError::bad("固定費名を入力してください。")),
        };
        let amount = match self.amount {
            Some(a) if a >= Decimal::ZERO => a,
            _ => return Err(AppError::bad("金額は0以上で入力してください。")),
        };
        if let Some(d) = self.payment_day {
            if !(1..=31).contains(&d) {
                return Err(AppError::bad("支払日は1〜31で指定してください。"));
            }
        }
        Ok((name, amount))
    }
}

async fn list(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<FixedCostResponseDto>>> {
    let rows = sqlx::query_as::<_, FixedCost>(&format!(
        "SELECT {FIXED_COST_COLS} FROM fixed_cost WHERE user_id = $1 ORDER BY id ASC"
    ))
    .bind(uid)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

async fn create(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(req): JsonBody<FixedCostRequest>,
) -> AppResult<(StatusCode, Json<FixedCostResponseDto>)> {
    let (name, amount) = req.validate()?;
    let now = crate::time::db_stamp();
    let auto_post = req.auto_post.unwrap_or(false);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fixed_cost (user_id, name, amount, payment_day, auto_post, category_id, payment_pool_id, created_at, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$8) RETURNING id",
    )
    .bind(uid)
    .bind(&name)
    .bind(amount)
    .bind(req.payment_day)
    .bind(auto_post)
    .bind(req.category_id)
    .bind(req.payment_pool_id)
    .bind(now)
    .fetch_one(&st.db)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(FixedCostResponseDto {
            id,
            name,
            amount,
            payment_day: req.payment_day,
            auto_post,
            category_id: req.category_id,
            payment_pool_id: req.payment_pool_id,
        }),
    ))
}

async fn update(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    JsonBody(req): JsonBody<FixedCostRequest>,
) -> AppResult<Json<FixedCostResponseDto>> {
    let id = path_id("id", &id)?;
    let (name, amount) = req.validate()?;
    let auto_post = req.auto_post.unwrap_or(false);
    let res = sqlx::query(
        "UPDATE fixed_cost SET name=$1, amount=$2, payment_day=$3, auto_post=$4, category_id=$5, payment_pool_id=$6,
            updated_at=$7 WHERE id=$8 AND user_id=$9",
    )
    .bind(&name)
    .bind(amount)
    .bind(req.payment_day)
    .bind(auto_post)
    .bind(req.category_id)
    .bind(req.payment_pool_id)
    .bind(crate::time::db_stamp())
    .bind(id)
    .bind(uid)
    .execute(&st.db)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::bad(format!("固定費が見つかりません: {id}")));
    }
    Ok(Json(FixedCostResponseDto {
        id,
        name,
        amount,
        payment_day: req.payment_day,
        auto_post,
        category_id: req.category_id,
        payment_pool_id: req.payment_pool_id,
    }))
}

async fn apply(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Value>> {
    let created = posting::apply(&st.db, uid).await?;
    Ok(Json(json!({ "created": created })))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("id", &id)?;
    let res = sqlx::query("DELETE FROM fixed_cost WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(uid)
        .execute(&st.db)
        .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::bad(format!("固定費が見つかりません: {id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}
