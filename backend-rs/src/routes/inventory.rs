//! `/inventory`（Java: controller/InventoryController.java, service/impl/InventoryServiceImpl.java）

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::{NaiveDate, NaiveDateTime};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_decimal, de_opt_string, path_id, JsonBody, QueryParams, UserId, Violations};
use crate::javafmt::parse_local_date;
use crate::models::Inventory;
use crate::routes::users::require_user;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/inventory", get(list).post(create))
        .route("/inventory/expiring", get(expiring))
        .route("/inventory/{id}", put(update).delete(remove))
        .route("/inventory/{id}/consume", put(consume))
}

pub const INVENTORY_COLS: &str = "id, user_id, item_name, quantity, unit, purchase_price, purchase_date, expiry_date,
    is_consumed, storage, created_at, updated_at";

pub const STORAGE_TYPES: [&str; 3] = ["REFRIGERATED", "FROZEN", "ROOM_TEMP"];

/// `Enum.valueOf` の失敗は IllegalArgumentException（→ 400）。
pub fn enum_value_of<'a>(class: &str, allowed: &[&'a str], v: &str) -> AppResult<&'a str> {
    allowed
        .iter()
        .find(|a| **a == v)
        .copied()
        .ok_or_else(|| AppError::bad(format!("No enum constant com.study.kakeibo.entity.{class}.{v}")))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InventoryResponseDto {
    id: i64,
    item_name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    quantity: Decimal,
    unit: Option<String>,
    #[serde(serialize_with = "crate::javafmt::ser_opt_dec")]
    purchase_price: Option<Decimal>,
    purchase_date: Option<NaiveDate>,
    expiry_date: Option<NaiveDate>,
    storage: Option<String>,
    is_consumed: bool,
    days_until_expiry: Option<i64>,
    #[serde(serialize_with = "crate::javafmt::ldt::serialize")]
    created_at: NaiveDateTime,
}

fn to_dto(i: Inventory) -> InventoryResponseDto {
    let today = crate::time::today();
    InventoryResponseDto {
        id: i.id,
        item_name: i.item_name,
        quantity: i.quantity,
        unit: i.unit,
        purchase_price: i.purchase_price,
        purchase_date: i.purchase_date,
        expiry_date: i.expiry_date,
        storage: i.storage,
        is_consumed: i.is_consumed,
        days_until_expiry: i.expiry_date.map(|d| (d - today).num_days()),
        created_at: i.created_at,
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct InventoryRequest {
    #[serde(deserialize_with = "de_opt_string")]
    item_name: Option<String>,
    #[serde(deserialize_with = "de_opt_decimal")]
    quantity: Option<Decimal>,
    #[serde(deserialize_with = "de_opt_string")]
    unit: Option<String>,
    #[serde(deserialize_with = "de_opt_decimal")]
    purchase_price: Option<Decimal>,
    #[serde(deserialize_with = "de_opt_string")]
    purchase_date: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    expiry_date: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    storage: Option<String>,
}

impl InventoryRequest {
    fn validate(&self) -> AppResult<()> {
        let mut v = Violations::new();
        v.not_blank("itemName", &self.item_name, "食材名は必須です");
        v.not_null("quantity", &self.quantity, "数量は必須です");
        if let Some(q) = self.quantity {
            if q <= Decimal::ZERO {
                v.add("quantity", "数量は0より大きい必要があります");
            }
        }
        v.finish()
    }

    /// `mapDtoToEntity` を適用する。
    fn apply(&self, e: &mut Inventory) -> AppResult<()> {
        let date = |s: &Option<String>| -> AppResult<Option<NaiveDate>> {
            match s.as_deref() {
                None | Some("") => Ok(None),
                Some(s) => parse_local_date(s).map(Some).ok_or(AppError::DateParse),
            }
        };
        e.item_name = self.item_name.clone().unwrap_or_default();
        e.quantity = self.quantity.unwrap_or_default();
        e.unit = Some(self.unit.clone().unwrap_or_else(|| "個".into()));
        e.purchase_price = self.purchase_price;
        e.purchase_date = date(&self.purchase_date)?;
        e.expiry_date = date(&self.expiry_date)?;
        e.storage = Some(match self.storage.as_deref() {
            None | Some("") => "REFRIGERATED".to_string(),
            Some(s) => enum_value_of("StorageType", &STORAGE_TYPES, s)?.to_string(),
        });
        Ok(())
    }
}

fn user_not_found(uid: i64) -> String {
    format!("User not found: {uid}")
}

pub async fn find_owned(db: &PgPool, id: i64, uid: i64) -> AppResult<Inventory> {
    sqlx::query_as::<_, Inventory>(&format!("SELECT {INVENTORY_COLS} FROM inventory WHERE id = $1 AND user_id = $2"))
        .bind(id)
        .bind(uid)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::bad("Inventory not found or permission denied"))
}

async fn save(db: &PgPool, e: &Inventory) -> AppResult<()> {
    sqlx::query(
        "UPDATE inventory SET item_name=$1, quantity=$2, unit=$3, purchase_price=$4, purchase_date=$5, expiry_date=$6,
            is_consumed=$7, storage=$8, updated_at=$9 WHERE id=$10",
    )
    .bind(&e.item_name)
    .bind(e.quantity)
    .bind(&e.unit)
    .bind(e.purchase_price)
    .bind(e.purchase_date)
    .bind(e.expiry_date)
    .bind(e.is_consumed)
    .bind(&e.storage)
    .bind(crate::time::db_stamp())
    .bind(e.id)
    .execute(db)
    .await?;
    Ok(())
}

async fn create(State(st): State<AppState>, UserId(uid): UserId, JsonBody(req): JsonBody<InventoryRequest>) -> AppResult<Json<InventoryResponseDto>> {
    req.validate()?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let now = crate::time::db_stamp();
    let mut e = Inventory {
        id: 0,
        user_id: uid,
        item_name: String::new(),
        quantity: Decimal::ZERO,
        unit: None,
        purchase_price: None,
        purchase_date: None,
        expiry_date: None,
        is_consumed: false,
        storage: None,
        created_at: now,
        updated_at: Some(now),
    };
    req.apply(&mut e)?;
    e.id = sqlx::query_scalar(
        "INSERT INTO inventory (user_id, item_name, quantity, unit, purchase_price, purchase_date, expiry_date,
            is_consumed, storage, created_at, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,false,$8,$9,$9) RETURNING id",
    )
    .bind(uid)
    .bind(&e.item_name)
    .bind(e.quantity)
    .bind(&e.unit)
    .bind(e.purchase_price)
    .bind(e.purchase_date)
    .bind(e.expiry_date)
    .bind(&e.storage)
    .bind(now)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(to_dto(e)))
}

async fn list(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<Vec<InventoryResponseDto>>> {
    let storage = q.opt_str("storage");
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let rows = match storage.as_deref() {
        Some(s) if !s.is_empty() => {
            let s = enum_value_of("StorageType", &STORAGE_TYPES, s)?;
            sqlx::query_as::<_, Inventory>(&format!(
                "SELECT {INVENTORY_COLS} FROM inventory WHERE user_id = $1 AND storage = $2 AND is_consumed = false
                 ORDER BY expiry_date ASC"
            ))
            .bind(uid)
            .bind(s)
            .fetch_all(&st.db)
            .await?
        }
        _ => sqlx::query_as::<_, Inventory>(&format!(
            "SELECT {INVENTORY_COLS} FROM inventory WHERE user_id = $1 AND is_consumed = false ORDER BY expiry_date ASC"
        ))
        .bind(uid)
        .fetch_all(&st.db)
        .await?,
    };
    Ok(Json(rows.into_iter().map(to_dto).collect()))
}

async fn expiring(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<Vec<InventoryResponseDto>>> {
    let days = q.i32_or("days", 3)?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let threshold = crate::time::today() + chrono::Duration::days(days as i64);
    let rows = sqlx::query_as::<_, Inventory>(&format!(
        "SELECT {INVENTORY_COLS} FROM inventory WHERE user_id = $1 AND is_consumed = false AND expiry_date < $2
         ORDER BY expiry_date ASC"
    ))
    .bind(uid)
    .bind(threshold)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows.into_iter().map(to_dto).collect()))
}

async fn update(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    JsonBody(req): JsonBody<InventoryRequest>,
) -> AppResult<Json<InventoryResponseDto>> {
    let id = path_id("id", &id)?;
    req.validate()?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let mut e = find_owned(&st.db, id, uid).await?;
    req.apply(&mut e)?;
    save(&st.db, &e).await?;
    Ok(Json(to_dto(e)))
}

async fn consume(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<Json<InventoryResponseDto>> {
    let id = path_id("id", &id)?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let mut e = find_owned(&st.db, id, uid).await?;
    e.is_consumed = true;
    save(&st.db, &e).await?;
    Ok(Json(to_dto(e)))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("id", &id)?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    find_owned(&st.db, id, uid).await?;
    sqlx::query("DELETE FROM inventory WHERE id = $1").bind(id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}
