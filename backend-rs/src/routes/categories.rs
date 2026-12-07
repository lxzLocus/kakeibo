//! `/categories`（Java: controller/CategoryController.java, service/impl/CategoryServiceImpl.java）

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_string, parse_enum, path_id, JsonBody, QueryParams, UserId, Violations};
use crate::javafmt::{self, java_hashmap_order, java_long_hash, trim};
use crate::models::Category;
use crate::routes::users::{require_user, user_exists};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/categories", get(list).post(create))
        .route("/categories/usage", get(usage))
        .route("/categories/order", put(reorder))
        .route("/categories/{categoryId}", put(update).delete(remove))
        .route("/categories/{categoryId}/group", put(set_group))
}

pub const CATEGORY_COLS: &str = "id, user_id, name, type, sort_order, group_name, created_at, updated_at";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryResponseDto {
    category_id: i64,
    user_id: i64,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    group_name: Option<String>,
    #[serde(serialize_with = "javafmt::ldt::serialize")]
    created_at: NaiveDateTime,
}

impl From<Category> for CategoryResponseDto {
    fn from(c: Category) -> Self {
        CategoryResponseDto {
            category_id: c.id,
            user_id: c.user_id,
            name: c.name,
            kind: c.kind,
            group_name: c.group_name,
            created_at: c.created_at,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CategoryRequest {
    #[serde(deserialize_with = "de_opt_string")]
    name: Option<String>,
    #[serde(rename = "type", deserialize_with = "de_opt_string")]
    kind: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    group_name: Option<String>,
}

impl CategoryRequest {
    fn validate(&self) -> AppResult<()> {
        let mut v = Violations::new();
        v.not_blank("name", &self.name, "Name must not be blank");
        v.finish()
    }
}

/// グループ名の正規化（空白のみ・空文字は未分類=null）。
fn normalize_group(g: Option<String>) -> Option<String> {
    g.map(|g| trim(&g).to_string()).filter(|g| !g.is_empty())
}

pub async fn find_category(db: &PgPool, id: i64) -> AppResult<Option<Category>> {
    Ok(sqlx::query_as::<_, Category>(&format!("SELECT {CATEGORY_COLS} FROM category WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await?)
}

/// `categoryRepository.findByUser(user)`（ORDER BY 無し）
pub async fn categories_of_user(db: &PgPool, user_id: i64) -> AppResult<Vec<Category>> {
    Ok(sqlx::query_as::<_, Category>(&format!("SELECT {CATEGORY_COLS} FROM category WHERE user_id = $1"))
        .bind(user_id)
        .fetch_all(db)
        .await?)
}

/// `categoryRepository.findByUserAndName(user, name)`（Optional なので 2 件以上は例外 → 500）
pub async fn find_by_user_and_name<'e, E: sqlx::PgExecutor<'e>>(
    ex: E,
    user_id: i64,
    name: &str,
) -> AppResult<Option<Category>> {
    let rows = sqlx::query_as::<_, Category>(&format!(
        "SELECT {CATEGORY_COLS} FROM category WHERE user_id = $1 AND name = $2"
    ))
    .bind(user_id)
    .bind(name)
    .fetch_all(ex)
    .await?;
    if rows.len() > 1 {
        return Err(AppError::internal(format!(
            "IncorrectResultSizeDataAccessException: category name '{name}' matched {} rows",
            rows.len()
        )));
    }
    Ok(rows.into_iter().next())
}

/// カテゴリを新規作成（sort_order 0, group なし）。Java 版の自動作成（固定費・取り込み）用。
pub async fn insert_category<'e, E: sqlx::PgExecutor<'e>>(
    ex: E,
    user_id: i64,
    name: &str,
    kind: &str,
    group_name: Option<String>,
    sort_order: i32,
) -> AppResult<Category> {
    let now = crate::time::db_stamp();
    Ok(sqlx::query_as::<_, Category>(&format!(
        "INSERT INTO category (user_id, name, type, sort_order, group_name, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING {CATEGORY_COLS}"
    ))
    .bind(user_id)
    .bind(name)
    .bind(kind)
    .bind(sort_order)
    .bind(group_name)
    .bind(now)
    .fetch_one(ex)
    .await?)
}

async fn create(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(req): JsonBody<CategoryRequest>,
) -> AppResult<Json<CategoryResponseDto>> {
    let kind_in = parse_enum(&req.kind, &["INCOME", "EXPENSE"])?;
    req.validate()?;
    let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    let kind = kind_in.unwrap_or("EXPENSE");
    let name = req.name.unwrap_or_default();
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM category WHERE user_id = $1 AND name = $2 AND type = $3)",
    )
    .bind(user.id)
    .bind(&name)
    .bind(kind)
    .fetch_one(&st.db)
    .await?;
    if exists {
        return Err(AppError::bad(format!("Category with name '{name}' already exists for this user.")));
    }
    let max: Option<i32> = sqlx::query_scalar("SELECT MAX(sort_order) FROM category WHERE user_id = $1")
        .bind(user.id)
        .fetch_one(&st.db)
        .await?;
    let c = insert_category(&st.db, user.id, &name, kind, normalize_group(req.group_name), max.unwrap_or(-1) + 1).await?;
    Ok(Json(c.into()))
}

async fn list(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<CategoryResponseDto>>> {
    let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    let rows = sqlx::query_as::<_, Category>(&format!(
        "SELECT {CATEGORY_COLS} FROM category WHERE user_id = $1 ORDER BY sort_order ASC, id ASC"
    ))
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// 対象カテゴリを取得し、ユーザー所有であることを確認する（失敗はすべて "permission error"）。
async fn require_owned(db: &PgPool, uid: i64, category_id: i64) -> AppResult<Category> {
    if !user_exists(db, uid).await? {
        return Err(AppError::bad("permission error"));
    }
    let c = find_category(db, category_id).await?.ok_or_else(|| AppError::bad("permission error"))?;
    if c.user_id != uid {
        return Err(AppError::bad("permission error"));
    }
    Ok(c)
}

async fn update(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    JsonBody(req): JsonBody<CategoryRequest>,
) -> AppResult<Json<CategoryResponseDto>> {
    let id = path_id("categoryId", &id)?;
    parse_enum(&req.kind, &["INCOME", "EXPENSE"])?;
    req.validate()?;
    let mut c = require_owned(&st.db, uid, id).await?;
    let name = req.name.unwrap_or_default();
    if name != c.name {
        sqlx::query("UPDATE category SET name = $1, updated_at = $2 WHERE id = $3")
            .bind(&name)
            .bind(crate::time::db_stamp())
            .bind(c.id)
            .execute(&st.db)
            .await?;
        c.name = name;
    }
    Ok(Json(c.into()))
}

async fn set_group(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    q: QueryParams,
) -> AppResult<Json<CategoryResponseDto>> {
    let id = path_id("categoryId", &id)?;
    let group = normalize_group(q.opt_str("groupName"));
    let mut c = require_owned(&st.db, uid, id).await?;
    if group != c.group_name {
        sqlx::query("UPDATE category SET group_name = $1, updated_at = $2 WHERE id = $3")
            .bind(&group)
            .bind(crate::time::db_stamp())
            .bind(c.id)
            .execute(&st.db)
            .await?;
        c.group_name = group;
    }
    Ok(Json(c.into()))
}

async fn remove(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    q: QueryParams,
) -> AppResult<StatusCode> {
    let id = path_id("categoryId", &id)?;
    let reassign_to = q.opt_i64("reassignTo")?;
    let mut tx = st.db.begin().await?;
    let user = sqlx::query_scalar::<_, i64>(r#"SELECT id FROM "user" WHERE id = $1"#)
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::bad(format!("User not found with id: {uid}")))?;
    let existing = sqlx::query_as::<_, Category>(&format!("SELECT {CATEGORY_COLS} FROM category WHERE id = $1"))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::bad(format!("Category not found with id: {id}")))?;
    if existing.user_id != uid {
        return Err(AppError::bad("You do not have permission to delete this category."));
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM entry WHERE user_id = $1 AND category_id = $2")
        .bind(user)
        .bind(existing.id)
        .fetch_one(&mut *tx)
        .await?;
    if count > 0 {
        let Some(to) = reassign_to else {
            return Err(AppError::bad(format!(
                "このカテゴリには {count} 件の取引があります。移動先カテゴリを指定してください。"
            )));
        };
        if to == id {
            return Err(AppError::bad("移動先には削除するカテゴリ以外を指定してください。"));
        }
        let target = sqlx::query_as::<_, Category>(&format!("SELECT {CATEGORY_COLS} FROM category WHERE id = $1"))
            .bind(to)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| AppError::bad(format!("移動先カテゴリが見つかりません: {to}")))?;
        if target.user_id != uid {
            return Err(AppError::bad("移動先カテゴリの権限がありません。"));
        }
        if target.kind != existing.kind {
            return Err(AppError::bad("移動先は同じ区分（収入/支出）のカテゴリを指定してください。"));
        }
        sqlx::query("UPDATE entry SET category_id = $1 WHERE category_id = $2")
            .bind(target.id)
            .bind(existing.id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE fixed_cost SET category_id = NULL WHERE category_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM category WHERE id = $1").bind(existing.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn usage(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Value>> {
    let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    let rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT category_id, COUNT(*) FROM entry WHERE user_id = $1 GROUP BY category_id")
            .bind(user.id)
            .fetch_all(&st.db)
            .await?;
    // Java の HashMap<Long, Long> の反復順で出す
    let ordered = java_hashmap_order(rows.into_iter().map(|(k, v)| ((k, v), java_long_hash(k))).collect());
    let mut map = serde_json::Map::new();
    for (k, v) in ordered {
        map.insert(k.to_string(), Value::from(v));
    }
    Ok(Json(Value::Object(map)))
}

async fn reorder(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(ids): JsonBody<Option<Vec<Option<i64>>>>,
) -> AppResult<StatusCode> {
    let Some(ids) = ids else { return Ok(StatusCode::NO_CONTENT) };
    let mut tx = st.db.begin().await?;
    let mut order = 0;
    let now = crate::time::db_stamp();
    for id in ids {
        let id = id.ok_or_else(|| AppError::internal("The given id must not be null"))?;
        let owner: Option<(i64, i32)> = sqlx::query_as("SELECT user_id, sort_order FROM category WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((owner, current)) = owner else { continue };
        if owner != uid {
            continue;
        }
        if current != order {
            sqlx::query("UPDATE category SET sort_order = $1, updated_at = $2 WHERE id = $3")
                .bind(order)
                .bind(now)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        order += 1;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
