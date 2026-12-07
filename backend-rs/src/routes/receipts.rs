//! `/receipts/scan`（Java: controller/ReceiptController.java, service/ReceiptOcrService.java,
//! service/ReceiptCandidateService.java）
//!
//! photo → OCR(Tesseract CLI) → LLM(テキスト補正) → JSON → （フロントで確認）→ /entries
//! directOcr=true の場合は画像を直接 Vision LLM へ送る。画像は保存しない。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::extract::multipart::MultipartRejection;
use axum::extract::{Multipart, State};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use unicode_normalization::UnicodeNormalization;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_i64, de_opt_string, UserId};
use crate::javafmt::{is_blank, java_hashmap_order, java_string_hash, strip, trim};
use crate::services::llm::{self, message};

pub fn router() -> Router<AppState> {
    Router::new().route("/receipts/scan", post(scan))
}

const OCR_LANG: &str = "jpn+eng";
const OCR_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct ReceiptDraftDto {
    #[serde(deserialize_with = "de_opt_string")]
    entry_date: Option<String>,
    #[serde(deserialize_with = "de_opt_i64")]
    total_amount: Option<i64>,
    #[serde(deserialize_with = "de_opt_string")]
    store_name: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    suggested_category_name: Option<String>,
    items: Option<Vec<Option<ReceiptItem>>>,
    #[serde(deserialize_with = "de_opt_string")]
    memo: Option<String>,
}

#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(default)]
struct ReceiptItem {
    #[serde(deserialize_with = "de_opt_string")]
    name: Option<String>,
    #[serde(deserialize_with = "de_opt_i64")]
    price: Option<i64>,
}

struct Upload {
    bytes: Vec<u8>,
    content_type: Option<String>,
}

/// multipart の `file` パートを読む。multipart でない・パートが無い場合は Java 同様 500。
async fn read_file(mp: Result<Multipart, MultipartRejection>) -> AppResult<Upload> {
    let mut mp = mp.map_err(|e| AppError::internal(format!("multipart: {e}")))?;
    while let Some(field) = mp.next_field().await.map_err(|e| AppError::internal(format!("multipart: {e}")))? {
        if field.name() == Some("file") && field.file_name().is_some() {
            let content_type = field.content_type().map(|s| s.to_string());
            let bytes = field.bytes().await.map_err(|e| AppError::internal(format!("multipart: {e}")))?;
            return Ok(Upload { bytes: bytes.to_vec(), content_type });
        }
    }
    Err(AppError::internal("Required part 'file' is not present."))
}

async fn scan(State(st): State<AppState>, UserId(uid): UserId, mp: Result<Multipart, MultipartRejection>) -> AppResult<Json<ReceiptDraftDto>> {
    let file = read_file(mp).await?;
    if file.bytes.is_empty() {
        return Err(AppError::bad("画像ファイルが空です。"));
    }
    if !file.content_type.as_deref().is_some_and(|c| c.starts_with("image/")) {
        return Err(AppError::bad("画像ファイルを指定してください。"));
    }
    let cfg = llm::decrypted_config(&st.db, &st.enc, uid, "VISION").await?;
    let mut draft = if cfg.direct_ocr {
        let (stores, cats) = defaults(&st.db, uid).await?;
        let prompt = st
            .prompts
            .load(
                "prompts/receipt/direct.md",
                &[("candidateStores", Some(&join_or(&stores))), ("candidateCategories", Some(&join_or(&cats)))],
            )
            .map_err(|e| AppError::internal(e))?;
        let raw = llm::chat_with_image(&st.http, &cfg, &prompt, &file.bytes, file.content_type.as_deref()).await?;
        parse_draft(&raw)?
    } else {
        let text = run_ocr(&file).await?;
        if is_blank(&text) {
            return Err(AppError::bad("画像から文字を読み取れませんでした。明るく・ピントの合った写真でお試しください。"));
        }
        let text: String = text.nfkc().collect();
        let (stores, cats) = suggest(&st.db, uid, &text).await?;
        let prompt = st
            .prompts
            .load(
                "prompts/receipt/correct.md",
                &[
                    ("ocrText", Some(&text)),
                    ("candidateStores", Some(&join_or(&stores))),
                    ("candidateCategories", Some(&join_or(&cats))),
                ],
            )
            .map_err(|e| AppError::internal(e))?;
        let raw = llm::chat(&st.http, &cfg, vec![message("user", prompt)], Some(1024)).await?;
        parse_draft(&raw)?
    };
    draft.memo = Some(build_item_memo(&draft));
    Ok(Json(draft))
}

fn join_or(v: &[String]) -> String {
    if v.is_empty() { "（なし）".into() } else { v.join(", ") }
}

fn parse_draft(raw: &str) -> AppResult<ReceiptDraftDto> {
    let json = extract_json(raw)?;
    serde_json::from_str(&json)
        .map_err(|e| AppError::internal(format!("レシートの解析結果を読み取れませんでした。別の画像でお試しください。 ({e})")))
}

fn build_item_memo(d: &ReceiptDraftDto) -> String {
    let mut sb = String::new();
    if let Some(s) = d.store_name.as_deref().filter(|s| !is_blank(s)) {
        sb.push_str(trim(s));
        sb.push('\n');
    }
    for item in d.items.iter().flatten().flatten() {
        let Some(name) = item.name.as_deref().filter(|n| !is_blank(n)) else { continue };
        sb.push_str(trim(name));
        if let Some(p) = item.price {
            sb.push_str(&format!(", {p}"));
        }
        sb.push('\n');
    }
    strip(&sb).to_string()
}

/// LLM 応答から JSON 部分を取り出す（コードフェンス除去・括弧の対応・不足分の補完）。
pub fn extract_json(text: &str) -> AppResult<String> {
    let cleaned = text.replace("```json", "").replace("```", "");
    let cleaned = trim(&cleaned);
    let start = cleaned.find('{').ok_or_else(|| AppError::bad("JSONが見つかりませんでした。"))?;
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    for (i, c) in cleaned[start..].char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(cleaned[start..start + i + 1].to_string());
                }
            }
            _ => {}
        }
    }
    let mut s = cleaned[start..].to_string();
    for _ in 0..depth.max(0) {
        s.push('}');
    }
    Ok(s)
}

fn extension_of(ct: Option<&str>) -> &'static str {
    match ct {
        Some("image/png") => ".png",
        Some("image/webp") => ".webp",
        Some("image/gif") => ".gif",
        _ => ".jpg",
    }
}

/// `tesseract <tmp> stdout -l jpn+eng --psm 6`（30 秒でタイムアウト）
async fn run_ocr(file: &Upload) -> AppResult<String> {
    let name = format!("receipt-{}{}", uuid::Uuid::new_v4().simple(), extension_of(file.content_type.as_deref()));
    let path = std::env::temp_dir().join(name);
    tokio::fs::write(&path, &file.bytes)
        .await
        .map_err(|e| AppError::internal(format!("OCR処理中にエラーが発生しました: {e}")))?;
    let result = async {
        let child = tokio::process::Command::new("tesseract")
            .arg(&path)
            .args(["stdout", "-l", OCR_LANG, "--psm", "6"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AppError::internal(format!("OCR処理中にエラーが発生しました: {e}")))?;
        let out = match tokio::time::timeout(OCR_TIMEOUT, child.wait_with_output()).await {
            Err(_) => return Err(AppError::internal("OCR処理がタイムアウトしました。")),
            Ok(Err(e)) => return Err(AppError::internal(format!("OCR処理中にエラーが発生しました: {e}"))),
            Ok(Ok(o)) => o,
        };
        if !out.status.success() {
            return Err(AppError::internal(format!("OCR処理に失敗しました: {}", String::from_utf8_lossy(&out.stderr))));
        }
        Ok(trim(&String::from_utf8_lossy(&out.stdout)).to_string())
    }
    .await;
    let _ = tokio::fs::remove_file(&path).await;
    result
}

// ---------------------------------------------------------------------------
// 候補（ReceiptCandidateService）
// ---------------------------------------------------------------------------

const MAX_STORES: usize = 5;
const MAX_CATEGORIES: usize = 5;
const STORE_MATCH_THRESHOLD: f64 = 0.5;

/// 小文字化して空白（\s と全角スペース）を除く。
fn normalize(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | '　')).collect()
}

fn bigrams(s: &str) -> HashSet<String> {
    let units: Vec<u16> = s.encode_utf16().collect();
    (0..units.len().saturating_sub(1)).map(|i| String::from_utf16_lossy(&units[i..i + 2])).collect()
}

fn bigram_containment(hay: &str, needle: &str) -> f64 {
    let nn = bigrams(needle);
    if nn.is_empty() {
        return if hay.contains(needle) { 1.0 } else { 0.0 };
    }
    let hn = bigrams(hay);
    nn.iter().filter(|b| hn.contains(*b)).count() as f64 / nn.len() as f64
}

struct RefData {
    store_names: Vec<String>,
    /// (名前, 種別)
    categories: Vec<(String, String)>,
    /// (種別, カテゴリ名, 店舗名)
    entries: Vec<(String, Option<String>, Option<String>)>,
}

async fn load_ref(db: &PgPool, uid: i64) -> AppResult<Option<RefData>> {
    if !crate::routes::users::user_exists(db, uid).await? {
        return Ok(None);
    }
    let stores = crate::routes::stores::stores_of_user(db, uid).await?;
    let cats = crate::routes::categories::categories_of_user(db, uid).await?;
    let entries = crate::routes::entries::entries_of_user(db, uid).await?;
    let cat_name: HashMap<i64, String> = cats.iter().map(|c| (c.id, c.name.clone())).collect();
    let store_name: HashMap<i64, String> = stores.iter().map(|s| (s.id, s.name.clone())).collect();
    Ok(Some(RefData {
        store_names: stores.iter().map(|s| s.name.clone()).collect(),
        categories: cats.iter().map(|c| (c.name.clone(), c.kind.clone())).collect(),
        entries: entries
            .iter()
            .map(|e| (e.kind.clone(), cat_name.get(&e.category_id).cloned(), e.store_id.and_then(|s| store_name.get(&s).cloned())))
            .collect(),
    }))
}

/// OCR テキストに関連度の高い店舗・カテゴリ候補。
async fn suggest(db: &PgPool, uid: i64, ocr: &str) -> AppResult<(Vec<String>, Vec<String>)> {
    let Some(r) = load_ref(db, uid).await? else { return Ok((vec![], vec![])) };
    if is_blank(ocr) {
        return Ok((vec![], vec![]));
    }
    let norm = normalize(ocr);
    let mut store_scores: Vec<(String, f64)> = Vec::new();
    for s in &r.store_names {
        let name = normalize(s);
        if is_blank(&name) {
            continue;
        }
        let sc = if norm.contains(&name) { 2.0 } else { bigram_containment(&norm, &name) };
        if sc >= STORE_MATCH_THRESHOLD {
            store_scores.push((s.clone(), sc));
        }
    }
    store_scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    let top_stores: Vec<String> = store_scores.into_iter().take(MAX_STORES).map(|(s, _)| s).collect();
    let best = top_stores.first().map(|s| normalize(s));

    let mut freq: HashMap<String, i64> = HashMap::new();
    let mut co: HashMap<String, i64> = HashMap::new();
    for (kind, cat, store) in &r.entries {
        let Some(cn) = cat else { continue };
        if kind != "EXPENSE" {
            continue;
        }
        *freq.entry(cn.clone()).or_default() += 1;
        if let (Some(b), Some(s)) = (&best, store) {
            if normalize(s) == *b {
                *co.entry(cn.clone()).or_default() += 1;
            }
        }
    }
    let max_freq = freq.values().copied().max().unwrap_or(1);
    let mut cat_scores: Vec<(String, f64)> = r
        .categories
        .iter()
        .filter(|(_, k)| k == "EXPENSE")
        .map(|(cn, _)| {
            let f = *freq.get(cn).unwrap_or(&0) as f64 / max_freq as f64;
            let name = if norm.contains(&normalize(cn)) { 1.0 } else { 0.0 };
            let c = if *co.get(cn).unwrap_or(&0) > 0 { 1.0 } else { 0.0 };
            (cn.clone(), f + name * 1.5 + c * 2.0)
        })
        .collect();
    cat_scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok((top_stores, cat_scores.into_iter().take(MAX_CATEGORIES).map(|(c, _)| c).collect()))
}

/// 画像を直接送る場合の候補（店舗は利用頻度上位、カテゴリは支出カテゴリを頻度順に最大 12）。
async fn defaults(db: &PgPool, uid: i64) -> AppResult<(Vec<String>, Vec<String>)> {
    let Some(r) = load_ref(db, uid).await? else { return Ok((vec![], vec![])) };
    let mut store_freq: Vec<(String, i64)> = Vec::new();
    let mut cat_freq: HashMap<String, i64> = HashMap::new();
    for (kind, cat, store) in &r.entries {
        if kind != "EXPENSE" {
            continue;
        }
        if let Some(s) = store {
            match store_freq.iter_mut().find(|(n, _)| n == s) {
                Some((_, c)) => *c += 1,
                None => store_freq.push((s.clone(), 1)),
            }
        }
        if let Some(c) = cat {
            *cat_freq.entry(c.clone()).or_default() += 1;
        }
    }
    // HashMap<String, Long> の反復順 → 頻度の降順で安定ソート
    let keyed = store_freq.into_iter().map(|e| {
        let h = java_string_hash(&e.0);
        (e, h)
    }).collect();
    let mut stores: Vec<(String, i64)> = java_hashmap_order(keyed);
    stores.sort_by(|a, b| b.1.cmp(&a.1));
    let mut cats: Vec<&String> = r.categories.iter().filter(|(_, k)| k == "EXPENSE").map(|(n, _)| n).collect();
    cats.sort_by(|a, b| cat_freq.get(*b).unwrap_or(&0).cmp(cat_freq.get(*a).unwrap_or(&0)));
    Ok((
        stores.into_iter().take(MAX_STORES).map(|(s, _)| s).collect(),
        cats.into_iter().take(12).cloned().collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_extraction() {
        assert_eq!(extract_json("```json\n{\"a\":{\"b\":\"}\"}}\n```").unwrap(), "{\"a\":{\"b\":\"}\"}}");
        assert_eq!(extract_json("前置き {\"a\":{\"b\":1").unwrap(), "{\"a\":{\"b\":1}}");
        assert!(extract_json("none").is_err());
    }

    #[test]
    fn memo_and_similarity() {
        let d: ReceiptDraftDto = serde_json::from_str(
            r#"{"storeName":" イオン ","items":[{"name":"牛乳","price":"198"},null,{"name":" "},{"name":"卵"}],"x":1}"#,
        )
        .unwrap();
        assert_eq!(build_item_memo(&d), "イオン\n牛乳, 198\n卵");
        assert_eq!(normalize("Ａ B　c"), "ａbc");
        assert!((bigram_containment("いおんもーる", "いおん") - 1.0).abs() < 1e-9);
        assert_eq!(bigram_containment("abc", "x"), 0.0);
    }
}
