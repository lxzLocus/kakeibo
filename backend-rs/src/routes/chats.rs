//! `/chats`（Java: controller/ChatController.java, service/ChatService.java）
//!
//! - 非ストリーミング送信は Java と同じく 1 トランザクション（LLM 失敗時はユーザーメッセージも残らない）
//! - SSE 送信は「準備（ユーザーメッセージ保存）」「LLM ストリーミング」「確定（AI メッセージ保存）」の 3 段
//! - 履歴が長くなったら古い部分を要約、会話からユーザーメモリを学習、最初の数ターンは関連質問を生成
//! - ツール（関数呼び出し）対応は自動判定して user_llm_config.supports_tools にキャッシュ

use std::convert::Infallible;
use std::time::Duration;

use axum::body::Body;
use axum::extract::multipart::MultipartRejection;
use axum::extract::{Multipart, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::Engine;
use bytes::Bytes;
use chrono::{Datelike, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_string, path_id, JsonBody, OptJsonBody, UserId, Violations};
use crate::javafmt::{format_date, is_blank, java_round, trim, utf16_len, utf16_prefix, yen};
use crate::models::{ChatMessage, ChatSession, FixedCost};
use crate::routes::analytics::{analyze_for, monthly_summary};
use crate::services::llm::{self, message, LlmConfig, CLIENT_GONE};
use crate::services::posting::FIXED_COST_COLS;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/chats/memory", get(get_memory).delete(clear_memory).patch(memory_as_session_id))
        .route("/chats", get(list_sessions).post(create_session))
        .route("/chats/{sessionId}", get(get_session_h).patch(update_title).delete(delete_session))
        .route("/chats/{sessionId}/messages", get(list_messages).post(send_message))
        .route("/chats/{sessionId}/messages/stream", post(send_message_stream))
        .route("/chats/{sessionId}/messages/{messageId}", patch(edit_message).delete(delete_message))
}

const DEFAULT_TITLE: &str = "新しいチャット";
const KEEP_RECENT_MESSAGES: usize = 6;
const SUMMARY_TRIGGER_CHARS: usize = 4000;
const RELATED_MAX_TURNS: i64 = 2;
const RELATED_QUESTION_COUNT: usize = 3;
const SSE_TIMEOUT: Duration = Duration::from_secs(180);

const SESSION_COLS: &str = "id, user_id, title, summary, summarized_until_message_id, created_at, updated_at";
const MESSAGE_COLS: &str = "id, session_id, role, content, content_type, image_path, created_at";

// ---------------------------------------------------------------------------
// DTO
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatSessionResponseDto {
    id: i64,
    title: String,
    message_count: i64,
    #[serde(serialize_with = "crate::javafmt::ldt::serialize")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "crate::javafmt::ldt::option::serialize")]
    updated_at: Option<NaiveDateTime>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatMessageResponseDto {
    id: i64,
    session_id: i64,
    role: String,
    content: String,
    image_url: Option<String>,
    #[serde(serialize_with = "crate::javafmt::ldt::serialize")]
    created_at: NaiveDateTime,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageResponseDto {
    user_message: ChatMessageResponseDto,
    ai_message: ChatMessageResponseDto,
    related_questions: Vec<String>,
}

fn msg_dto(m: &ChatMessage) -> ChatMessageResponseDto {
    ChatMessageResponseDto {
        id: m.id,
        session_id: m.session_id,
        role: m.role.clone(),
        content: m.content.clone(),
        image_url: m.image_path.as_ref().map(|p| format!("/api/images/{p}")),
        created_at: m.created_at,
    }
}

async fn session_dto(db: &PgPool, s: ChatSession) -> AppResult<ChatSessionResponseDto> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_message WHERE session_id = $1")
        .bind(s.id)
        .fetch_one(db)
        .await?;
    Ok(ChatSessionResponseDto { id: s.id, title: s.title, message_count: count, created_at: s.created_at, updated_at: s.updated_at })
}

// ---------------------------------------------------------------------------
// DB ヘルパー
// ---------------------------------------------------------------------------

async fn get_session(conn: &mut PgConnection, uid: i64, sid: i64) -> AppResult<ChatSession> {
    sqlx::query_as::<_, ChatSession>(&format!("SELECT {SESSION_COLS} FROM chat_session WHERE id = $1 AND user_id = $2"))
        .bind(sid)
        .bind(uid)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| AppError::bad(format!("チャットが見つかりません: {sid}")))
}

async fn history(conn: &mut PgConnection, sid: i64) -> AppResult<Vec<ChatMessage>> {
    Ok(sqlx::query_as::<_, ChatMessage>(&format!(
        "SELECT {MESSAGE_COLS} FROM chat_message WHERE session_id = $1 ORDER BY created_at ASC, id ASC"
    ))
    .bind(sid)
    .fetch_all(conn)
    .await?)
}

async fn find_message(conn: &mut PgConnection, sid: i64, mid: i64) -> AppResult<ChatMessage> {
    sqlx::query_as::<_, ChatMessage>(&format!("SELECT {MESSAGE_COLS} FROM chat_message WHERE id = $1 AND session_id = $2"))
        .bind(mid)
        .bind(sid)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| AppError::bad(format!("メッセージが見つかりません: {mid}")))
}

async fn save_message(
    conn: &mut PgConnection,
    sid: i64,
    role: &str,
    content: &str,
    image_path: Option<&str>,
    content_type: Option<&str>,
) -> AppResult<ChatMessage> {
    Ok(sqlx::query_as::<_, ChatMessage>(&format!(
        "INSERT INTO chat_message (session_id, role, content, content_type, image_path, created_at)
         VALUES ($1,$2,$3,$4,$5,$6) RETURNING {MESSAGE_COLS}"
    ))
    .bind(sid)
    .bind(role)
    .bind(content)
    .bind(content_type)
    .bind(image_path)
    .bind(crate::time::db_stamp())
    .fetch_one(conn)
    .await?)
}

/// Hibernate の dirty checking 相当: 変更があったときだけ UPDATE（updated_at も更新）。
async fn save_session_if_dirty(conn: &mut PgConnection, s: &mut ChatSession, original: &ChatSession) -> AppResult<()> {
    if s.title == original.title && s.summary == original.summary && s.summarized_until_message_id == original.summarized_until_message_id
    {
        return Ok(());
    }
    let now = crate::time::db_stamp();
    sqlx::query("UPDATE chat_session SET title=$1, summary=$2, summarized_until_message_id=$3, updated_at=$4 WHERE id=$5")
        .bind(&s.title)
        .bind(&s.summary)
        .bind(s.summarized_until_message_id)
        .bind(now)
        .bind(s.id)
        .execute(conn)
        .await?;
    s.updated_at = Some(now);
    Ok(())
}

async fn memory_of(conn: &mut PgConnection, uid: i64) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar::<_, Option<String>>("SELECT content FROM user_memory WHERE user_id = $1")
        .bind(uid)
        .fetch_optional(conn)
        .await?
        .flatten())
}

fn convo_text(msgs: &[ChatMessage]) -> String {
    let mut s = String::new();
    for m in msgs {
        s.push_str(if m.role == "user" { "ユーザー: " } else { "アシスタント: " });
        s.push_str(&m.content);
        s.push('\n');
    }
    s
}

// ---------------------------------------------------------------------------
// セッション・メモリの API
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct MemoryDto {
    content: String,
}

async fn get_memory(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<MemoryDto>> {
    let mut conn = st.db.acquire().await?;
    Ok(Json(MemoryDto { content: memory_of(&mut conn, uid).await?.unwrap_or_default() }))
}

async fn clear_memory(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<StatusCode> {
    sqlx::query("DELETE FROM user_memory WHERE user_id = $1").bind(uid).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Spring では PATCH /chats/memory は `/{sessionId}` にマッチし、"memory" の型変換エラー（400）になる。
async fn memory_as_session_id(UserId(_): UserId) -> AppError {
    AppError::TypeMismatch("sessionId".into())
}

async fn list_sessions(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<ChatSessionResponseDto>>> {
    let rows = sqlx::query_as::<_, ChatSession>(&format!(
        "SELECT {SESSION_COLS} FROM chat_session WHERE user_id = $1 ORDER BY updated_at DESC"
    ))
    .bind(uid)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for s in rows {
        out.push(session_dto(&st.db, s).await?);
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TitleRequest {
    #[serde(deserialize_with = "de_opt_string")]
    title: Option<String>,
}

async fn create_session(
    State(st): State<AppState>,
    UserId(uid): UserId,
    OptJsonBody(req): OptJsonBody<TitleRequest>,
) -> AppResult<(StatusCode, Json<ChatSessionResponseDto>)> {
    let title = req.and_then(|r| r.title).filter(|t| !is_blank(t)).map(|t| trim(&t).to_string()).unwrap_or(DEFAULT_TITLE.into());
    let now = crate::time::db_stamp();
    let s = sqlx::query_as::<_, ChatSession>(&format!(
        "INSERT INTO chat_session (user_id, title, summary, summarized_until_message_id, created_at, updated_at)
         VALUES ($1,$2,NULL,NULL,$3,$3) RETURNING {SESSION_COLS}"
    ))
    .bind(uid)
    .bind(&title)
    .bind(now)
    .fetch_one(&st.db)
    .await?;
    Ok((StatusCode::CREATED, Json(session_dto(&st.db, s).await?)))
}

async fn get_session_h(State(st): State<AppState>, UserId(uid): UserId, Path(sid): Path<String>) -> AppResult<Json<ChatSessionResponseDto>> {
    let sid = path_id("sessionId", &sid)?;
    let mut conn = st.db.acquire().await?;
    let s = get_session(&mut conn, uid, sid).await?;
    drop(conn);
    Ok(Json(session_dto(&st.db, s).await?))
}

async fn update_title(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(sid): Path<String>,
    JsonBody(req): JsonBody<TitleRequest>,
) -> AppResult<Json<ChatSessionResponseDto>> {
    let sid = path_id("sessionId", &sid)?;
    let mut v = Violations::new();
    v.not_blank("title", &req.title, "must not be blank");
    if let Some(t) = &req.title {
        if utf16_len(t) > 100 {
            v.add("title", "size must be between 0 and 100");
        }
    }
    v.finish()?;
    let mut tx = st.db.begin().await?;
    let original = get_session(&mut tx, uid, sid).await?;
    let mut s = original.clone();
    s.title = trim(req.title.as_deref().unwrap()).to_string();
    save_session_if_dirty(&mut tx, &mut s, &original).await?;
    tx.commit().await?;
    Ok(Json(session_dto(&st.db, s).await?))
}

async fn delete_session(State(st): State<AppState>, UserId(uid): UserId, Path(sid): Path<String>) -> AppResult<StatusCode> {
    let sid = path_id("sessionId", &sid)?;
    let mut tx = st.db.begin().await?;
    let s = get_session(&mut tx, uid, sid).await?;
    sqlx::query("DELETE FROM chat_message WHERE session_id = $1").bind(s.id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM chat_session WHERE id = $1").bind(s.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_messages(State(st): State<AppState>, UserId(uid): UserId, Path(sid): Path<String>) -> AppResult<Json<Vec<ChatMessageResponseDto>>> {
    let sid = path_id("sessionId", &sid)?;
    let mut conn = st.db.acquire().await?;
    let s = get_session(&mut conn, uid, sid).await?;
    Ok(Json(history(&mut conn, s.id).await?.iter().map(msg_dto).collect()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditRequest {
    #[serde(deserialize_with = "de_opt_string")]
    content: Option<String>,
}

async fn edit_message(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path((sid, mid)): Path<(String, String)>,
    JsonBody(req): JsonBody<EditRequest>,
) -> AppResult<Json<ChatMessageResponseDto>> {
    let sid = path_id("sessionId", &sid)?;
    let mid = path_id("messageId", &mid)?;
    let mut v = Violations::new();
    v.not_blank("content", &req.content, "must not be blank");
    if let Some(c) = &req.content {
        if utf16_len(c) > 4000 {
            v.add("content", "size must be between 0 and 4000");
        }
    }
    v.finish()?;
    let mut tx = st.db.begin().await?;
    let s = get_session(&mut tx, uid, sid).await?;
    let mut m = find_message(&mut tx, s.id, mid).await?;
    m.content = trim(req.content.as_deref().unwrap()).to_string();
    sqlx::query("UPDATE chat_message SET content = $1 WHERE id = $2").bind(&m.content).bind(m.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(msg_dto(&m)))
}

async fn delete_message(State(st): State<AppState>, UserId(uid): UserId, Path((sid, mid)): Path<(String, String)>) -> AppResult<StatusCode> {
    let sid = path_id("sessionId", &sid)?;
    let mid = path_id("messageId", &mid)?;
    let mut tx = st.db.begin().await?;
    let s = get_session(&mut tx, uid, sid).await?;
    let m = find_message(&mut tx, s.id, mid).await?;
    sqlx::query("DELETE FROM chat_message WHERE session_id = $1 AND id >= $2").bind(s.id).bind(m.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// メッセージ送信
// ---------------------------------------------------------------------------

struct Upload {
    bytes: Vec<u8>,
    content_type: Option<String>,
}

/// multipart の `content`（既定 ""）と `file`（任意）を読む。multipart でなければ 500（Java 同様）。
async fn read_send_form(mp: Result<Multipart, MultipartRejection>) -> AppResult<(String, Option<Upload>)> {
    let mut mp = mp.map_err(|e| AppError::internal(format!("multipart: {e}")))?;
    let mut contents: Vec<String> = Vec::new();
    let mut file = None;
    while let Some(field) = mp.next_field().await.map_err(|e| AppError::internal(format!("multipart: {e}")))? {
        let name = field.name().unwrap_or("").to_string();
        let is_file = field.file_name().is_some();
        if name == "file" && is_file && file.is_none() {
            let content_type = field.content_type().map(|s| s.to_string());
            let bytes = field.bytes().await.map_err(|e| AppError::internal(format!("multipart: {e}")))?;
            file = Some(Upload { bytes: bytes.to_vec(), content_type });
        } else if name == "content" && !is_file {
            contents.push(field.text().await.map_err(|e| AppError::internal(format!("multipart: {e}")))?);
        }
    }
    // 同名パラメータが複数あれば Spring はカンマ連結する
    Ok((contents.join(","), file.filter(|f| !f.bytes.is_empty())))
}

/// アップロード画像を upload_dir に保存してファイル名を返す。
async fn save_image(st: &AppState, img: &Upload) -> AppResult<String> {
    let ct = img.content_type.as_deref().filter(|c| c.starts_with("image/")).ok_or_else(|| AppError::bad("画像ファイルを指定してください。"))?;
    let ext = match ct {
        "image/png" => ".png",
        "image/webp" => ".webp",
        "image/gif" => ".gif",
        _ => ".jpg",
    };
    let dir = &st.cfg.upload_dir;
    let name = format!("{}{}", uuid::Uuid::new_v4(), ext);
    let res = async {
        tokio::fs::create_dir_all(dir).await?;
        tokio::fs::write(dir.join(&name), &img.bytes).await
    }
    .await;
    res.map_err(|e| AppError::internal(format!("画像の保存に失敗しました: {e}")))?;
    Ok(name)
}

/// 画像付きメッセージを [テキスト, 画像(dataURL)] にする。失敗時 None。
async fn image_content(st: &AppState, m: &ChatMessage) -> Option<Value> {
    let path = m.image_path.as_ref()?;
    let bytes = tokio::fs::read(st.cfg.upload_dir.join(path)).await.ok()?;
    let ct = m.content_type.as_deref().filter(|c| c.starts_with("image/")).unwrap_or("image/jpeg");
    let data_url = format!("data:{ct};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes));
    let text = if is_blank(&m.content) { "この画像について相談したいです。" } else { m.content.as_str() };
    Some(json!([
        { "type": "text", "text": text },
        { "type": "image_url", "image_url": { "url": data_url } }
    ]))
}

/// 古い履歴を要約する（best-effort）。
async fn maybe_summarize(st: &AppState, conn: &mut PgConnection, s: &mut ChatSession, hist: &[ChatMessage], cfg: &LlmConfig) {
    let until = s.summarized_until_message_id.unwrap_or(0);
    let verbatim: Vec<&ChatMessage> = hist.iter().filter(|m| m.id > until).collect();
    if verbatim.len() <= KEEP_RECENT_MESSAGES {
        return;
    }
    let chars: usize = verbatim.iter().map(|m| utf16_len(&m.content)).sum();
    if chars <= SUMMARY_TRIGGER_CHARS {
        return;
    }
    let to_sum: Vec<ChatMessage> = verbatim[..verbatim.len() - KEEP_RECENT_MESSAGES].iter().map(|m| (*m).clone()).collect();
    if to_sum.is_empty() {
        return;
    }
    let prompt = format!(
        "あなたは家計相談チャットの会話を要約するアシスタントです。\n\
         後続の応答で文脈を保てるよう、会話の要点（ユーザーの家計状況・相談内容・アシスタントの助言や結論）を\
         日本語で簡潔にまとめてください。箇条書き可、全体で300文字程度。挨拶や相づちは省きます。\n\n\
         [これまでの要約（無ければ空）]\n{}\n\n[追加の会話]\n{}\n[更新後の要約のみを出力]",
        s.summary.as_deref().unwrap_or(""),
        convo_text(&to_sum)
    );
    if let Ok(new_sum) = llm::chat(&st.http, cfg, vec![message("user", prompt)], Some(512)).await {
        if !is_blank(&new_sum) {
            let original = s.clone();
            s.summary = Some(trim(&new_sum).to_string());
            s.summarized_until_message_id = Some(to_sum.last().unwrap().id);
            let _ = save_session_if_dirty(conn, s, &original).await;
        }
    }
}

fn judge(direction: &str) -> &'static str {
    match direction {
        "up" => "平常より増加",
        "down" => "平常より減少",
        "new" => "新規",
        _ => "ほぼ平常",
    }
}

fn long_value(d: &rust_decimal::Decimal) -> i64 {
    use rust_decimal::prelude::ToPrimitive;
    d.trunc().to_i64().unwrap_or(0)
}

/// 家計コンテキスト（今月の収支・本人の平常値との比較・固定費・目標）。失敗時は空文字。
async fn financial_context(db: &PgPool, uid: i64) -> String {
    financial_context_inner(db, uid).await.unwrap_or_default()
}

async fn financial_context_inner(db: &PgPool, uid: i64) -> AppResult<String> {
    let today = crate::time::today();
    let (y, mo) = (today.year(), today.month() as i32);
    let summary = monthly_summary(db, uid, y, mo).await?;
    let analysis = analyze_for(db, uid, y, mo).await?;
    let income = long_value(&summary.total_income);
    let expense = long_value(&summary.total_expense);
    let balance = long_value(&summary.balance);
    let mut sb = format!("# {} の家計スナップショット\n", summary.month);
    sb.push_str(&format!("- 収入 {} / 支出 {} / 収支 {}", yen(income), yen(expense), yen(balance)));
    if income > 0 {
        sb.push_str(&format!("（貯蓄率 {}%）", java_round((income - expense) as f64 * 100.0 / income as f64)));
    }
    sb.push('\n');
    if analysis.months_analyzed > 0 {
        sb.push_str(&format!(
            "- 今月の支出は、あなたの月次平均 {}（中央値 {}）と比べて ",
            yen(analysis.avg_monthly_expense),
            yen(analysis.median_monthly_expense)
        ));
        if let Some(vs) = analysis.total_vs_avg_pct {
            sb.push_str(&format!(
                "{}{}%{}",
                if vs >= 0.0 { "+" } else { "" },
                java_round(vs),
                if vs > 5.0 {
                    "（高め）"
                } else if vs < -5.0 {
                    "（低め・抑えられています）"
                } else {
                    "（ほぼ平常）"
                }
            ));
        }
        sb.push_str(&format!("。過去{}ヶ月で算出。\n", analysis.months_analyzed));
    } else {
        sb.push_str("- まだ過去データが少なく、平常値との比較はできません（数ヶ月記録すると精度が上がります）。\n");
    }
    if !analysis.categories.is_empty() {
        sb.push_str("\n## カテゴリ別（今月 / あなたの月次平均 / 平常か）\n");
        for c in analysis.categories.iter().take(8) {
            sb.push_str(&format!("- {}: {}", c.name, yen(c.amount)));
            if c.avg_amount > 0 {
                sb.push_str(&format!("（平均 {}", yen(c.avg_amount)));
                if let Some(d) = c.diff_pct {
                    sb.push_str(&format!(", {}{}%", if d >= 0.0 { "+" } else { "" }, java_round(d)));
                }
                sb.push_str(&format!(" {}）", judge(c.direction)));
            } else {
                sb.push_str("（新規）");
            }
            sb.push('\n');
        }
        sb.push_str("※「平常より増加/減少」は本人の月次平均との比較であり、金額の大小ではありません。\n");
    }
    let fixed = sqlx::query_as::<_, FixedCost>(&format!("SELECT {FIXED_COST_COLS} FROM fixed_cost WHERE user_id = $1 ORDER BY id ASC"))
        .bind(uid)
        .fetch_all(db)
        .await?;
    if !fixed.is_empty() {
        let total: i64 = fixed.iter().map(|f| long_value(&f.amount)).sum();
        sb.push_str(&format!("\n## 固定費（毎月ほぼ固定・簡単には削れない支出。合計 {}）\n", yen(total)));
        for f in fixed.iter().take(12) {
            sb.push_str(&format!("- {}: {}\n", f.name, yen(long_value(&f.amount))));
        }
    }
    if let Some(g) = crate::routes::goals::find_goal(db, uid).await? {
        let name = if is_blank(&g.target_name) { "貯蓄目標" } else { g.target_name.as_str() };
        sb.push_str(&format!("\n## 目標\n- {}：目標 {}", name, yen(long_value(&g.target_amount))));
        sb.push_str(&format!(" / 現在 {}", yen(long_value(&g.current_savings))));
        sb.push_str(&format!(" / 期限 {}", format_date(&g.target_date)));
        sb.push('\n');
    }
    Ok(sb)
}

/// LLM へ送るメッセージ列（system + 要約 + 逐語履歴）。
async fn build_api_messages(
    st: &AppState,
    conn: &mut PgConnection,
    uid: i64,
    s: &mut ChatSession,
    hist: &[ChatMessage],
    cfg: &LlmConfig,
) -> AppResult<Vec<Value>> {
    maybe_summarize(st, conn, s, hist, cfg).await;
    let ctx = financial_context(&st.db, uid).await;
    let mut system = st
        .prompts
        .load("prompts/chat/system.md", &[("financialContext", Some(&ctx))])
        .map_err(|e| AppError::internal(e))?;
    if let Some(mem) = memory_of(conn, uid).await?.filter(|m| !is_blank(m)) {
        system.push_str("\n\n# このユーザーについて分かっていること（過去の会話から自動学習した要点）\n");
        system.push_str(&mem);
    }
    if let Some(sum) = s.summary.as_deref().filter(|x| !is_blank(x)) {
        system.push_str("\n\n# これまでの会話の要約（参考。ユーザーには表示されていません）\n");
        system.push_str(sum);
    }
    let mut msgs = vec![message("system", system)];
    let until = s.summarized_until_message_id.unwrap_or(0);
    let verbatim: Vec<&ChatMessage> = hist.iter().filter(|m| m.id > until).collect();
    let last = verbatim.len().wrapping_sub(1);
    for (i, m) in verbatim.iter().enumerate() {
        if i == last && m.image_path.is_some() {
            if let Some(mm) = image_content(st, m).await {
                msgs.push(message(&m.role, mm));
                continue;
            }
        }
        msgs.push(message(&m.role, m.content.clone()));
    }
    Ok(msgs)
}

/// 関連質問（最初の数ターンのみ）。失敗時は空。
async fn maybe_related(st: &AppState, conn: &mut PgConnection, sid: i64, cfg: &LlmConfig) -> Vec<String> {
    let count: i64 = match sqlx::query_scalar("SELECT COUNT(*) FROM chat_message WHERE session_id = $1 AND role = 'assistant'")
        .bind(sid)
        .fetch_one(&mut *conn)
        .await
    {
        Ok(c) => c,
        Err(_) => return vec![],
    };
    if count > RELATED_MAX_TURNS {
        return vec![];
    }
    let Ok(hist) = history(conn, sid).await else { return vec![] };
    let from = hist.len().saturating_sub(6);
    let prompt = format!(
        "次は家計相談チャットの会話です。この流れでユーザーが次に尋ねそうな短い質問を{n}つ提案してください。\n\
         各質問は日本語で15〜30文字程度、1行に1つ、番号・記号・引用符なしで出力してください。\n\n{}\n質問({n}つ):",
        convo_text(&hist[from..]),
        n = RELATED_QUESTION_COUNT
    );
    match llm::chat(&st.http, cfg, vec![message("user", prompt)], Some(256)).await {
        Ok(raw) => parse_questions(&raw),
        Err(_) => vec![],
    }
}

/// 番号・記号・引用符を除いた質問リスト（最大 3 件）。Java の `\s` は ASCII 空白のみ。
pub fn parse_questions(raw: &str) -> Vec<String> {
    let re1 = regex::Regex::new(r"^[0-9０-９]+[.．)）、:：\- \t\n\x0B\x0C\r]*").unwrap();
    let re2 = regex::Regex::new(r#"^[「『"'・\-* \t\n\x0B\x0C\r]+"#).unwrap();
    let re3 = regex::Regex::new(r#"[」』"']+$"#).unwrap();
    let mut out = Vec::new();
    for line in regex::Regex::new(r"\r?\n").unwrap().split(raw) {
        let q = trim(line);
        let q = re1.replace(q, "");
        let q = re2.replace(&q, "");
        let q = re3.replace(&q, "");
        let q = trim(&q).to_string();
        if !is_blank(&q) {
            out.push(q);
        }
        if out.len() >= RELATED_QUESTION_COUNT {
            break;
        }
    }
    out
}

/// 会話からユーザーメモリを学習して保存する（best-effort）。
async fn update_memory(st: &AppState, conn: &mut PgConnection, uid: i64, sid: i64, cfg: &LlmConfig) {
    let Ok(hist) = history(conn, sid).await else { return };
    let Ok(existing) = memory_of(conn, uid).await else { return };
    let from = hist.len().saturating_sub(4);
    let prompt = format!(
        "あなたは家計相談アシスタントの「ユーザーメモリ」を管理します。\n\
         最新のやり取りから、今後の会話で役立つ『ユーザーについての永続的な情報』だけを抽出し、\
         既存メモリに統合して最新版を出力してください。\n\
         含める: 安定した事実（家族構成・働き方など）、価値観（お金をかけたい/削りたくない対象）、\
         目標・方針・制約。\n\
         含めない: 一時的な話題・その場限りの質問・月ごとに変わる金額・挨拶。\n\
         ルール: 箇条書き。重複や古い情報は統合・更新。最大10項目・全体600文字以内。日本語。\n\
         新しく覚えることが無ければ既存メモリをそのまま出力。既存も無く覚えることも無ければ NONE とだけ出力。\n\n\
         [既存メモリ]\n{}\n\n[最新のやり取り]\n{}\n[更新後のユーザーメモリのみを出力]",
        existing.as_deref().unwrap_or("(なし)"),
        convo_text(&hist[from..])
    );
    let Ok(updated) = llm::chat(&st.http, cfg, vec![message("user", prompt)], Some(512)).await else { return };
    let mut cleaned = trim(&updated).to_string();
    if is_blank(&cleaned) || cleaned.eq_ignore_ascii_case("NONE") {
        return;
    }
    if utf16_len(&cleaned) > 1200 {
        cleaned = utf16_prefix(&cleaned, 1200);
    }
    let now = crate::time::db_stamp();
    let row: Result<Option<(i64, Option<String>)>, _> = sqlx::query_as("SELECT id, content FROM user_memory WHERE user_id = $1")
        .bind(uid)
        .fetch_optional(&mut *conn)
        .await;
    let _ = match row {
        Ok(Some((id, old))) => {
            if old.as_deref() == Some(cleaned.as_str()) {
                return;
            }
            sqlx::query("UPDATE user_memory SET content = $1, updated_at = $2 WHERE id = $3")
                .bind(&cleaned)
                .bind(now)
                .bind(id)
                .execute(&mut *conn)
                .await
        }
        Ok(None) => {
            sqlx::query("INSERT INTO user_memory (user_id, content, updated_at) VALUES ($1,$2,$3)")
                .bind(uid)
                .bind(&cleaned)
                .bind(now)
                .execute(&mut *conn)
                .await
        }
        Err(e) => Err(e),
    };
}

/// 最初のメッセージから 15 文字程度のタイトルを作る。失敗時 None。
async fn generate_title(st: &AppState, cfg: &LlmConfig, first: &str) -> Option<String> {
    let prompt = format!("次の家計相談の最初のメッセージから、15文字以内の簡潔な日本語のタイトルだけを返してください（記号や引用符は不要）:\n{first}");
    let title = llm::chat(&st.http, cfg, vec![message("user", prompt)], Some(64)).await.ok()?;
    let re = regex::Regex::new(r#"^["'「『]|["'」』]$"#).unwrap();
    let mut t = re.replace_all(trim(&title), "").to_string();
    if utf16_len(&t) > 30 {
        t = utf16_prefix(&t, 30);
    }
    if is_blank(&t) { None } else { Some(t) }
}

// --- ツール ---

fn should_try_tools(cfg: &LlmConfig) -> bool {
    cfg.supports_tools.unwrap_or(true)
}

fn tool_specs() -> Value {
    let int_prop = |d: &str| json!({ "type": "integer", "description": d });
    json!([
        {
            "type": "function",
            "function": {
                "name": "get_month_summary",
                "description": "指定した年月の収入・支出・収支・カテゴリ別支出の合計を取得する。特定の月の実績を知りたいときに使う。",
                "parameters": {
                    "type": "object",
                    "properties": { "year": int_prop("西暦の年 例:2026"), "month": int_prop("月 1〜12") },
                    "required": ["year", "month"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "get_spending_analysis",
                "description": "指定した年月の支出を、ユーザー自身の過去平均・中央値と比較した分析（カテゴリ別に平常か急増かの判定を含む）を取得する。金額が多い費目が平常か異常かを見極めたいときに使う。",
                "parameters": {
                    "type": "object",
                    "properties": { "year": int_prop("西暦の年"), "month": int_prop("月 1〜12") },
                    "required": ["year", "month"]
                }
            }
        }
    ])
}

/// `toInt`: 数値は intValue（小数は切り捨て）、文字列は Math.round(parseDouble)、それ以外は既定値。
fn to_int(v: Option<&Value>, def: i32) -> i32 {
    match v {
        None | Some(Value::Null) => def,
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i as i32
            } else {
                crate::javafmt::java_d2i(n.as_f64().unwrap_or(0.0))
            }
        }
        Some(other) => {
            let s = match other {
                Value::String(s) => s.clone(),
                o => o.to_string(),
            };
            match crate::extract::parse_java_double(&s) {
                Ok(Some(d)) => java_round(d) as i32,
                _ => def,
            }
        }
    }
}

pub async fn execute_tool(db: &PgPool, uid: i64, name: &str, args: &str) -> String {
    let parsed: Result<serde_json::Map<String, Value>, String> = if is_blank(args) {
        Ok(serde_json::Map::new())
    } else {
        match serde_json::from_str::<Value>(args) {
            Ok(Value::Object(m)) => Ok(m),
            Ok(Value::Null) => Err("Cannot invoke \"java.util.Map.get(Object)\" because \"args\" is null".into()),
            Ok(_) => Err("Cannot deserialize value of type `java.util.LinkedHashMap<java.lang.String,java.lang.Object>`".into()),
            Err(e) => Err(e.to_string()),
        }
    };
    let res: Result<String, String> = async {
        let a = parsed?;
        let today = crate::time::today();
        let year = to_int(a.get("year"), today.year());
        let month = to_int(a.get("month"), today.month() as i32);
        match name {
            "get_month_summary" => {
                let s = monthly_summary(db, uid, year, month).await.map_err(|e| e.message())?;
                let mut sb = format!(
                    "{}: 収入 {} / 支出 {} / 収支 {}。",
                    s.month,
                    yen(long_value(&s.total_income)),
                    yen(long_value(&s.total_expense)),
                    yen(long_value(&s.balance))
                );
                if !s.by_category.is_empty() {
                    sb.push_str(" カテゴリ別: ");
                    for c in s.by_category.iter().take(12) {
                        sb.push_str(&format!("{} {}; ", c.name, yen(long_value(&c.amount))));
                    }
                }
                Ok(sb)
            }
            "get_spending_analysis" => {
                let a = analyze_for(db, uid, year, month).await.map_err(|e| e.message())?;
                let mut sb = format!("{} の分析: 今月支出 {}", a.month, yen(a.total_expense));
                if a.months_analyzed > 0 {
                    sb.push_str(&format!("（あなたの月次平均 {} / 中央値 {}）", yen(a.avg_monthly_expense), yen(a.median_monthly_expense)));
                } else {
                    sb.push_str("（比較できる過去データが不足）");
                }
                sb.push_str("。カテゴリ別[今月/平均/判定]: ");
                for c in a.categories.iter().take(12) {
                    sb.push_str(&format!("{} {}/{}/{}; ", c.name, yen(c.amount), yen(c.avg_amount), judge(c.direction)));
                }
                Ok(sb)
            }
            _ => Ok(format!("未対応のツールです: {name}")),
        }
    }
    .await;
    res.unwrap_or_else(|e| format!("ツール実行エラー: {e}"))
}

/// ツール付きで応答を得る。失敗したらツール無しで再試行し、対応可否をキャッシュする。
async fn reply_with_tools_or_fallback(st: &AppState, uid: i64, msgs: &[Value], cfg: &LlmConfig) -> AppResult<String> {
    if !should_try_tools(cfg) {
        return llm::chat(&st.http, cfg, msgs.to_vec(), Some(2048)).await;
    }
    let db = st.db.clone();
    let specs = tool_specs();
    let exec = |name: String, args: String| {
        let db = db.clone();
        async move { Ok::<String, String>(execute_tool(&db, uid, &name, &args).await) }
    };
    match llm::chat_with_tools(&st.http, cfg, msgs.to_vec(), &specs, exec, Some(2048)).await {
        Ok(r) => {
            llm::mark_tool_support(&st.db, uid, "CHAT", true).await;
            Ok(r)
        }
        Err(_) => {
            let r = llm::chat(&st.http, cfg, msgs.to_vec(), Some(2048)).await?;
            llm::mark_tool_support(&st.db, uid, "CHAT", false).await;
            Ok(r)
        }
    }
}

/// ユーザーメッセージの入力チェック（Java の sendMessage / prepareStream 冒頭）。
fn check_input(cfg: &LlmConfig, content: &str, image: &Option<Upload>) -> AppResult<String> {
    if image.is_some() && !cfg.supports_vision {
        return Err(AppError::bad(
            "このチャットモデルは画像に対応していません。設定で画像対応モデルを指定し「画像対応」をONにしてください。",
        ));
    }
    let text = trim(content).to_string();
    if text.is_empty() && image.is_none() {
        return Err(AppError::bad("メッセージを入力してください。"));
    }
    Ok(text)
}

async fn send_message(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(sid): Path<String>,
    mp: Result<Multipart, MultipartRejection>,
) -> AppResult<Json<SendMessageResponseDto>> {
    let sid = path_id("sessionId", &sid)?;
    let (content, image) = read_send_form(mp).await?;
    let mut tx = st.db.begin().await?;
    let original = get_session(&mut tx, uid, sid).await?;
    let mut session = original.clone();
    let cfg = llm::decrypted_config(&st.db, &st.enc, uid, "CHAT").await?;
    let text = check_input(&cfg, &content, &image)?;
    let saved = match &image {
        Some(img) => Some(save_image(&st, img).await?),
        None => None,
    };
    let ct = image.as_ref().and_then(|i| i.content_type.clone());
    let user_msg = save_message(&mut tx, sid, "user", &text, saved.as_deref(), ct.as_deref()).await?;
    let hist = history(&mut tx, sid).await?;
    let msgs = build_api_messages(&st, &mut tx, uid, &mut session, &hist, &cfg).await?;
    let reply = reply_with_tools_or_fallback(&st, uid, &msgs, &cfg).await?;
    let ai_msg = save_message(&mut tx, sid, "assistant", trim(&reply), None, None).await?;
    if session.title == DEFAULT_TITLE {
        let first = if text.is_empty() { "画像の相談" } else { text.as_str() };
        if let Some(t) = generate_title(&st, &cfg, first).await {
            session.title = t;
        }
    }
    save_session_if_dirty(&mut tx, &mut session, &original).await?;
    update_memory(&st, &mut tx, uid, sid, &cfg).await;
    let related = maybe_related(&st, &mut tx, sid, &cfg).await;
    tx.commit().await?;
    Ok(Json(SendMessageResponseDto { user_message: msg_dto(&user_msg), ai_message: msg_dto(&ai_msg), related_questions: related }))
}

// --- SSE ---

fn sse_event(name: &str, data: &impl Serialize) -> Bytes {
    let json = serde_json::to_string(data).unwrap_or_else(|_| "null".into());
    Bytes::from(format!("event:{name}\ndata:{json}\n\n"))
}

struct StreamPrep {
    user_msg: ChatMessage,
    msgs: Vec<Value>,
    cfg: LlmConfig,
    first_text: String,
}

async fn prepare_stream(st: &AppState, uid: i64, sid: i64, content: &str, image: Option<Upload>) -> AppResult<StreamPrep> {
    let mut tx = st.db.begin().await?;
    let original = get_session(&mut tx, uid, sid).await?;
    let mut session = original.clone();
    let cfg = llm::decrypted_config(&st.db, &st.enc, uid, "CHAT").await?;
    let text = check_input(&cfg, content, &image)?;
    let saved = match &image {
        Some(img) => Some(save_image(st, img).await?),
        None => None,
    };
    let ct = image.as_ref().and_then(|i| i.content_type.clone());
    let user_msg = save_message(&mut tx, sid, "user", &text, saved.as_deref(), ct.as_deref()).await?;
    let hist = history(&mut tx, sid).await?;
    let msgs = build_api_messages(st, &mut tx, uid, &mut session, &hist, &cfg).await?;
    tx.commit().await?;
    let first_text = if text.is_empty() { "画像の相談".to_string() } else { text };
    Ok(StreamPrep { user_msg, msgs, cfg, first_text })
}

struct Finalized {
    ai_msg: ChatMessage,
    related: Vec<String>,
    title: String,
}

async fn finalize_stream(st: &AppState, uid: i64, sid: i64, cfg: &LlmConfig, reply: &str, first: &str) -> AppResult<Finalized> {
    let mut tx = st.db.begin().await?;
    let original = get_session(&mut tx, uid, sid).await?;
    let mut session = original.clone();
    let ai_msg = save_message(&mut tx, sid, "assistant", trim(reply), None, None).await?;
    if session.title == DEFAULT_TITLE {
        if let Some(t) = generate_title(st, cfg, first).await {
            session.title = t;
        }
    }
    save_session_if_dirty(&mut tx, &mut session, &original).await?;
    update_memory(st, &mut tx, uid, sid, cfg).await;
    let related = maybe_related(st, &mut tx, sid, cfg).await;
    tx.commit().await?;
    Ok(Finalized { ai_msg, related, title: session.title })
}

/// SSE のパイプライン。送信に失敗（クライアント切断）したら Err(CLIENT_GONE)。
async fn stream_pipeline(st: AppState, uid: i64, sid: i64, content: String, image: Option<Upload>, out: mpsc::UnboundedSender<Bytes>) {
    let send = |b: Bytes| out.send(b).is_ok();
    let result: AppResult<()> = async {
        let prep = prepare_stream(&st, uid, sid, &content, image).await?;
        if !send(sse_event("user", &msg_dto(&prep.user_msg))) {
            return Err(AppError::Internal(CLIENT_GONE.into()));
        }
        let reply = if should_try_tools(&prep.cfg) {
            let r = reply_with_tools_or_fallback(&st, uid, &prep.msgs, &prep.cfg).await?;
            if !send(sse_event("chunk", &json!({ "text": r }))) {
                return Err(AppError::Internal(CLIENT_GONE.into()));
            }
            r
        } else {
            let out_c = out.clone();
            let out_r = out.clone();
            let mut on_reasoning = move |t: &str| out_r.send(sse_event("reasoning", &json!({ "text": t }))).is_ok();
            llm::chat_stream(
                &st.http,
                &prep.cfg,
                prep.msgs.clone(),
                Some(2048),
                move |t: &str| out_c.send(sse_event("chunk", &json!({ "text": t }))).is_ok(),
                Some(&mut on_reasoning),
            )
            .await?
        };
        let fin = finalize_stream(&st, uid, sid, &prep.cfg, &reply, &prep.first_text).await?;
        if !send(sse_event("done", &msg_dto(&fin.ai_msg))) {
            return Err(AppError::Internal(CLIENT_GONE.into()));
        }
        if !is_blank(&fin.title) {
            send(sse_event("title", &json!({ "title": fin.title })));
        }
        if !fin.related.is_empty() {
            send(sse_event("related", &json!({ "questions": fin.related })));
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        if matches!(&e, AppError::Internal(m) if m == CLIENT_GONE) {
            return;
        }
        tracing::warn!("chat stream error: userId={uid} sessionId={sid}: {}", e.message());
        send(sse_event("error", &json!({ "message": e.message() })));
    }
}

async fn send_message_stream(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(sid): Path<String>,
    mp: Result<Multipart, MultipartRejection>,
) -> AppResult<Response> {
    let sid = path_id("sessionId", &sid)?;
    let (content, image) = read_send_form(mp).await?;
    let (tx, rx) = mpsc::unbounded_channel::<Bytes>();
    tokio::spawn(async move {
        // SseEmitter(180 秒) のタイムアウト。超えたら打ち切る（以降の送信は失敗扱い）
        let _ = tokio::time::timeout(SSE_TIMEOUT, stream_pipeline(st, uid, sid, content, image, tx)).await;
    });
    let stream = tokio_stream::wrappers::UnboundedReceiverStream::new(rx).map(Ok::<Bytes, Infallible>);
    Ok((
        [(header::CONTENT_TYPE, "text/event-stream"), (header::CACHE_CONTROL, "no-cache")],
        Body::from_stream(stream),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_cleaned() {
        let q = parse_questions("1. 「食費を減らすには？」\n２）固定費の見直し方は\n- 'ボーナスの使い道'\n\n4. 余分");
        assert_eq!(q, vec!["食費を減らすには？", "固定費の見直し方は", "ボーナスの使い道"]);
    }

    #[test]
    fn tool_int_args() {
        assert_eq!(to_int(Some(&json!(2026)), 1), 2026);
        assert_eq!(to_int(Some(&json!(7.9)), 1), 7);
        assert_eq!(to_int(Some(&json!("7.5")), 1), 8);
        assert_eq!(to_int(Some(&json!("x")), 1), 1);
        assert_eq!(to_int(None, 3), 3);
    }
}
