//! `/stores`（Java: controller/StoreController.java, service/impl/StoreServiceImpl.java）

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_string, path_id, JsonBody, UserId, Violations};
use crate::javafmt;
use crate::models::Store;
use crate::routes::users::{require_user, user_exists};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/stores", get(list).post(create))
        .route("/stores/{storeId}", put(update).delete(remove))
}

pub const STORE_COLS: &str = "id, user_id, name, type, created_at, updated_at";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoreResponseDto {
    store_id: i64,
    user_id: i64,
    name: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(serialize_with = "javafmt::ldt::serialize")]
    created_at: NaiveDateTime,
}

impl From<Store> for StoreResponseDto {
    fn from(s: Store) -> Self {
        StoreResponseDto { store_id: s.id, user_id: s.user_id, name: s.name, kind: s.kind, created_at: s.created_at }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StoreRequest {
    #[serde(deserialize_with = "de_opt_string")]
    name: Option<String>,
    #[serde(rename = "type", deserialize_with = "de_opt_string")]
    kind: Option<String>,
}

impl StoreRequest {
    fn validate(&self) -> AppResult<()> {
        let mut v = Violations::new();
        v.not_blank("name", &self.name, "Name must not be blank");
        v.finish()
    }
}

pub async fn find_store(db: &PgPool, id: i64) -> AppResult<Option<Store>> {
    Ok(sqlx::query_as::<_, Store>(&format!("SELECT {STORE_COLS} FROM store WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await?)
}

/// `storeRepository.findByUser(user)`（ORDER BY 無し）
pub async fn stores_of_user(db: &PgPool, user_id: i64) -> AppResult<Vec<Store>> {
    Ok(sqlx::query_as::<_, Store>(&format!("SELECT {STORE_COLS} FROM store WHERE user_id = $1"))
        .bind(user_id)
        .fetch_all(db)
        .await?)
}

/// `storeRepository.findByUserAndName`（2 件以上はあり得ない: (user_id,name) ユニーク）
pub async fn find_by_user_and_name<'e, E: sqlx::PgExecutor<'e>>(ex: E, user_id: i64, name: &str) -> AppResult<Option<Store>> {
    Ok(sqlx::query_as::<_, Store>(&format!("SELECT {STORE_COLS} FROM store WHERE user_id = $1 AND name = $2"))
        .bind(user_id)
        .bind(name)
        .fetch_optional(ex)
        .await?)
}

pub async fn insert_store<'e, E: sqlx::PgExecutor<'e>>(ex: E, user_id: i64, name: &str, kind: Option<String>) -> AppResult<Store> {
    let now = crate::time::db_stamp();
    Ok(sqlx::query_as::<_, Store>(&format!(
        "INSERT INTO store (user_id, name, type, created_at, updated_at) VALUES ($1, $2, $3, $4, $4) RETURNING {STORE_COLS}"
    ))
    .bind(user_id)
    .bind(name)
    .bind(kind)
    .bind(now)
    .fetch_one(ex)
    .await?)
}

async fn create(State(st): State<AppState>, UserId(uid): UserId, JsonBody(req): JsonBody<StoreRequest>) -> AppResult<Json<StoreResponseDto>> {
    req.validate()?;
    let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    let name = req.name.unwrap_or_default();
    if find_by_user_and_name(&st.db, user.id, &name).await?.is_some() {
        return Err(AppError::bad(format!("Store with name '{name}' already exists for this user.")));
    }
    let s = insert_store(&st.db, user.id, &name, req.kind).await?;
    Ok(Json(s.into()))
}

async fn list(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<StoreResponseDto>>> {
    let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    Ok(Json(stores_of_user(&st.db, user.id).await?.into_iter().map(Into::into).collect()))
}

async fn update(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    JsonBody(req): JsonBody<StoreRequest>,
) -> AppResult<Json<StoreResponseDto>> {
    let id = path_id("storeId", &id)?;
    req.validate()?;
    if !user_exists(&st.db, uid).await? {
        return Err(AppError::bad("permission error"));
    }
    let mut s = find_store(&st.db, id).await?.ok_or_else(|| AppError::bad("permission error"))?;
    if s.user_id != uid {
        return Err(AppError::bad("permission error"));
    }
    let name = req.name.unwrap_or_default();
    if name != s.name || req.kind != s.kind {
        sqlx::query("UPDATE store SET name = $1, type = $2, updated_at = $3 WHERE id = $4")
            .bind(&name)
            .bind(&req.kind)
            .bind(crate::time::db_stamp())
            .bind(s.id)
            .execute(&st.db)
            .await?;
        s.name = name;
        s.kind = req.kind;
    }
    Ok(Json(s.into()))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("storeId", &id)?;
    let mut tx = st.db.begin().await?;
    let s = sqlx::query_as::<_, Store>(&format!("SELECT {STORE_COLS} FROM store WHERE id = $1"))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::bad(format!("Store not found with id: {id}")))?;
    if s.user_id != uid {
        return Err(AppError::bad("You do not have permission to delete this store."));
    }
    sqlx::query("UPDATE entry SET store_id = NULL WHERE store_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM store WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
