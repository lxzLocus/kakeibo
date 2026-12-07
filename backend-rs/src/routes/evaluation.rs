//! `/evaluation`（Java: controller/EvaluationController.java）

use axum::extract::State;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Serialize;

use crate::app::AppState;
use crate::error::AppResult;
use crate::extract::{QueryParams, UserId};
use crate::javafmt::ldt_to_string;
use crate::models::UserEvaluation;
use crate::services::evaluation as svc;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/evaluation", get(get_eval))
        .route("/evaluation/frequency", put(set_frequency))
        .route("/evaluation/run", post(run))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EvaluationResponseDto {
    frequency: String,
    /// `LocalDateTime.toString()`（秒が 0 なら省略される Java の形式）
    last_run_at: Option<String>,
    summary: Option<String>,
}

fn to_dto(e: &UserEvaluation) -> EvaluationResponseDto {
    EvaluationResponseDto {
        frequency: e.frequency.clone(),
        last_run_at: e.last_run_at.as_ref().map(ldt_to_string),
        summary: svc::summary_of(e),
    }
}

async fn get_eval(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<EvaluationResponseDto>> {
    let mut tx = st.db.begin().await?;
    let e = svc::get_or_create(&mut tx, uid).await?;
    tx.commit().await?;
    Ok(Json(to_dto(&e)))
}

async fn set_frequency(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<EvaluationResponseDto>> {
    let f = q.req_str("frequency")?;
    Ok(Json(to_dto(&svc::update_frequency(&st.db, uid, &f).await?)))
}

async fn run(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<EvaluationResponseDto>> {
    Ok(Json(to_dto(&svc::run_now(&st.db, uid).await?)))
}
