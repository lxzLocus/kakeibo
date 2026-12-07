//! リクエストからの値の取り出し。Spring MVC の引数解決（`@RequestHeader` / `@RequestParam` /
//! `@PathVariable` / `@RequestBody` / `@Valid`）のエラー挙動に合わせる。

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::header;
use rust_decimal::Decimal;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::error::AppError;

// ---------------------------------------------------------------------------
// 数値変換（Spring の StringToNumberConverterFactory = NumberUtils.parseNumber）
// ---------------------------------------------------------------------------

/// 空白を全部除いてから 10 進/16 進（0x, #）で解釈する。空なら None（=未指定扱い）。
fn parse_java_long(raw: &str) -> Result<Option<i64>, ()> {
    let s: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if s.is_empty() {
        return Ok(None);
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(&s)),
    };
    let v = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")).or_else(|| body.strip_prefix('#')) {
        i64::from_str_radix(h, 16).map_err(|_| ())?
    } else {
        body.parse::<i64>().map_err(|_| ())?
    };
    Ok(Some(if neg { -v } else { v }))
}

fn parse_java_int(raw: &str) -> Result<Option<i32>, ()> {
    match parse_java_long(raw)? {
        None => Ok(None),
        Some(v) => i32::try_from(v).map(Some).map_err(|_| ()),
    }
}

pub fn parse_java_double(raw: &str) -> Result<Option<f64>, ()> {
    let s: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if s.is_empty() {
        return Ok(None);
    }
    match s.as_str() {
        "NaN" => return Ok(Some(f64::NAN)),
        "Infinity" | "+Infinity" => return Ok(Some(f64::INFINITY)),
        "-Infinity" => return Ok(Some(f64::NEG_INFINITY)),
        _ => {}
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("inf") || lower.contains("nan") {
        return Err(());
    }
    s.trim_end_matches(['d', 'D', 'f', 'F']).parse::<f64>().map(Some).map_err(|_| ())
}

// ---------------------------------------------------------------------------
// X-User-Id
// ---------------------------------------------------------------------------

pub const USER_HEADER: &str = "X-User-Id";

/// `@RequestHeader("X-User-Id") Long userId`
#[derive(Debug, Clone, Copy)]
pub struct UserId(pub i64);

impl<S: Send + Sync> FromRequestParts<S> for UserId {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        // 複数指定されたら Spring はカンマで連結した文字列を変換しようとする（→ 型エラー）
        let values: Vec<&str> = parts
            .headers
            .get_all(USER_HEADER)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        if values.is_empty() {
            return Err(AppError::MissingHeader(USER_HEADER.into()));
        }
        let joined = values.join(",");
        match parse_java_long(&joined) {
            Ok(Some(v)) => Ok(UserId(v)),
            Ok(None) => Err(AppError::MissingHeader(USER_HEADER.into())),
            Err(()) => Err(AppError::TypeMismatch(USER_HEADER.into())),
        }
    }
}

// ---------------------------------------------------------------------------
// @PathVariable
// ---------------------------------------------------------------------------

pub fn path_id(name: &str, raw: &str) -> Result<i64, AppError> {
    match parse_java_long(raw) {
        Ok(Some(v)) => Ok(v),
        // 空のパス変数はルーティング上起こらないが、念のため型エラー扱い
        _ => Err(AppError::TypeMismatch(name.into())),
    }
}

// ---------------------------------------------------------------------------
// @RequestParam
// ---------------------------------------------------------------------------

/// クエリ文字列。同名パラメータが複数あれば Spring と同じくカンマで連結する。
#[derive(Debug, Default, Clone)]
pub struct QueryParams {
    pairs: Vec<(String, String)>,
}

impl<S: Send + Sync> FromRequestParts<S> for QueryParams {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let q = parts.uri.query().unwrap_or("");
        Ok(QueryParams::parse(q))
    }
}

impl QueryParams {
    pub fn parse(q: &str) -> Self {
        QueryParams {
            pairs: form_urlencoded::parse(q.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
        }
    }

    pub fn raw(&self, name: &str) -> Option<String> {
        let vals: Vec<&str> = self.pairs.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect();
        if vals.is_empty() {
            None
        } else {
            Some(vals.join(","))
        }
    }

    /// `@RequestParam(required = false) String`
    pub fn opt_str(&self, name: &str) -> Option<String> {
        self.raw(name)
    }

    /// `@RequestParam String`（必須。空文字は Spring では「値あり」）
    pub fn req_str(&self, name: &str) -> Result<String, AppError> {
        self.raw(name).ok_or_else(|| AppError::MissingParam(name.into()))
    }

    /// `@RequestParam int`
    pub fn req_i32(&self, name: &str) -> Result<i32, AppError> {
        match self.raw(name) {
            None => Err(AppError::MissingParam(name.into())),
            Some(r) => match parse_java_int(&r) {
                Ok(Some(v)) => Ok(v),
                Ok(None) => Err(AppError::MissingParam(name.into())),
                Err(()) => Err(AppError::TypeMismatch(name.into())),
            },
        }
    }

    /// `@RequestParam(defaultValue = "..") int`
    pub fn i32_or(&self, name: &str, default: i32) -> Result<i32, AppError> {
        match self.raw(name) {
            None => Ok(default),
            Some(r) => match parse_java_int(&r) {
                Ok(Some(v)) => Ok(v),
                Ok(None) => Ok(default),
                Err(()) => Err(AppError::TypeMismatch(name.into())),
            },
        }
    }

    /// `@RequestParam(required = false) Integer`
    pub fn opt_i32(&self, name: &str) -> Result<Option<i32>, AppError> {
        match self.raw(name) {
            None => Ok(None),
            Some(r) => parse_java_int(&r).map_err(|_| AppError::TypeMismatch(name.into())),
        }
    }

    /// `@RequestParam(required = false) Long`
    pub fn opt_i64(&self, name: &str) -> Result<Option<i64>, AppError> {
        match self.raw(name) {
            None => Ok(None),
            Some(r) => parse_java_long(&r).map_err(|_| AppError::TypeMismatch(name.into())),
        }
    }

    /// `@RequestParam(required = false) Double`
    pub fn opt_f64(&self, name: &str) -> Result<Option<f64>, AppError> {
        match self.raw(name) {
            None => Ok(None),
            Some(r) => parse_java_double(&r).map_err(|_| AppError::TypeMismatch(name.into())),
        }
    }
}

// ---------------------------------------------------------------------------
// @RequestBody
// ---------------------------------------------------------------------------

/// `@RequestBody T`。Content-Type が JSON でない・本文が空・JSON 不正は、Java 版では
/// HttpMediaTypeNotSupported / HttpMessageNotReadable が汎用ハンドラに落ちて 500 になる。
pub struct JsonBody<T>(pub T);

/// `@RequestBody(required = false) T`。本文が空なら None。
pub struct OptJsonBody<T>(pub Option<T>);

fn is_json_content_type(req: &Request) -> bool {
    req.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| {
            let ct = ct.to_ascii_lowercase();
            let mime = ct.split(';').next().unwrap_or("").trim().to_string();
            mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"))
        })
        .unwrap_or(false)
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for JsonBody<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        if !is_json_content_type(&req) {
            return Err(AppError::internal("Content-Type is not application/json"));
        }
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| AppError::internal(format!("failed to read body: {e}")))?;
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Err(AppError::internal("Required request body is missing"));
        }
        serde_json::from_slice(&bytes)
            .map(JsonBody)
            .map_err(|e| AppError::internal(format!("JSON parse error: {e}")))
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for OptJsonBody<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let has_ct = req.headers().get(header::CONTENT_TYPE).is_some();
        let json_ct = is_json_content_type(&req);
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| AppError::internal(format!("failed to read body: {e}")))?;
        if bytes.is_empty() {
            return Ok(OptJsonBody(None));
        }
        if has_ct && !json_ct {
            return Err(AppError::internal("Content-Type is not application/json"));
        }
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(OptJsonBody(None));
        }
        serde_json::from_slice(&bytes)
            .map(|v| OptJsonBody(Some(v)))
            .map_err(|e| AppError::internal(format!("JSON parse error: {e}")))
    }
}

// ---------------------------------------------------------------------------
// Jackson 互換のゆるい JSON 変換（数値⇔文字列の相互変換を受け入れる）
// ---------------------------------------------------------------------------

fn de_err<E: serde::de::Error>(what: &str, v: &Value) -> E {
    E::custom(format!("cannot deserialize {what} from {v}"))
}

/// Long / Integer: 数値（小数は切り捨て）・数値文字列・null。空文字は null。
pub fn de_opt_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = Value::deserialize(d)?;
    value_to_i64(&v).map_err(|_| de_err("long", &v))
}

pub fn value_to_i64(v: &Value) -> Result<Option<i64>, ()> {
    match v {
        Value::Null => Ok(None),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Some(i))
            } else if let Ok(d) = n.to_string().parse::<Decimal>().or_else(|_| Decimal::from_scientific(&n.to_string())) {
                use rust_decimal::prelude::ToPrimitive;
                d.trunc().to_i64().map(Some).ok_or(())
            } else {
                Err(())
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                t.parse::<i64>().map(Some).map_err(|_| ())
            }
        }
        _ => Err(()),
    }
}

pub fn de_opt_i32<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
    let v = Value::deserialize(d)?;
    match value_to_i64(&v) {
        Ok(None) => Ok(None),
        Ok(Some(i)) => i32::try_from(i).map(Some).map_err(|_| de_err("int", &v)),
        Err(()) => Err(de_err("int", &v)),
    }
}

/// BigDecimal: 数値（表記そのままの精度）・数値文字列・null。
pub fn de_opt_decimal<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Decimal>, D::Error> {
    let v = Value::deserialize(d)?;
    match &v {
        Value::Null => Ok(None),
        Value::Number(n) => parse_big_decimal(&n.to_string()).map(Some).ok_or_else(|| de_err("BigDecimal", &v)),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                parse_big_decimal(t).map(Some).ok_or_else(|| de_err("BigDecimal", &v))
            }
        }
        _ => Err(de_err("BigDecimal", &v)),
    }
}

/// `new BigDecimal(String)` 相当（指数表記も可）。
pub fn parse_big_decimal(s: &str) -> Option<Decimal> {
    let body = s.strip_prefix('+').unwrap_or(s);
    if body.is_empty() {
        return None;
    }
    let valid = {
        let b = body.strip_prefix('-').unwrap_or(body);
        let (mant, exp) = match b.find(['e', 'E']) {
            Some(i) => (&b[..i], Some(&b[i + 1..])),
            None => (b, None),
        };
        let mant_ok = !mant.is_empty()
            && mant.chars().filter(|c| *c == '.').count() <= 1
            && mant.chars().all(|c| c.is_ascii_digit() || c == '.')
            && mant.chars().any(|c| c.is_ascii_digit());
        let exp_ok = exp.map_or(true, |e| {
            let e = e.strip_prefix(['+', '-']).unwrap_or(e);
            !e.is_empty() && e.chars().all(|c| c.is_ascii_digit())
        });
        mant_ok && exp_ok
    };
    if !valid {
        return None;
    }
    if body.contains(['e', 'E']) {
        Decimal::from_scientific(body).ok()
    } else {
        let normalized = if body.starts_with('.') {
            format!("0{body}")
        } else if body.starts_with("-.") {
            format!("-0{}", &body[1..])
        } else if body.ends_with('.') {
            body.trim_end_matches('.').to_string()
        } else {
            body.to_string()
        };
        normalized.parse::<Decimal>().ok()
    }
}

/// boolean / Boolean: true/false・"true"/"false"・数値(0/1)・null。
pub fn de_opt_bool<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    let v = Value::deserialize(d)?;
    match &v {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(*b)),
        Value::Number(n) => Ok(Some(n.as_f64().map(|f| f != 0.0).unwrap_or(false))),
        Value::String(s) => match s.trim() {
            "true" | "True" | "TRUE" => Ok(Some(true)),
            "false" | "False" | "FALSE" => Ok(Some(false)),
            "" => Ok(None),
            _ => Err(de_err("boolean", &v)),
        },
        _ => Err(de_err("boolean", &v)),
    }
}

/// 文字列フィールド: 文字列・数値/真偽値（文字列化）・null。
pub fn de_opt_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let v = Value::deserialize(d)?;
    match &v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        Value::Number(n) => Ok(Some(n.to_string())),
        Value::Bool(b) => Ok(Some(b.to_string())),
        _ => Err(de_err("String", &v)),
    }
}

/// LocalDate: `yyyy-MM-dd` 文字列・null（不正は 500 = HttpMessageNotReadable）。
pub fn de_opt_date<'de, D: Deserializer<'de>>(d: D) -> Result<Option<chrono::NaiveDate>, D::Error> {
    let v = Value::deserialize(d)?;
    match &v {
        Value::Null => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s) => crate::javafmt::parse_local_date(s).map(Some).ok_or_else(|| de_err("LocalDate", &v)),
        _ => Err(de_err("LocalDate", &v)),
    }
}

/// 列挙型（大文字小文字区別あり。空文字は null）。
pub fn parse_enum<'a>(v: &Option<String>, allowed: &[&'a str]) -> Result<Option<&'a str>, AppError> {
    match v.as_deref() {
        None | Some("") => Ok(None),
        Some(s) => allowed
            .iter()
            .find(|a| **a == s)
            .map(|a| Some(*a))
            .ok_or_else(|| AppError::internal(format!("JSON parse error: unknown enum value {s}"))),
    }
}

// ---------------------------------------------------------------------------
// Bean Validation
// ---------------------------------------------------------------------------

/// 違反を集める（同じフィールドに複数あれば後勝ち = Java の HashMap.put）。
#[derive(Default)]
pub struct Violations(BTreeMap<String, String>);

impl Violations {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn add(&mut self, field: impl Into<String>, msg: impl Into<String>) {
        self.0.insert(field.into(), msg.into());
    }
    pub fn not_blank(&mut self, field: &str, v: &Option<String>, msg: &str) {
        if crate::javafmt::opt_is_blank(v) {
            self.add(field, msg);
        }
    }
    pub fn not_null<T>(&mut self, field: &str, v: &Option<T>, msg: &str) {
        if v.is_none() {
            self.add(field, msg);
        }
    }
    pub fn finish(self) -> Result<(), AppError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(AppError::Validation(self.0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_long_parsing() {
        assert_eq!(parse_java_long(" 12 "), Ok(Some(12)));
        assert_eq!(parse_java_long("0x10"), Ok(Some(16)));
        assert_eq!(parse_java_long(""), Ok(None));
        assert_eq!(parse_java_long("abc"), Err(()));
        assert_eq!(parse_java_long("1.5"), Err(()));
    }

    #[test]
    fn big_decimal_parsing() {
        assert_eq!(parse_big_decimal("1500").unwrap().to_string(), "1500");
        assert_eq!(parse_big_decimal("1500.50").unwrap().to_string(), "1500.50");
        assert_eq!(parse_big_decimal("-3").unwrap().to_string(), "-3");
        assert_eq!(parse_big_decimal(".5").unwrap().to_string(), "0.5");
        assert!(parse_big_decimal("1e3").is_some());
        assert!(parse_big_decimal("abc").is_none());
        assert!(parse_big_decimal("1,000").is_none());
        assert!(parse_big_decimal("").is_none());
    }

    #[test]
    fn query_join_and_errors() {
        let q = QueryParams::parse("year=2026&month=&a=1&a=2");
        assert_eq!(q.req_i32("year").unwrap(), 2026);
        assert!(matches!(q.req_i32("month"), Err(AppError::MissingParam(_))));
        assert!(matches!(q.req_i32("a"), Err(AppError::TypeMismatch(_))));
        assert!(matches!(q.req_i32("x"), Err(AppError::MissingParam(_))));
        assert_eq!(q.i32_or("days", 3).unwrap(), 3);
    }
}
