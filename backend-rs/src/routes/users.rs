//! `/users`（Java: controller/UserController.java, service/impl/UserServiceImpl.java）

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_string, JsonBody, UserId};
use crate::javafmt::{is_blank, trim, utf16_len};
use crate::models::User;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/users/register", post(register))
        .route("/users/login", post(login))
        .route("/users/me", get(me))
        .route("/users/me/profile", put(update_profile))
        .route("/users/me/password", put(change_password))
}

#[derive(Serialize)]
pub struct UserResponseDto {
    pub id: i64,
    pub username: String,
    pub email: String,
}

impl From<User> for UserResponseDto {
    fn from(u: User) -> Self {
        UserResponseDto { id: u.id, username: u.username, email: u.email }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RegisterRequest {
    #[serde(deserialize_with = "de_opt_string")]
    username: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    email: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    password: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LoginRequest {
    #[serde(deserialize_with = "de_opt_string")]
    email: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    password: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct UpdateProfileRequest {
    #[serde(deserialize_with = "de_opt_string")]
    username: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    email: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ChangePasswordRequest {
    #[serde(deserialize_with = "de_opt_string")]
    current_password: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    new_password: Option<String>,
}

// ---------------------------------------------------------------------------
// BCrypt（Spring Security 7 の BCryptPasswordEncoder と同じ挙動）
// ---------------------------------------------------------------------------

/// `encode`: null → null、72 バイト超 → IllegalArgumentException。
pub async fn bcrypt_encode(raw: Option<String>) -> AppResult<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    if raw.len() > 72 {
        return Err(AppError::bad("password cannot be more than 72 bytes"));
    }
    tokio::task::spawn_blocking(move || {
        bcrypt::hash_with_result(raw, 10)
            .map(|h| Some(h.format_for_version(bcrypt::Version::TwoA)))
            .map_err(|e| AppError::internal(format!("bcrypt: {e}")))
    })
    .await
    .map_err(|e| AppError::internal(e.to_string()))?
}

/// `matches`: 生パスワードが null/空、72 バイト超、ハッシュが BCrypt 形式でない → false。
pub async fn bcrypt_matches(raw: Option<String>, hash: String) -> bool {
    let Some(raw) = raw else { return false };
    if raw.is_empty() || raw.len() > 72 || hash.is_empty() {
        return false;
    }
    tokio::task::spawn_blocking(move || bcrypt::verify(raw, &hash).unwrap_or(false)).await.unwrap_or(false)
}

// ---------------------------------------------------------------------------

pub async fn find_user(db: &PgPool, id: i64) -> AppResult<Option<User>> {
    Ok(sqlx::query_as::<_, User>(r#"SELECT id, username, email, password, created_at FROM "user" WHERE id = $1"#)
        .bind(id)
        .fetch_optional(db)
        .await?)
}

/// `userRepository.findById(id).orElseThrow(() -> new IllegalArgumentException(msg))`
pub async fn require_user(db: &PgPool, id: i64, msg: impl Into<String>) -> AppResult<User> {
    find_user(db, id).await?.ok_or_else(|| AppError::bad(msg))
}

pub async fn user_exists(db: &PgPool, id: i64) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, bool>(r#"SELECT EXISTS(SELECT 1 FROM "user" WHERE id = $1)"#)
        .bind(id)
        .fetch_one(db)
        .await?)
}

async fn exists_by_email(db: &PgPool, email: &Option<String>) -> AppResult<bool> {
    let Some(email) = email else { return Ok(false) };
    Ok(sqlx::query_scalar::<_, bool>(r#"SELECT EXISTS(SELECT 1 FROM "user" WHERE email = $1)"#)
        .bind(email)
        .fetch_one(db)
        .await?)
}

async fn register(State(st): State<AppState>, JsonBody(req): JsonBody<RegisterRequest>) -> AppResult<Json<UserResponseDto>> {
    if exists_by_email(&st.db, &req.email).await? {
        return Err(AppError::bad("Email is already in use."));
    }
    let encoded = bcrypt_encode(req.password).await?;
    // username/email/password が null なら NOT NULL 制約違反（Java 版も 500）
    let user = sqlx::query_as::<_, User>(
        r#"INSERT INTO "user" (username, email, password, created_at) VALUES ($1, $2, $3, $4)
           RETURNING id, username, email, password, created_at"#,
    )
    .bind(req.username)
    .bind(req.email)
    .bind(encoded)
    .bind(crate::time::now())
    .fetch_one(&st.db)
    .await?;
    Ok(Json(user.into()))
}

async fn login(State(st): State<AppState>, JsonBody(req): JsonBody<LoginRequest>) -> AppResult<Json<UserResponseDto>> {
    let user = match &req.email {
        None => None,
        Some(e) => sqlx::query_as::<_, User>(
            r#"SELECT id, username, email, password, created_at FROM "user" WHERE email = $1"#,
        )
        .bind(e)
        .fetch_optional(&st.db)
        .await?,
    };
    let user = user.ok_or_else(|| AppError::bad("Invalid email or password."))?;
    if bcrypt_matches(req.password, user.password.clone()).await {
        Ok(Json(user.into()))
    } else {
        Err(AppError::bad("Invalid email or password."))
    }
}

async fn me(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<UserResponseDto>> {
    let u = require_user(&st.db, uid, "ユーザーが見つかりません。").await?;
    Ok(Json(u.into()))
}

async fn update_profile(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(req): JsonBody<UpdateProfileRequest>,
) -> AppResult<Json<UserResponseDto>> {
    let mut u = require_user(&st.db, uid, "ユーザーが見つかりません。").await?;
    if let Some(name) = req.username.as_deref().filter(|n| !is_blank(n)) {
        u.username = trim(name).to_string();
    }
    if let Some(email) = req.email.as_deref().filter(|e| !is_blank(e)) {
        let e = trim(email).to_string();
        if e.to_lowercase() != u.email.to_lowercase() && exists_by_email(&st.db, &Some(e.clone())).await? {
            return Err(AppError::bad("このメールアドレスは既に使われています。"));
        }
        u.email = e;
    }
    sqlx::query(r#"UPDATE "user" SET username = $1, email = $2 WHERE id = $3"#)
        .bind(&u.username)
        .bind(&u.email)
        .bind(u.id)
        .execute(&st.db)
        .await?;
    Ok(Json(u.into()))
}

async fn change_password(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(req): JsonBody<ChangePasswordRequest>,
) -> AppResult<impl IntoResponse> {
    let u = require_user(&st.db, uid, "ユーザーが見つかりません。").await?;
    match &req.new_password {
        Some(p) if utf16_len(p) >= 6 => {}
        _ => return Err(AppError::bad("新しいパスワードは6文字以上にしてください。")),
    }
    let current = Some(req.current_password.unwrap_or_default());
    if !bcrypt_matches(current, u.password.clone()).await {
        return Err(AppError::bad("現在のパスワードが正しくありません。"));
    }
    let encoded = bcrypt_encode(req.new_password).await?;
    sqlx::query(r#"UPDATE "user" SET password = $1 WHERE id = $2"#)
        .bind(encoded)
        .bind(u.id)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
