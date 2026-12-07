//! OpenAI 互換 Chat Completions クライアント（Java: service/llm/LlmClient.java）と
//! ユーザーごとの LLM 設定（Java: service/LlmConfigService.java）。

use std::future::Future;
use std::time::Duration;

use base64::Engine;
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use sqlx::PgPool;

use crate::crypto::TextEncryptor;
use crate::error::{AppError, AppResult};
use crate::javafmt::{is_blank, strip, utf16_len, utf16_prefix};
use crate::models::UserLlmConfig;

/// ストリーミング中にクライアントが切断したことを表す内部エラー
pub const CLIENT_GONE: &str = "__client_gone__";

/// 非ストリーミング呼び出しの読み取りタイムアウト（Java: 120 秒）
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// 1 回の LLM 呼び出しに必要な接続情報（復号済み）。
#[derive(Clone)]
pub struct LlmConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub supports_vision: bool,
    pub direct_ocr: bool,
    pub supports_tools: Option<bool>,
}

impl std::fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "LlmConfig[baseUrl={}, model={}, apiKey=***REDACTED***, supportsVision={}, directOcr={}, supportsTools={:?}]",
            self.base_url, self.model, self.supports_vision, self.direct_ocr, self.supports_tools
        )
    }
}

/// `new Message(role, content)`（content が null なら省略）
pub fn message(role: &str, content: impl Into<Value>) -> Value {
    let content = content.into();
    if content.is_null() {
        json!({ "role": role })
    } else {
        json!({ "role": role, "content": content })
    }
}

fn llm_err(msg: impl Into<String>) -> AppError {
    AppError::Llm(msg.into())
}

fn validate(cfg: &LlmConfig) -> AppResult<()> {
    if is_blank(&cfg.base_url) || is_blank(&cfg.model) || is_blank(&cfg.api_key) {
        return Err(AppError::bad("LLMのAPI設定が未登録です。設定画面でベースURL・モデル・APIキーを登録してください。"));
    }
    Ok(())
}

/// ベース URL を chat completions エンドポイントに正規化する。
pub fn resolve_endpoint(base_url: &str) -> String {
    let mut t = crate::javafmt::trim(base_url);
    while let Some(s) = t.strip_suffix('/') {
        t = s;
    }
    if t.ends_with("/chat/completions") {
        t.to_string()
    } else if t.ends_with("/v1") {
        format!("{t}/chat/completions")
    } else {
        format!("{t}/v1/chat/completions")
    }
}

fn snippet(s: &str) -> String {
    if is_blank(s) {
        return "(空)".into();
    }
    let one: String = {
        let re = regex::Regex::new(r"\s+").unwrap();
        strip(&re.replace_all(s, " ")).to_string()
    };
    if utf16_len(&one) > 180 {
        format!("{}…", utf16_prefix(&one, 180))
    } else {
        one
    }
}

/// HTTP エラー応答を原因が分かるメッセージにする。`long_hint` は非ストリーミング版の詳しいヒント。
fn describe_status(status: u16, body: &str, endpoint: &str, model: &str, long_hint: bool) -> String {
    let trimmed = strip(body);
    let html = trimmed.starts_with('<');
    let hint = if html || status == 404 {
        if long_hint {
            "ベースURLがLLM APIのエンドポイントとして正しくない可能性があります。設定画面のベースURLを確認してください（例: OpenRouterは https://openrouter.ai/api/v1 、DeepSeekは https://api.deepseek.com 、LM Studioは http://localhost:1234/v1 ）。".to_string()
        } else {
            "ベースURLがLLM APIのエンドポイントとして正しくない可能性があります。".to_string()
        }
    } else if status == 401 || status == 403 {
        "APIキーが正しいか確認してください。".to_string()
    } else if status == 400 || status == 422 {
        format!("モデル名（{model}）やリクエスト内容がプロバイダで受け付けられませんでした。")
    } else {
        "しばらくしてから再度お試しください。".to_string()
    };
    let snip = if html { "(HTMLページが返されました)".to_string() } else { snippet(trimmed) };
    format!("LLM APIエラー (HTTP {status})。{hint} [接続先: {endpoint} / 応答: {snip}]")
}

fn connect_error(endpoint: &str, e: impl std::fmt::Display) -> AppError {
    llm_err(format!("LLM APIに接続できませんでした（接続先: {endpoint}）: {e}"))
}

/// JsonNode.asString 相当（文字列はそのまま、数値・真偽は文字列化、それ以外は空）
fn node_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// POST して本文（文字列）を返す。4xx/5xx は describe_status。
async fn post_json(http: &reqwest::Client, cfg: &LlmConfig, endpoint: &str, payload: &Value) -> AppResult<String> {
    let res = http
        .post(endpoint)
        .timeout(READ_TIMEOUT)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .json(payload)
        .send()
        .await
        .map_err(|e| connect_error(endpoint, e))?;
    let status = res.status().as_u16();
    let body = res.text().await.map_err(|e| connect_error(endpoint, e))?;
    if status >= 400 {
        return Err(llm_err(describe_status(status, &body, endpoint, &cfg.model, true)));
    }
    Ok(body)
}

/// テキストメッセージ列で呼び出し、assistant の本文を返す。
pub async fn chat(http: &reqwest::Client, cfg: &LlmConfig, messages: Vec<Value>, max_tokens: Option<i32>) -> AppResult<String> {
    validate(cfg)?;
    let mut payload = Map::new();
    payload.insert("model".into(), json!(cfg.model));
    payload.insert("messages".into(), Value::Array(messages));
    if let Some(m) = max_tokens {
        payload.insert("max_completion_tokens".into(), json!(m));
    }
    let endpoint = resolve_endpoint(&cfg.base_url);
    let body = post_json(http, cfg, &endpoint, &Value::Object(payload)).await?;
    // RestClient の ChatResponse へのデシリアライズ相当
    let root: Value = serde_json::from_str(&body).map_err(|e| connect_error(&endpoint, e))?;
    let empty = || llm_err(format!("LLMからのレスポンスが空でした。モデル名（{}）やベースURLが正しいか確認してください。", cfg.model));
    let choices = match root.get("choices") {
        None | Some(Value::Null) => return Err(empty()),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(connect_error(&endpoint, "choices is not an array")),
    };
    let first = choices.first().ok_or_else(empty)?;
    match first.get("message").and_then(|m| m.get("content")) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Null) | None => Err(llm_err(format!("LLMからの返答本文が空でした（モデル: {}）。", cfg.model))),
        Some(Value::Number(n)) => Ok(n.to_string()),
        Some(Value::Bool(b)) => Ok(b.to_string()),
        Some(_) => Err(connect_error(&endpoint, "content is not a string")),
    }
}

/// ツール（関数呼び出し）付き。ツール要求が来たら executor で実行して再問い合わせ（最大 5 回）。
pub async fn chat_with_tools<F, Fut>(
    http: &reqwest::Client,
    cfg: &LlmConfig,
    initial: Vec<Value>,
    tool_specs: &Value,
    mut executor: F,
    max_tokens: Option<i32>,
) -> AppResult<String>
where
    F: FnMut(String, String) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    validate(cfg)?;
    let endpoint = resolve_endpoint(&cfg.base_url);
    let mut convo = initial;
    let mut last = String::new();
    for _ in 0..5 {
        let mut payload = Map::new();
        payload.insert("model".into(), json!(cfg.model));
        payload.insert("messages".into(), Value::Array(convo.clone()));
        payload.insert("tools".into(), tool_specs.clone());
        payload.insert("tool_choice".into(), json!("auto"));
        if let Some(m) = max_tokens {
            payload.insert("max_completion_tokens".into(), json!(m));
        }
        let raw = post_json(http, cfg, &endpoint, &Value::Object(payload)).await?;
        let root: Value = serde_json::from_str(&raw).map_err(|_| llm_err("LLM応答の解析に失敗しました。"))?;
        let choices = root.get("choices").and_then(|c| c.as_array()).filter(|a| !a.is_empty());
        let Some(choices) = choices else {
            return Err(llm_err(format!("LLMからのレスポンスが空でした（モデル: {}）。", cfg.model)));
        };
        let msg = choices[0].get("message").cloned().unwrap_or(Value::Null);
        let content = match msg.get("content") {
            None | Some(Value::Null) => None,
            Some(v) => Some(node_text(Some(v))),
        };
        if let Some(c) = &content {
            last = c.clone();
        }
        if let Some(calls) = msg.get("tool_calls").and_then(|t| t.as_array()).filter(|a| !a.is_empty()) {
            convo.push(msg.clone());
            for tc in calls {
                let id = node_text(tc.get("id"));
                let name = node_text(tc.get("function").and_then(|f| f.get("name")));
                let args = node_text(tc.get("function").and_then(|f| f.get("arguments")));
                let args = if is_blank(&args) { "{}".to_string() } else { args };
                let result = match executor(name, args).await {
                    Ok(r) => r,
                    Err(e) => format!("ツール実行エラー: {e}"),
                };
                convo.push(json!({ "role": "tool", "tool_call_id": id, "content": result }));
            }
            continue;
        }
        if let Some(c) = content {
            if !is_blank(&c) {
                return Ok(c);
            }
        }
        return Ok(last);
    }
    Ok(last)
}

/// ストリーミング呼び出し。本文の差分は on_chunk、`delta.reasoning_content` は on_reasoning へ。
pub async fn chat_stream(
    http: &reqwest::Client,
    cfg: &LlmConfig,
    messages: Vec<Value>,
    max_tokens: Option<i32>,
    mut on_chunk: impl FnMut(&str) -> bool,
    mut on_reasoning: Option<&mut (dyn FnMut(&str) -> bool + Send)>,
) -> AppResult<String> {
    validate(cfg)?;
    let endpoint = resolve_endpoint(&cfg.base_url);
    let mut payload = Map::new();
    payload.insert("model".into(), json!(cfg.model));
    payload.insert("messages".into(), Value::Array(messages));
    payload.insert("stream".into(), json!(true));
    if let Some(m) = max_tokens {
        payload.insert("max_completion_tokens".into(), json!(m));
    }
    // Java の HttpRequest.timeout(120s) はレスポンスヘッダ受信までの制限
    let send = http
        .post(&endpoint)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .header("Accept", "text/event-stream")
        .body(Value::Object(payload).to_string())
        .send();
    let res = match tokio::time::timeout(READ_TIMEOUT, send).await {
        Err(_) => return Err(connect_error(&endpoint, "request timed out")),
        Ok(Err(e)) => return Err(connect_error(&endpoint, e)),
        Ok(Ok(r)) => r,
    };
    let status = res.status().as_u16();
    let mut stream = res.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    if status != 200 {
        // 先頭 50 行を区切りなしで連結（Java: lines().limit(50).reduce(a + b)）
        let mut all = Vec::new();
        while let Some(Ok(b)) = stream.next().await {
            all.extend_from_slice(&b);
            if all.iter().filter(|c| **c == b'\n').count() > 50 {
                break;
            }
        }
        let text = String::from_utf8_lossy(&all).into_owned();
        let joined: String = crate::javafmt::read_lines(&text).into_iter().take(50).collect();
        return Err(llm_err(describe_status(status, &joined, &endpoint, &cfg.model, false)));
    }
    let mut full = String::new();
    // コールバックが false を返したら（クライアント切断）読み取りを打ち切る
    let mut handle_line = |line: &str, full: &mut String| -> bool {
        if is_blank(line) {
            return true;
        }
        let data = match line.strip_prefix("data:") {
            Some(d) => crate::javafmt::trim(d),
            None => crate::javafmt::trim(line),
        };
        if data == "[DONE]" || !data.starts_with('{') {
            return true;
        }
        let Ok(node) = serde_json::from_str::<Value>(data) else { return true };
        let Some(delta) = node.get("choices").and_then(|c| c.as_array()).and_then(|a| a.first()).and_then(|c| c.get("delta")) else {
            return true;
        };
        if let Some(r) = on_reasoning.as_deref_mut() {
            if let Some(v) = delta.get("reasoning_content").filter(|v| !v.is_null()) {
                let piece = node_text(Some(v));
                if !piece.is_empty() && !r(&piece) {
                    return false;
                }
            }
        }
        if let Some(v) = delta.get("content").filter(|v| !v.is_null()) {
            let piece = node_text(Some(v));
            if !piece.is_empty() {
                full.push_str(&piece);
                if !on_chunk(&piece) {
                    return false;
                }
            }
        }
        true
    };
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                // Java は読み取り中の IOException を UncheckedIOException として投げる → 呼び出し側でエラー扱い
                return Err(connect_error(&endpoint, e));
            }
        };
        buf.extend_from_slice(&chunk);
        // 改行（\n, \r\n, \r）で区切って処理
        loop {
            let Some(pos) = buf.iter().position(|c| *c == b'\n' || *c == b'\r') else { break };
            let line = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let mut skip = pos + 1;
            if buf[pos] == b'\r' && buf.get(pos + 1) == Some(&b'\n') {
                skip += 1;
            }
            buf.drain(..skip);
            if !handle_line(&line, &mut full) {
                return Err(AppError::Internal(CLIENT_GONE.into()));
            }
        }
    }
    if !buf.is_empty() {
        let line = String::from_utf8_lossy(&buf).into_owned();
        if !handle_line(&line, &mut full) {
            return Err(AppError::Internal(CLIENT_GONE.into()));
        }
    }
    if full.is_empty() {
        return Err(llm_err(format!("LLMからの応答が空でした（モデル: {}）。", cfg.model)));
    }
    Ok(full)
}

/// テキスト + 画像 1 枚（data URL）で呼び出す。
pub async fn chat_with_image(http: &reqwest::Client, cfg: &LlmConfig, prompt: &str, image: &[u8], content_type: Option<&str>) -> AppResult<String> {
    let media = content_type.filter(|c| c.starts_with("image/")).unwrap_or("image/jpeg");
    let data_url = format!("data:{media};base64,{}", base64::engine::general_purpose::STANDARD.encode(image));
    let content = json!([
        { "type": "text", "text": prompt },
        { "type": "image_url", "image_url": { "url": data_url } }
    ]);
    chat(http, cfg, vec![message("user", content)], Some(2048)).await
}

// ---------------------------------------------------------------------------
// ユーザーごとの設定（user_llm_config）
// ---------------------------------------------------------------------------

pub const PURPOSES: [&str; 2] = ["CHAT", "VISION"];
const COLS: &str =
    "id, user_id, purpose, base_url, model, api_key_enc, supports_vision, direct_ocr, supports_tools, created_at, updated_at";

pub async fn find_config(db: &PgPool, uid: i64, purpose: &str) -> AppResult<Option<UserLlmConfig>> {
    Ok(sqlx::query_as::<_, UserLlmConfig>(&format!("SELECT {COLS} FROM user_llm_config WHERE user_id = $1 AND purpose = $2"))
        .bind(uid)
        .bind(purpose)
        .fetch_optional(db)
        .await?)
}

fn decrypt(enc: &TextEncryptor, s: &str) -> AppResult<String> {
    enc.decrypt(s).map_err(|e| AppError::internal(format!("Unable to decrypt: {e}")))
}

pub fn not_configured_message(purpose: &str) -> String {
    let label = if purpose == "VISION" { "画像・OCR用" } else { "チャット用" };
    format!("{label}のLLM API設定が未登録です。設定画面でベースURL・モデル・APIキーを登録してください。")
}

pub async fn decrypted_config(db: &PgPool, enc: &TextEncryptor, uid: i64, purpose: &str) -> AppResult<LlmConfig> {
    let c = find_config(db, uid, purpose).await?.ok_or_else(|| AppError::bad(not_configured_message(purpose)))?;
    Ok(LlmConfig {
        api_key: decrypt(enc, &c.api_key_enc)?,
        base_url: c.base_url,
        model: c.model,
        supports_vision: c.supports_vision,
        direct_ocr: c.direct_ocr,
        supports_tools: c.supports_tools,
    })
}

/// ツール対応の判定結果をキャッシュする（best-effort）。
pub async fn mark_tool_support(db: &PgPool, uid: i64, purpose: &str, supported: bool) {
    let r = sqlx::query("UPDATE user_llm_config SET supports_tools = $1, updated_at = $2 WHERE user_id = $3 AND purpose = $4")
        .bind(supported)
        .bind(crate::time::db_stamp())
        .bind(uid)
        .bind(purpose)
        .execute(db)
        .await;
    if let Err(e) = r {
        tracing::warn!("supports_tools の保存に失敗: {e}");
    }
}

pub struct MaskedConfig {
    pub base_url: String,
    pub model: String,
    pub masked_key: String,
    pub supports_vision: bool,
    pub direct_ocr: bool,
}

/// 末尾 4 文字（UTF-16 単位）以外を伏せる。
pub fn mask(key: &str) -> String {
    let units: Vec<u16> = key.encode_utf16().collect();
    if units.len() <= 4 {
        return "****".into();
    }
    format!("****{}", String::from_utf16_lossy(&units[units.len() - 4..]))
}

pub async fn masked(db: &PgPool, enc: &TextEncryptor, uid: i64, purpose: &str) -> AppResult<Option<MaskedConfig>> {
    let Some(c) = find_config(db, uid, purpose).await? else { return Ok(None) };
    let raw = decrypt(enc, &c.api_key_enc)?;
    Ok(Some(MaskedConfig {
        base_url: c.base_url,
        model: c.model,
        masked_key: mask(&raw),
        supports_vision: c.supports_vision,
        direct_ocr: c.direct_ocr,
    }))
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert(
    db: &PgPool,
    enc: &TextEncryptor,
    uid: i64,
    purpose: &str,
    base_url: Option<&str>,
    model: Option<&str>,
    raw_key: Option<&str>,
    supports_vision: bool,
    direct_ocr: bool,
) -> AppResult<()> {
    let base_url = base_url.filter(|s| !is_blank(s)).ok_or_else(|| AppError::bad("ベースURLを入力してください。"))?;
    let model = model.filter(|s| !is_blank(s)).ok_or_else(|| AppError::bad("モデル名を入力してください。"))?;
    let mut tx = db.begin().await?;
    let existing: Option<(i64, String)> =
        sqlx::query_as("SELECT id, api_key_enc FROM user_llm_config WHERE user_id = $1 AND purpose = $2")
            .bind(uid)
            .bind(purpose)
            .fetch_optional(&mut *tx)
            .await?;
    let key_enc = match raw_key.filter(|k| !is_blank(k)) {
        Some(k) => enc.encrypt(crate::javafmt::trim(k)),
        None => match &existing {
            Some((_, e)) => e.clone(),
            None => return Err(AppError::bad("APIキーを入力してください。")),
        },
    };
    let now = crate::time::db_stamp();
    let (base_url, model) = (crate::javafmt::trim(base_url), crate::javafmt::trim(model));
    match existing {
        Some((id, _)) => {
            sqlx::query(
                "UPDATE user_llm_config SET base_url=$1, model=$2, api_key_enc=$3, supports_vision=$4, direct_ocr=$5,
                    supports_tools=NULL, updated_at=$6 WHERE id=$7",
            )
            .bind(base_url)
            .bind(model)
            .bind(&key_enc)
            .bind(supports_vision)
            .bind(direct_ocr)
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query(
                "INSERT INTO user_llm_config (user_id, purpose, base_url, model, api_key_enc, supports_vision, direct_ocr,
                    supports_tools, created_at, updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,NULL,$8,$8)",
            )
            .bind(uid)
            .bind(purpose)
            .bind(base_url)
            .bind(model)
            .bind(&key_enc)
            .bind(supports_vision)
            .bind(direct_ocr)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

pub async fn delete(db: &PgPool, uid: i64, purpose: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM user_llm_config WHERE user_id = $1 AND purpose = $2")
        .bind(uid)
        .bind(purpose)
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_masks() {
        assert_eq!(resolve_endpoint(" https://openrouter.ai/api/v1/ "), "https://openrouter.ai/api/v1/chat/completions");
        assert_eq!(resolve_endpoint("https://api.deepseek.com"), "https://api.deepseek.com/v1/chat/completions");
        assert_eq!(resolve_endpoint("http://x/v1/chat/completions//"), "http://x/v1/chat/completions");
        assert_eq!(mask("sk-abcdef1234"), "****1234");
        assert_eq!(mask("abcd"), "****");
        assert_eq!(snippet("  a \n\t b  "), "a b");
        assert_eq!(snippet(""), "(空)");
    }
}
