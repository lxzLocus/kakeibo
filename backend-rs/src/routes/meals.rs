//! `/meals`（Java: controller/MealController.java, service/impl/MealServiceImpl.java）

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::NaiveDateTime;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_decimal, de_opt_i32, de_opt_i64, de_opt_string, path_id, JsonBody, QueryParams, UserId, Violations};
use crate::javafmt::parse_local_datetime;
use crate::models::{Meal, MealItem};
use crate::routes::inventory::{enum_value_of, find_owned};
use crate::routes::users::require_user;

pub fn router() -> Router<AppState> {
    Router::new().route("/meals", get(list).post(create)).route("/meals/{id}", get(get_one).delete(remove))
}

const MEAL_TYPES: [&str; 4] = ["BREAKFAST", "LUNCH", "DINNER", "SNACK"];
const MEAL_COLS: &str = "id, user_id, title, meal_type, meal_datetime, servings, note, created_at, updated_at";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MealResponseDto {
    id: i64,
    #[serde(serialize_with = "crate::javafmt::ldt::serialize")]
    meal_datetime: NaiveDateTime,
    meal_type: String,
    title: String,
    servings: i32,
    note: Option<String>,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    estimated_total_cost: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    cost_per_serving: Decimal,
    items: Vec<MealItemResponseDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MealItemResponseDto {
    id: i64,
    inventory_id: i64,
    item_name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    quantity_used: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_opt_dec")]
    estimated_cost: Option<Decimal>,
}

fn one() -> Option<i32> {
    Some(1)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MealRequest {
    #[serde(default, deserialize_with = "de_opt_string")]
    meal_datetime: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    meal_type: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    title: Option<String>,
    /// 省略時は 1（明示的な null は @NotNull 違反）
    #[serde(default = "one", deserialize_with = "de_opt_i32")]
    servings: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_string")]
    note: Option<String>,
    #[serde(default)]
    items: Option<Vec<MealItemRequest>>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MealItemRequest {
    #[serde(deserialize_with = "de_opt_i64")]
    inventory_id: Option<i64>,
    #[serde(deserialize_with = "de_opt_decimal")]
    quantity_used: Option<Decimal>,
}

fn half_up(d: Decimal, dp: u32) -> Decimal {
    let mut r = d.round_dp_with_strategy(dp, RoundingStrategy::MidpointAwayFromZero);
    r.rescale(dp);
    r
}

fn cost_per_serving(total: Decimal, servings: i32) -> Decimal {
    if servings > 0 {
        half_up(total / Decimal::from(servings), 2)
    } else {
        Decimal::ZERO
    }
}

async fn items_of(db: &PgPool, meal_ids: &[i64]) -> AppResult<Vec<MealItem>> {
    Ok(sqlx::query_as::<_, MealItem>(
        "SELECT id, meal_id, inventory_id, quantity_used, estimated_cost FROM meal_item WHERE meal_id = ANY($1)",
    )
    .bind(meal_ids)
    .fetch_all(db)
    .await?)
}

async fn to_dtos(db: &PgPool, meals: Vec<Meal>) -> AppResult<Vec<MealResponseDto>> {
    let ids: Vec<i64> = meals.iter().map(|m| m.id).collect();
    let items = items_of(db, &ids).await?;
    let mut inv_ids: Vec<i64> = items.iter().map(|i| i.inventory_id).collect();
    inv_ids.sort_unstable();
    inv_ids.dedup();
    let names: HashMap<i64, String> = sqlx::query_as::<_, (i64, String)>("SELECT id, item_name FROM inventory WHERE id = ANY($1)")
        .bind(&inv_ids)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect();
    Ok(meals
        .into_iter()
        .map(|m| {
            let mine: Vec<&MealItem> = items.iter().filter(|i| i.meal_id == m.id).collect();
            // estimated_cost が NULL の行は Java では NPE（500）。Java 経由のデータには存在しないため 0 として扱う
            let total = mine.iter().fold(Decimal::ZERO, |a, i| a + i.estimated_cost.unwrap_or_default());
            MealResponseDto {
                id: m.id,
                meal_datetime: m.meal_datetime,
                meal_type: m.meal_type,
                title: m.title,
                servings: m.servings,
                note: m.note,
                estimated_total_cost: total,
                cost_per_serving: cost_per_serving(total, m.servings),
                items: mine
                    .into_iter()
                    .map(|i| MealItemResponseDto {
                        id: i.id,
                        inventory_id: i.inventory_id,
                        item_name: names.get(&i.inventory_id).cloned().unwrap_or_default(),
                        quantity_used: i.quantity_used,
                        estimated_cost: i.estimated_cost,
                    })
                    .collect(),
            }
        })
        .collect())
}

fn user_not_found(uid: i64) -> String {
    format!("User not found: {uid}")
}

async fn create(State(st): State<AppState>, UserId(uid): UserId, JsonBody(req): JsonBody<MealRequest>) -> AppResult<Json<MealResponseDto>> {
    let mut v = Violations::new();
    v.not_null("mealDatetime", &req.meal_datetime, "食事日時は必須です");
    v.not_blank("mealType", &req.meal_type, "食事タイプは必須です");
    v.not_blank("title", &req.title, "タイトルは必須です");
    v.not_null("servings", &req.servings, "人数は必須です");
    if let Some(s) = req.servings {
        if s < 1 {
            v.add("servings", "人数は1以上である必要があります");
        }
    }
    for (i, it) in req.items.iter().flatten().enumerate() {
        v.not_null(&format!("items[{i}].inventoryId"), &it.inventory_id, "食材IDは必須です");
        v.not_null(&format!("items[{i}].quantityUsed"), &it.quantity_used, "使用量は必須です");
        if let Some(q) = it.quantity_used {
            if q <= Decimal::ZERO {
                v.add(format!("items[{i}].quantityUsed"), "使用量は0より大きい必要があります");
            }
        }
    }
    v.finish()?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let dt = parse_local_datetime(req.meal_datetime.as_deref().unwrap()).ok_or(AppError::DateParse)?;
    let meal_type = enum_value_of("MealType", &MEAL_TYPES, req.meal_type.as_deref().unwrap())?;
    let servings = req.servings.unwrap();
    let title = req.title.clone().unwrap();

    // 食材を確認してコストを計算
    let mut rows: Vec<(i64, String, Decimal, Decimal)> = Vec::new(); // (inventoryId, name, used, cost)
    let mut total = Decimal::ZERO;
    for it in req.items.iter().flatten() {
        let inv = find_owned(&st.db, it.inventory_id.unwrap(), uid).await?;
        let used = it.quantity_used.unwrap();
        let cost = match inv.purchase_price {
            Some(price) if inv.quantity > Decimal::ZERO => half_up(half_up(used / inv.quantity, 4) * price, 2),
            _ => Decimal::ZERO,
        };
        total += cost;
        rows.push((inv.id, inv.item_name, used, cost));
    }

    let now = crate::time::db_stamp();
    let mut tx = st.db.begin().await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO meal (user_id, title, meal_type, meal_datetime, servings, note, created_at, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$7) RETURNING id",
    )
    .bind(uid)
    .bind(&title)
    .bind(meal_type)
    .bind(dt)
    .bind(servings)
    .bind(&req.note)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    let mut items = Vec::new();
    for (inv_id, name, used, cost) in rows {
        let item_id: i64 = sqlx::query_scalar(
            "INSERT INTO meal_item (meal_id, inventory_id, quantity_used, estimated_cost) VALUES ($1,$2,$3,$4) RETURNING id",
        )
        .bind(id)
        .bind(inv_id)
        .bind(used)
        .bind(cost)
        .fetch_one(&mut *tx)
        .await?;
        items.push(MealItemResponseDto { id: item_id, inventory_id: inv_id, item_name: name, quantity_used: used, estimated_cost: Some(cost) });
    }
    tx.commit().await?;
    Ok(Json(MealResponseDto {
        id,
        meal_datetime: dt,
        meal_type: meal_type.to_string(),
        title,
        servings,
        note: req.note,
        estimated_total_cost: total,
        cost_per_serving: cost_per_serving(total, servings),
        items,
    }))
}

async fn list(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<Vec<MealResponseDto>>> {
    let since = q.req_str("since")?;
    let until = q.req_str("until")?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let start = parse_local_datetime(&format!("{since}T00:00:00")).ok_or(AppError::DateParse)?;
    let end = parse_local_datetime(&format!("{until}T23:59:59")).ok_or(AppError::DateParse)?;
    let meals = sqlx::query_as::<_, Meal>(&format!(
        "SELECT {MEAL_COLS} FROM meal WHERE user_id = $1 AND meal_datetime BETWEEN $2 AND $3 ORDER BY meal_datetime DESC"
    ))
    .bind(uid)
    .bind(start)
    .bind(end)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(to_dtos(&st.db, meals).await?))
}

async fn find_meal(db: &PgPool, id: i64, uid: i64) -> AppResult<Meal> {
    sqlx::query_as::<_, Meal>(&format!("SELECT {MEAL_COLS} FROM meal WHERE id = $1 AND user_id = $2"))
        .bind(id)
        .bind(uid)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::bad("Meal not found or permission denied"))
}

async fn get_one(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<Json<MealResponseDto>> {
    let id = path_id("id", &id)?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let m = find_meal(&st.db, id, uid).await?;
    Ok(Json(to_dtos(&st.db, vec![m]).await?.remove(0)))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("id", &id)?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    find_meal(&st.db, id, uid).await?;
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM meal_item WHERE meal_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM meal WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
