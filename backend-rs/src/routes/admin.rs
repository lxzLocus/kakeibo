//! `/admin`（Java: controller/AdminController.java, service/AdminService.java）

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::NaiveDateTime;
use serde::Serialize;

use crate::app::AppState;
use crate::error::AppResult;
use crate::extract::UserId;
use crate::javafmt::{is_blank, utf16_len};
use crate::models::{FundPool, UserLlmConfig, UserMemory, POOL_COLS};
use crate::routes::users::require_user;
use crate::services::evaluation;

pub fn router() -> Router<AppState> {
    Router::new().route("/admin/overview", get(overview))
}

/// Java 版は jar マニフェストの Implementation-Version（pom の 0.1.0）
const VERSION: &str = "0.1.0";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdminOverviewDto {
    version: &'static str,
    counts: Counts,
    llm: Vec<LlmInfo>,
    memory: MemoryInfo,
    evaluation: EvaluationInfo,
    automation: AutomationInfo,
    pools: Vec<PoolInfo>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    entries: i64,
    categories: i64,
    stores: i64,
    pools: i64,
    transfers: i64,
    fixed_costs: i64,
    chat_sessions: i64,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct LlmInfo {
    purpose: &'static str,
    configured: bool,
    model: Option<String>,
    base_url: Option<String>,
    supports_vision: bool,
    supports_tools: Option<bool>,
    direct_ocr: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MemoryInfo {
    present: bool,
    length: i32,
    #[serde(serialize_with = "crate::javafmt::ldt::option::serialize")]
    updated_at: Option<NaiveDateTime>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EvaluationInfo {
    frequency: String,
    #[serde(serialize_with = "crate::javafmt::ldt::option::serialize")]
    last_run_at: Option<NaiveDateTime>,
    summary: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AutomationInfo {
    fixed_cost_posted_entries: i64,
    card_settlement_transfers: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PoolInfo {
    id: i64,
    name: String,
    kind: String,
    primary: bool,
    closing_day: Option<i32>,
    payment_day: Option<i32>,
    settlement_pool_id: Option<i64>,
    auto_settle: bool,
    settlement_offset_months: i32,
}

async fn count(db: &sqlx::PgPool, sql: &str, uid: i64) -> AppResult<i64> {
    Ok(sqlx::query_scalar(sql).bind(uid).fetch_one(db).await?)
}

async fn overview(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<AdminOverviewDto>> {
    let db = &st.db;
    require_user(db, uid, format!("User not found with id: {uid}")).await?;
    let counts = Counts {
        entries: count(db, "SELECT COUNT(*) FROM entry WHERE user_id = $1", uid).await?,
        categories: count(db, "SELECT COUNT(*) FROM category WHERE user_id = $1", uid).await?,
        stores: count(db, "SELECT COUNT(*) FROM store WHERE user_id = $1", uid).await?,
        pools: count(db, "SELECT COUNT(*) FROM fund_pool WHERE user_id = $1", uid).await?,
        transfers: count(db, "SELECT COUNT(*) FROM fund_transfer WHERE user_id = $1", uid).await?,
        fixed_costs: count(db, "SELECT COUNT(*) FROM fixed_cost WHERE user_id = $1", uid).await?,
        chat_sessions: count(db, "SELECT COUNT(*) FROM chat_session WHERE user_id = $1", uid).await?,
    };
    let mut llm = Vec::new();
    for p in ["CHAT", "VISION"] {
        let c = sqlx::query_as::<_, UserLlmConfig>(
            "SELECT id, user_id, purpose, base_url, model, api_key_enc, supports_vision, direct_ocr, supports_tools,
                    created_at, updated_at FROM user_llm_config WHERE user_id = $1 AND purpose = $2",
        )
        .bind(uid)
        .bind(p)
        .fetch_optional(db)
        .await?;
        llm.push(match c {
            Some(c) => LlmInfo {
                purpose: p,
                configured: true,
                model: Some(c.model),
                base_url: Some(c.base_url),
                supports_vision: c.supports_vision,
                supports_tools: c.supports_tools,
                direct_ocr: c.direct_ocr,
            },
            None => LlmInfo { purpose: p, ..Default::default() },
        });
    }
    let mem = sqlx::query_as::<_, UserMemory>("SELECT id, user_id, content, updated_at FROM user_memory WHERE user_id = $1")
        .bind(uid)
        .fetch_optional(db)
        .await?;
    let memory = match mem {
        Some(m) => MemoryInfo {
            present: m.content.as_deref().map(|c| !is_blank(c)).unwrap_or(false),
            length: m.content.as_deref().map(|c| utf16_len(c) as i32).unwrap_or(0),
            updated_at: m.updated_at,
        },
        None => MemoryInfo { present: false, length: 0, updated_at: None },
    };
    let evaluation = match evaluation::find(db, uid).await? {
        Some(e) => EvaluationInfo { frequency: e.frequency.clone(), last_run_at: e.last_run_at, summary: evaluation::summary_of(&e) },
        None => EvaluationInfo { frequency: "OFF".into(), last_run_at: None, summary: None },
    };
    let automation = AutomationInfo {
        fixed_cost_posted_entries: count(db, "SELECT COUNT(*) FROM entry WHERE user_id = $1 AND fixed_cost_id IS NOT NULL", uid).await?,
        card_settlement_transfers: count(db, "SELECT COUNT(*) FROM fund_transfer WHERE user_id = $1 AND auto_card_id IS NOT NULL", uid)
            .await?,
    };
    let pools = sqlx::query_as::<_, FundPool>(&format!(
        "SELECT {POOL_COLS} FROM fund_pool WHERE user_id = $1 ORDER BY sort_order ASC, id ASC"
    ))
    .bind(uid)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|p| PoolInfo {
        id: p.id,
        name: p.name,
        kind: p.kind,
        primary: p.is_primary,
        closing_day: p.closing_day,
        payment_day: p.payment_day,
        settlement_pool_id: p.settlement_pool_id,
        auto_settle: p.auto_settle,
        settlement_offset_months: p.settlement_offset_months,
    })
    .collect();
    Ok(Json(AdminOverviewDto { version: VERSION, counts, llm, memory, evaluation, automation, pools }))
}
