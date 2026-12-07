//! `/import`（Java: controller/ImportController.java, service/impl/ImportServiceImpl.java）
//! 「解析（副作用なし）」と「永続化」を分離。preview は保存せず、import は非エラー行のみ保存する。

use std::collections::{HashMap, HashSet};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_string, parse_big_decimal, JsonBody, UserId, Violations};
use crate::javafmt::{is_blank, parse_local_date, read_lines, trim};
use crate::models::{FundPool, POOL_COLS};
use crate::routes::users::require_user;
use crate::routes::{categories, stores};

pub fn router() -> Router<AppState> {
    Router::new().route("/import", post(import)).route("/import/preview", post(preview))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImportRequest {
    #[serde(deserialize_with = "de_opt_string")]
    format: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    content: Option<String>,
}

impl ImportRequest {
    fn validate(self) -> AppResult<(String, String)> {
        let mut v = Violations::new();
        v.not_blank("format", &self.format, "フォーマットは必須です（csv または markdown）");
        v.not_blank("content", &self.content, "インポートデータは必須です");
        v.finish()?;
        Ok((self.format.unwrap(), self.content.unwrap()))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportPreviewDto {
    total_rows: i32,
    ok_count: i32,
    warning_count: i32,
    error_count: i32,
    header_error: Option<String>,
    rows: Vec<ImportRowDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportResultDto {
    total_rows: i32,
    success_count: i32,
    error_count: i32,
    errors: Vec<String>,
    created_entry_ids: Vec<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportRowDto {
    line: i32,
    status: &'static str,
    message: Option<String>,
    date: Option<String>,
    #[serde(serialize_with = "crate::javafmt::ser_opt_dec")]
    amount: Option<Decimal>,
    #[serde(rename = "type")]
    kind: &'static str,
    category: String,
    new_category: bool,
    store: Option<String>,
    new_store: bool,
    memo: Option<String>,
    note: Option<String>,
    pool: String,
    exclude_from_simulation: bool,
}

/// 1行の解析結果。
struct Parsed {
    line: i32,
    status: &'static str,
    message: Option<String>,
    raw_date: Option<String>,
    date: Option<NaiveDate>,
    amount: Option<Decimal>,
    kind: &'static str,
    category: String,
    new_category: bool,
    store: Option<String>,
    new_store: bool,
    memo: Option<String>,
    note: Option<String>,
    pool_id: Option<i64>,
    pool_display: String,
    exclude: bool,
}

impl Parsed {
    fn new(line: i32) -> Self {
        Parsed {
            line,
            status: "OK",
            message: None,
            raw_date: None,
            date: None,
            amount: None,
            kind: "EXPENSE",
            category: String::new(),
            new_category: false,
            store: None,
            new_store: false,
            memo: None,
            note: None,
            pool_id: None,
            pool_display: "主口座".into(),
            exclude: false,
        }
    }
    fn importable(&self) -> bool {
        self.status != "ERROR"
    }
    fn set_error(&mut self, msg: String) {
        if self.status != "ERROR" {
            self.status = "ERROR";
            self.message = Some(msg);
        }
    }
    fn set_warning(&mut self, msg: String) {
        if self.status == "OK" {
            self.status = "WARNING";
            self.message = Some(msg);
        }
    }
    fn to_dto(&self) -> ImportRowDto {
        ImportRowDto {
            line: self.line,
            status: self.status,
            message: self.message.clone(),
            date: self.raw_date.clone(),
            amount: self.amount,
            kind: self.kind,
            category: self.category.clone(),
            new_category: self.new_category,
            store: self.store.clone(),
            new_store: self.new_store,
            memo: self.memo.clone(),
            note: self.note.clone(),
            pool: self.pool_display.clone(),
            exclude_from_simulation: self.exclude,
        }
    }
}

struct Outcome {
    header_error: Option<String>,
    rows: Vec<Parsed>,
}

fn cat_key(name: &str, kind: &str) -> String {
    format!("{}|{}", trim(name).to_lowercase(), kind)
}

fn mark_new_category(p: &mut Parsed, seen: &mut HashSet<String>) {
    if !p.importable() {
        return;
    }
    let key = cat_key(&p.category, p.kind);
    if seen.insert(key) {
        p.new_category = true;
    }
}

fn mark_new_store(p: &mut Parsed, seen: &mut HashSet<String>) {
    if !p.importable() {
        return;
    }
    let Some(s) = &p.store else { return };
    if seen.insert(trim(s).to_lowercase()) {
        p.new_store = true;
    }
}

fn empty_to_null(s: &str) -> Option<String> {
    if s.is_empty() { None } else { Some(s.to_string()) }
}

/// RFC4180 風の 1 行分割（引用符内のカンマ・"" エスケープ対応、複数行フィールドは非対応）。
fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        if in_quotes {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    cur.push('"');
                    it.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quotes = true;
        } else if c == ',' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

fn is_truthy(s: &str) -> bool {
    let v = trim(s).to_lowercase();
    matches!(v.as_str(), "1" | "true" | "yes" | "y" | "除外")
}

fn map_markdown_type(t: &str) -> String {
    if t.is_empty() {
        return "その他".into();
    }
    match t.to_lowercase().as_str() {
        "grocery" | "groceries" | "food" => "食費".into(),
        "transport" | "transportation" => "交通費".into(),
        "entertainment" | "fun" => "娯楽費".into(),
        "daily" | "household" => "日用品".into(),
        "social" => "交際費".into(),
        "communication" | "telecom" => "通信費".into(),
        _ => t.to_string(),
    }
}

async fn seen_sets(db: &PgPool, uid: i64) -> AppResult<(HashSet<String>, HashSet<String>)> {
    let cats = categories::categories_of_user(db, uid).await?;
    let stores = stores::stores_of_user(db, uid).await?;
    Ok((
        cats.iter().map(|c| cat_key(&c.name, &c.kind)).collect(),
        stores.iter().map(|s| trim(&s.name).to_lowercase()).collect(),
    ))
}

async fn parse_csv(db: &PgPool, uid: i64, content: &str) -> AppResult<Outcome> {
    let pools = sqlx::query_as::<_, FundPool>(&format!(
        "SELECT {POOL_COLS} FROM fund_pool WHERE user_id = $1 ORDER BY sort_order ASC, id ASC"
    ))
    .bind(uid)
    .fetch_all(db)
    .await?;
    let mut pool_by_name: HashMap<String, i64> = HashMap::new();
    for p in &pools {
        pool_by_name.insert(trim(&p.name).to_lowercase(), p.id);
    }
    let (mut seen_cats, mut seen_stores) = seen_sets(db, uid).await?;
    let mut rows = Vec::new();
    let lines = read_lines(content);
    let Some(header) = lines.first().filter(|h| !is_blank(h)) else {
        return Ok(Outcome { header_error: Some("CSVが空です".into()), rows });
    };
    let header = header.strip_prefix('\u{FEFF}').unwrap_or(header);
    let mut col: HashMap<String, usize> = HashMap::new();
    for (i, h) in parse_csv_line(header).iter().enumerate() {
        col.insert(trim(h).to_string(), i);
    }
    if !col.contains_key("日付") || !col.contains_key("金額") {
        return Ok(Outcome {
            header_error: Some(
                "必須カラム「日付」と「金額」がヘッダーに見つかりません。認識する列: 日付,金額,カテゴリ,店舗,メモ,タイプ,口座,備考,除外".into(),
            ),
            rows,
        });
    }
    for (idx, line) in lines.iter().enumerate().skip(1) {
        let line_num = idx as i32 + 1;
        if is_blank(line) {
            continue;
        }
        let cols = parse_csv_line(line);
        let get = |name: &str| -> String {
            match col.get(name) {
                Some(&i) if i < cols.len() => trim(&cols[i]).to_string(),
                _ => String::new(),
            }
        };
        let mut p = Parsed::new(line_num);
        let raw = get("日付");
        p.date = parse_local_date(&raw);
        if p.date.is_none() {
            p.set_error(format!("日付の形式が不正です（yyyy-MM-dd）: {raw}"));
        }
        p.raw_date = Some(raw);
        let amount_str = get("金額").replace(',', "");
        match parse_big_decimal(&amount_str) {
            Some(a) => {
                p.amount = Some(a);
                if a <= Decimal::ZERO {
                    p.set_error(format!("金額は0より大きい必要があります: {amount_str}"));
                }
            }
            None => p.set_error(format!("金額が数値ではありません: {amount_str}")),
        }
        let type_str = get("タイプ");
        p.kind = if type_str.eq_ignore_ascii_case("INCOME") || type_str == "収入" { "INCOME" } else { "EXPENSE" };
        let cat = get("カテゴリ");
        p.category = if cat.is_empty() { "その他".into() } else { cat };
        mark_new_category(&mut p, &mut seen_cats);
        let store = get("店舗");
        if !store.is_empty() {
            p.store = Some(store);
            mark_new_store(&mut p, &mut seen_stores);
        }
        p.memo = empty_to_null(&get("メモ"));
        let mut note = get("備考");
        if note.is_empty() {
            note = get("note");
        }
        p.note = empty_to_null(&note);
        let pool_name = get("口座");
        if !pool_name.is_empty() {
            match pool_by_name.get(&pool_name.to_lowercase()) {
                Some(id) => {
                    p.pool_id = Some(*id);
                    p.pool_display = pool_name;
                }
                None => {
                    p.pool_display = format!("主口座（未検出: {pool_name}）");
                    p.set_warning(format!("口座「{pool_name}」が見つからないため主口座に登録します"));
                }
            }
        }
        p.exclude = is_truthy(&get("除外"));
        rows.push(p);
    }
    Ok(Outcome { header_error: None, rows })
}

async fn parse_markdown(db: &PgPool, uid: i64, content: &str) -> AppResult<Outcome> {
    let (mut seen_cats, mut seen_stores) = seen_sets(db, uid).await?;
    let mut front: HashMap<String, String> = HashMap::new();
    let mut body: Vec<String> = Vec::new();
    let (mut in_front, mut done) = (false, false);
    for line in read_lines(content) {
        let t = trim(line);
        if t == "---" {
            if !in_front && !done {
                in_front = true;
                continue;
            } else if in_front {
                in_front = false;
                done = true;
                continue;
            }
        }
        if in_front {
            if let Some(ci) = t.find(':').filter(|i| *i > 0) {
                front.insert(trim(&t[..ci]).to_lowercase(), trim(&t[ci + 1..]).to_string());
            }
        } else if done {
            body.push(t.to_string());
        }
    }
    if front.is_empty() {
        return Ok(Outcome {
            header_error: Some("Markdownのフロントマッター（---で囲まれた部分）が見つかりません".into()),
            rows: vec![],
        });
    }
    let fm = |k: &str| front.get(k).cloned();
    let mut p = Parsed::new(1);
    let raw = fm("date").unwrap_or_default();
    if raw.is_empty() {
        p.set_error("フロントマッターに date が指定されていません".into());
    } else {
        p.date = parse_local_date(&raw);
        if p.date.is_none() {
            p.set_error(format!("date の形式が不正です: {raw}"));
        }
    }
    p.raw_date = Some(raw);
    let total = fm("total").unwrap_or_default();
    if total.is_empty() {
        p.set_error("フロントマッターに total が指定されていません".into());
    } else {
        match parse_big_decimal(&total.replace(',', "")) {
            Some(a) => {
                p.amount = Some(a);
                if a <= Decimal::ZERO {
                    p.set_error(format!("total は0より大きい必要があります: {total}"));
                }
            }
            None => p.set_error(format!("total が数値ではありません: {total}")),
        }
    }
    let hint = fm("type").or_else(|| fm("category")).unwrap_or_default();
    p.category = map_markdown_type(&hint);
    mark_new_category(&mut p, &mut seen_cats);
    let store = fm("store").unwrap_or_default();
    if !store.is_empty() {
        p.store = Some(store);
        mark_new_store(&mut p, &mut seen_stores);
    }
    let mut memo = String::new();
    for b in &body {
        let text = if b.starts_with("- ") || b.starts_with("* ") { trim(&b[2..]) } else { b.as_str() };
        if text.is_empty() {
            continue;
        }
        if !memo.is_empty() {
            memo.push_str(", ");
        }
        memo.push_str(text);
    }
    p.memo = empty_to_null(&memo);
    Ok(Outcome { header_error: None, rows: vec![p] })
}

async fn parse(db: &PgPool, uid: i64, format: &str, content: &str) -> AppResult<Outcome> {
    if format.eq_ignore_ascii_case("csv") {
        parse_csv(db, uid, content).await
    } else if format.eq_ignore_ascii_case("markdown") {
        parse_markdown(db, uid, content).await
    } else {
        Err(AppError::bad(format!("サポートされていないフォーマットです: {format}（csv または markdown を指定してください）")))
    }
}

async fn preview(State(st): State<AppState>, UserId(uid): UserId, JsonBody(req): JsonBody<ImportRequest>) -> AppResult<Json<ImportPreviewDto>> {
    let (format, content) = req.validate()?;
    require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    let out = parse(&st.db, uid, &format, &content).await?;
    let count = |s: &str| out.rows.iter().filter(|p| p.status == s).count() as i32;
    Ok(Json(ImportPreviewDto {
        total_rows: out.rows.len() as i32,
        ok_count: count("OK"),
        warning_count: count("WARNING"),
        error_count: count("ERROR"),
        header_error: out.header_error.clone(),
        rows: out.rows.iter().map(Parsed::to_dto).collect(),
    }))
}

async fn import(State(st): State<AppState>, UserId(uid): UserId, JsonBody(req): JsonBody<ImportRequest>) -> AppResult<Json<ImportResultDto>> {
    let (format, content) = req.validate()?;
    require_user(&st.db, uid, format!("User not found with id: {uid}")).await?;
    let out = parse(&st.db, uid, &format, &content).await?;
    if let Some(h) = out.header_error {
        return Ok(Json(ImportResultDto { total_rows: 0, success_count: 0, error_count: 1, errors: vec![h], created_entry_ids: vec![] }));
    }
    let mut tx = st.db.begin().await?;
    let mut messages = Vec::new();
    let mut created = Vec::new();
    let mut errors = 0;
    for p in &out.rows {
        if let Some(m) = &p.message {
            messages.push(format!("行{}: {}", p.line, m));
        }
        if !p.importable() {
            errors += 1;
            continue;
        }
        let cat_id = match categories::find_by_user_and_name(&mut *tx, uid, &p.category).await? {
            Some(c) => c.id,
            None => categories::insert_category(&mut *tx, uid, &p.category, p.kind, None, 0).await?.id,
        };
        let store_id = match p.store.as_deref() {
            None | Some("") => None,
            Some(s) => Some(match stores::find_by_user_and_name(&mut *tx, uid, s).await? {
                Some(st) => st.id,
                None => stores::insert_store(&mut *tx, uid, s, None).await?.id,
            }),
        };
        let now = crate::time::db_stamp();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO entry (user_id, category_id, store_id, fund_pool_id, type, amount, entry_date,
                exclude_from_simulation, memo, note, created_at, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$11) RETURNING id",
        )
        .bind(uid)
        .bind(cat_id)
        .bind(store_id)
        .bind(p.pool_id)
        .bind(p.kind)
        .bind(p.amount)
        .bind(p.date)
        .bind(p.exclude)
        .bind(&p.memo)
        .bind(&p.note)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        created.push(id);
    }
    tx.commit().await?;
    Ok(Json(ImportResultDto {
        total_rows: out.rows.len() as i32,
        success_count: created.len() as i32,
        error_count: errors,
        errors: messages,
        created_entry_ids: created,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_line_split() {
        assert_eq!(parse_csv_line(r#"a,"b,c","d""e",,"#), vec!["a", "b,c", "d\"e", "", ""]);
        assert!(is_truthy(" Yes "));
        assert_eq!(map_markdown_type("Food"), "食費");
        assert_eq!(map_markdown_type("外食"), "外食");
    }
}
