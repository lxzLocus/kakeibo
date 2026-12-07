//! `/users/me/llm-config`（Java: controller/LlmConfigController.java）
//! 生の API キーは絶対にレスポンスへ含めない（マスク表示のみ）。

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_bool, de_opt_string, JsonBody, UserId};
use crate::services::llm;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/users/me/llm-config", get(get_all))
        .route("/users/me/llm-config/{purpose}", put(upsert).delete(remove))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LlmConfigResponseDto {
    configured: bool,
    base_url: Option<String>,
    model: Option<String>,
    has_key: bool,
    masked_key: Option<String>,
    supports_vision: bool,
    direct_ocr: bool,
}

#[derive(Serialize)]
struct LlmConfigsResponseDto {
    chat: LlmConfigResponseDto,
    vision: LlmConfigResponseDto,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct LlmConfigRequest {
    #[serde(deserialize_with = "de_opt_string")]
    base_url: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    model: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    api_key: Option<String>,
    #[serde(deserialize_with = "de_opt_bool")]
    supports_vision: Option<bool>,
    #[serde(deserialize_with = "de_opt_bool")]
    direct_ocr: Option<bool>,
}

fn parse_purpose(p: &str) -> AppResult<&'static str> {
    let up = crate::javafmt::trim(p).to_uppercase();
    llm::PURPOSES
        .iter()
        .find(|x| **x == up)
        .copied()
        .ok_or_else(|| AppError::bad("用途は chat または vision を指定してください。"))
}

async fn to_dto(st: &AppState, uid: i64, purpose: &str) -> AppResult<LlmConfigResponseDto> {
    Ok(match llm::masked(&st.db, &st.enc, uid, purpose).await? {
        Some(m) => LlmConfigResponseDto {
            configured: true,
            base_url: Some(m.base_url),
            model: Some(m.model),
            has_key: true,
            masked_key: Some(m.masked_key),
            supports_vision: m.supports_vision,
            direct_ocr: m.direct_ocr,
        },
        None => LlmConfigResponseDto {
            configured: false,
            base_url: None,
            model: None,
            has_key: false,
            masked_key: None,
            supports_vision: false,
            direct_ocr: false,
        },
    })
}

async fn get_all(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<LlmConfigsResponseDto>> {
    Ok(Json(LlmConfigsResponseDto { chat: to_dto(&st, uid, "CHAT").await?, vision: to_dto(&st, uid, "VISION").await? }))
}

async fn upsert(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(purpose): Path<String>,
    JsonBody(req): JsonBody<LlmConfigRequest>,
) -> AppResult<Json<LlmConfigResponseDto>> {
    let p = parse_purpose(&purpose)?;
    llm::upsert(
        &st.db,
        &st.enc,
        uid,
        p,
        req.base_url.as_deref(),
        req.model.as_deref(),
        req.api_key.as_deref(),
        req.supports_vision.unwrap_or(false),
        req.direct_ocr.unwrap_or(false),
    )
    .await?;
    Ok(Json(to_dto(&st, uid, p).await?))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(purpose): Path<String>) -> AppResult<StatusCode> {
    let p = parse_purpose(&purpose)?;
    llm::delete(&st.db, uid, p).await?;
    Ok(StatusCode::NO_CONTENT)
}
