//! `/entries`（Java: controller/EntryController.java, service/impl/EntryServiceImpl.java）

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{
    de_opt_bool, de_opt_date, de_opt_decimal, de_opt_i64, de_opt_string, parse_enum, path_id, JsonBody, QueryParams,
    UserId, Violations,
};
use crate::javafmt::parse_local_date;
use crate::models::{Entry, ENTRY_COLS};
use crate::routes::categories::find_category;
use crate::routes::stores::find_store;
use crate::routes::users::require_user;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/entries", get(list).post(create).delete(delete_all))
        .route("/entries/{entryId}", put(update).delete(remove))
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EntryResponseDto {
    pub id: i64,
    pub user_id: i64,
    pub username: String,
    pub entry_date: NaiveDate,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    pub amount: Decimal,
    pub category_id: Option<i64>,
    pub category_name: Option<String>,
    pub store_id: Option<i64>,
    pub store_name: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub memo: Option<String>,
    pub note: Option<String>,
    pub fund_pool_id: Option<i64>,
    pub exclude_from_simulation: bool,
}

/// Entry 行を DTO にする（ユーザー名・カテゴリ名・店舗名は別クエリでまとめて引く）。
pub async fn entry_dtos(db: &PgPool, entries: Vec<Entry>) -> AppResult<Vec<EntryResponseDto>> {
    let mut user_ids: Vec<i64> = entries.iter().map(|e| e.user_id).collect();
    user_ids.sort_unstable();
    user_ids.dedup();
    let mut cat_ids: Vec<i64> = entries.iter().map(|e| e.category_id).collect();
    cat_ids.sort_unstable();
    cat_ids.dedup();
    let mut store_ids: Vec<i64> = entries.iter().filter_map(|e| e.store_id).collect();
    store_ids.sort_unstable();
    store_ids.dedup();

    let users: HashMap<i64, String> = if user_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i64, String)>(r#"SELECT id, username FROM "user" WHERE id = ANY($1)"#)
            .bind(&user_ids)
            .fetch_all(db)
            .await?
            .into_iter()
            .collect()
    };
    let cats: HashMap<i64, String> = if cat_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i64, String)>("SELECT id, name FROM category WHERE id = ANY($1)")
            .bind(&cat_ids)
            .fetch_all(db)
            .await?
            .into_iter()
            .collect()
    };
    let stores: HashMap<i64, String> = if store_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i64, String)>("SELECT id, name FROM store WHERE id = ANY($1)")
            .bind(&store_ids)
            .fetch_all(db)
            .await?
            .into_iter()
            .collect()
    };
    Ok(entries
        .into_iter()
        .map(|e| EntryResponseDto {
            id: e.id,
            user_id: e.user_id,
            username: users.get(&e.user_id).cloned().unwrap_or_default(),
            entry_date: e.entry_date,
            amount: e.amount,
            category_id: Some(e.category_id),
            category_name: cats.get(&e.category_id).cloned(),
            store_id: e.store_id,
            store_name: e.store_id.and_then(|s| stores.get(&s).cloned()),
            kind: e.kind,
            memo: e.memo,
            note: e.note,
            fund_pool_id: e.fund_pool_id,
            exclude_from_simulation: e.exclude_from_simulation,
        })
        .collect())
}

/// `entryRepository.findByUser(user)`（ORDER BY 無し）
pub async fn entries_of_user(db: &PgPool, user_id: i64) -> AppResult<Vec<Entry>> {
    Ok(sqlx::query_as::<_, Entry>(&format!("SELECT {ENTRY_COLS} FROM entry WHERE user_id = $1"))
        .bind(user_id)
        .fetch_all(db)
        .await?)
}

/// `entryRepository.findByUserAndEntryDateBetween(user, from, to)`
pub async fn entries_between(db: &PgPool, user_id: i64, from: NaiveDate, to: NaiveDate) -> AppResult<Vec<Entry>> {
    Ok(sqlx::query_as::<_, Entry>(&format!(
        "SELECT {ENTRY_COLS} FROM entry WHERE user_id = $1 AND entry_date BETWEEN $2 AND $3"
    ))
    .bind(user_id)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await?)
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct EntryRequest {
    #[serde(deserialize_with = "de_opt_date")]
    entry_date: Option<NaiveDate>,
    #[serde(deserialize_with = "de_opt_decimal")]
    amount: Option<Decimal>,
    #[serde(deserialize_with = "de_opt_i64")]
    category_id: Option<i64>,
    #[serde(deserialize_with = "de_opt_i64")]
    store_id: Option<i64>,
    #[serde(rename = "type", deserialize_with = "de_opt_string")]
    kind: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    memo: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    note: Option<String>,
    #[serde(deserialize_with = "de_opt_i64")]
    fund_pool_id: Option<i64>,
    #[serde(deserialize_with = "de_opt_bool")]
    exclude_from_simulation: Option<bool>,
}

/// 検証済みの入力
struct EntryInput {
    date: NaiveDate,
    amount: Decimal,
    category_id: i64,
    store_id: Option<i64>,
    kind: &'static str,
    memo: Option<String>,
    note: Option<String>,
    fund_pool_id: Option<i64>,
    exclude: bool,
}

impl EntryRequest {
    fn into_input(self) -> AppResult<EntryInput> {
        let kind = parse_enum(&self.kind, &["INCOME", "EXPENSE"])?;
        let mut v = Violations::new();
        v.not_null("entryDate", &self.entry_date, "Entry date must not be null");
        v.not_null("amount", &self.amount, "Amount must not be null");
        v.not_null("categoryId", &self.category_id, "Category ID must not be null");
        v.not_null("type", &kind, "Entry type must not be null");
        v.finish()?;
        Ok(EntryInput {
            date: self.entry_date.unwrap(),
            amount: self.amount.unwrap(),
            category_id: self.category_id.unwrap(),
            store_id: self.store_id,
            kind: kind.unwrap(),
            memo: self.memo,
            note: self.note,
            fund_pool_id: self.fund_pool_id,
            exclude: self.exclude_from_simulation.unwrap_or(false),
        })
    }
}

/// カテゴリ・店舗の存在と所有を確認し、(カテゴリ名, 店舗名) を返す。
async fn check_refs(db: &PgPool, uid: i64, input: &EntryInput) -> AppResult<(String, Option<String>)> {
    let cat = find_category(db, input.category_id)
        .await?
        .ok_or_else(|| AppError::bad(format!("Category not found with id: {}", input.category_id)))?;
    if cat.user_id != uid {
        return Err(AppError::bad("Category does not belong to the user."));
    }
    let store_name = match input.store_id {
        None => None,
        Some(sid) => {
            let s = find_store(db, sid).await?.ok_or_else(|| AppError::bad(format!("Store not found with id: {sid}")))?;
            if s.user_id != uid {
                return Err(AppError::bad("Store does not belong to the user."));
            }
            Some(s.name)
        }
    };
    Ok((cat.name, store_name))
}

fn response_from_input(id: i64, uid: i64, username: String, input: EntryInput, cat_name: String, store_name: Option<String>) -> EntryResponseDto {
    // Java 版は保存直後のエンティティ（リクエストの BigDecimal そのまま）を返す
    EntryResponseDto {
        id,
        user_id: uid,
        username,
        entry_date: input.date,
        amount: input.amount,
        category_id: Some(input.category_id),
        category_name: Some(cat_name),
        store_id: input.store_id,
        store_name,
        kind: input.kind.to_string(),
        memo: input.memo,
        note: input.note,
        fund_pool_id: input.fund_pool_id,
        exclude_from_simulation: input.exclude,
    }
}

async fn create(State(st): State<AppState>, UserId(uid): UserId, JsonBody(req): JsonBody<EntryRequest>) -> AppResult<Json<EntryResponseDto>> {
    let input = req.into_input()?;
    let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    let (cat_name, store_name) = check_refs(&st.db, uid, &input).await?;
    let now = crate::time::db_stamp();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO entry (user_id, category_id, store_id, fund_pool_id, type, amount, entry_date,
            exclude_from_simulation, memo, note, created_at, updated_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$11) RETURNING id",
    )
    .bind(uid)
    .bind(input.category_id)
    .bind(input.store_id)
    .bind(input.fund_pool_id)
    .bind(input.kind)
    .bind(input.amount)
    .bind(input.date)
    .bind(input.exclude)
    .bind(&input.memo)
    .bind(&input.note)
    .bind(now)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(response_from_input(id, uid, user.username, input, cat_name, store_name)))
}

async fn list(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<Vec<EntryResponseDto>>> {
    let since = q.opt_str("since");
    let until = q.opt_str("until");
    let parse = |s: &str| parse_local_date(s).ok_or(AppError::DateParse);
    let entries = match (since, until) {
        (None, None) => {
            let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
            entries_of_user(&st.db, user.id).await?
        }
        (s, u) => {
            let from = match &s {
                Some(s) => parse(s)?,
                None => NaiveDate::from_ymd_opt(1970, 1, 1).unwrap(),
            };
            let to = match &u {
                Some(u) => parse(u)?,
                None => NaiveDate::from_ymd_opt(9999, 12, 31).unwrap(),
            };
            let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
            entries_between(&st.db, user.id, from, to).await?
        }
    };
    Ok(Json(entry_dtos(&st.db, entries).await?))
}

async fn find_entry(db: &PgPool, id: i64) -> AppResult<Option<Entry>> {
    Ok(sqlx::query_as::<_, Entry>(&format!("SELECT {ENTRY_COLS} FROM entry WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await?)
}

async fn update(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    JsonBody(req): JsonBody<EntryRequest>,
) -> AppResult<Json<EntryResponseDto>> {
    let id = path_id("entryId", &id)?;
    let input = req.into_input()?;
    let existing = find_entry(&st.db, id).await?.ok_or_else(|| AppError::bad(format!("Entry not found with id: {id}")))?;
    if existing.user_id != uid {
        return Err(AppError::bad("You do not have permission to update this entry."));
    }
    let (cat_name, store_name) = check_refs(&st.db, uid, &input).await?;
    sqlx::query(
        "UPDATE entry SET category_id=$1, store_id=$2, fund_pool_id=$3, type=$4, amount=$5, entry_date=$6,
            exclude_from_simulation=$7, memo=$8, note=$9, updated_at=$10 WHERE id=$11",
    )
    .bind(input.category_id)
    .bind(input.store_id)
    .bind(input.fund_pool_id)
    .bind(input.kind)
    .bind(input.amount)
    .bind(input.date)
    .bind(input.exclude)
    .bind(&input.memo)
    .bind(&input.note)
    .bind(crate::time::db_stamp())
    .bind(id)
    .execute(&st.db)
    .await?;
    let username: String = sqlx::query_scalar(r#"SELECT username FROM "user" WHERE id = $1"#)
        .bind(uid)
        .fetch_one(&st.db)
        .await?;
    Ok(Json(response_from_input(id, uid, username, input, cat_name, store_name)))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("entryId", &id)?;
    let existing = find_entry(&st.db, id).await?.ok_or_else(|| AppError::bad(format!("Entry not found with id: {id}")))?;
    if existing.user_id != uid {
        return Err(AppError::bad("You do not have permission to delete this entry."));
    }
    sqlx::query("DELETE FROM entry WHERE id = $1").bind(id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_all(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<StatusCode> {
    let user = require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    sqlx::query("DELETE FROM entry WHERE user_id = $1").bind(user.id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}
