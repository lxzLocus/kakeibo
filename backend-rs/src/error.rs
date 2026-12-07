//! エラー応答。Java 版 `exception/GlobalExceptionHandler.java` と `ErrorResponseDto` を再現する。
//!
//! ハンドラは `AppError` を返すだけで、`path`（リクエスト URI）と `timestamp` は
//! `render_errors` middleware が後から埋める。

use std::collections::BTreeMap;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::javafmt;

#[derive(Debug, Clone)]
pub enum AppError {
    /// IllegalArgumentException → 400 Bad Request（メッセージはそのまま）
    BadRequest(String),
    /// MethodArgumentNotValidException → 400 Validation Error
    Validation(BTreeMap<String, String>),
    /// MissingRequestHeaderException
    MissingHeader(String),
    /// MethodArgumentTypeMismatchException
    TypeMismatch(String),
    /// DateTimeParseException（サービス内の LocalDate.parse 失敗）
    DateParse,
    /// MissingServletRequestParameterException
    MissingParam(String),
    /// NoResourceFoundException
    NotFound,
    /// HttpRequestMethodNotSupportedException
    MethodNotAllowed(String),
    /// LlmException → 502
    Llm(String),
    /// それ以外のすべての例外 → 500（内容はログにだけ出す）
    Internal(String),
}

pub type AppResult<T> = Result<T, AppError>;

impl AppError {
    pub fn bad(msg: impl Into<String>) -> Self {
        AppError::BadRequest(msg.into())
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        AppError::Internal(msg.into())
    }

    fn parts(&self) -> (StatusCode, &'static str, String, Option<BTreeMap<String, String>>) {
        match self {
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, "Bad Request", m.clone(), None),
            AppError::Validation(errs) => (
                StatusCode::BAD_REQUEST,
                "Validation Error",
                "入力値に誤りがあります".into(),
                Some(errs.clone()),
            ),
            AppError::MissingHeader(h) => {
                (StatusCode::BAD_REQUEST, "Bad Request", format!("必須ヘッダーが不足しています: {h}"), None)
            }
            AppError::TypeMismatch(n) => {
                (StatusCode::BAD_REQUEST, "Bad Request", format!("パラメータの型が正しくありません: {n}"), None)
            }
            AppError::DateParse => (
                StatusCode::BAD_REQUEST,
                "Bad Request",
                "日付の形式が正しくありません。yyyy-MM-dd 形式で指定してください".into(),
                None,
            ),
            AppError::MissingParam(n) => {
                (StatusCode::BAD_REQUEST, "Bad Request", format!("必須パラメーターが不足しています: {n}"), None)
            }
            AppError::NotFound => {
                (StatusCode::NOT_FOUND, "Not Found", "リクエストされたリソースが見つかりません".into(), None)
            }
            AppError::MethodNotAllowed(m) => (
                StatusCode::METHOD_NOT_ALLOWED,
                "Method Not Allowed",
                format!("許可されていないHTTPメソッドです: {m}"),
                None,
            ),
            AppError::Llm(m) => (StatusCode::BAD_GATEWAY, "LLM Error", m.clone(), None),
            AppError::Internal(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "予期しないエラーが発生しました".into(),
                None,
            ),
        }
    }

    /// ユーザー向けの例外メッセージ（Java の `ex.getMessage()` 相当。SSE の error イベントで使う）。
    pub fn message(&self) -> String {
        match self {
            AppError::Internal(m) => m.clone(),
            other => other.parts().2,
        }
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        AppError::Internal(format!("database error: {e}"))
    }
}

/// レスポンスに付けて middleware へ渡す未完成のエラー情報。
#[derive(Clone)]
struct PendingError(AppError);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, ..) = self.parts();
        let mut res = Response::new(Body::empty());
        *res.status_mut() = status;
        res.extensions_mut().insert(PendingError(self));
        res
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorResponseDto {
    status: u16,
    error: &'static str,
    message: String,
    path: String,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    validation_errors: Option<BTreeMap<String, String>>,
}

/// エラー本文を組み立てる（`path` はリクエストのパス。クエリは含めない＝getRequestURI）。
pub fn error_body(err: &AppError, path: &str) -> (StatusCode, String) {
    let (status, error, message, validation_errors) = err.parts();
    let dto = ErrorResponseDto {
        status: status.as_u16(),
        error,
        message,
        path: path.to_string(),
        timestamp: javafmt::format_ldt(&crate::time::now()),
        validation_errors,
    };
    (status, serde_json::to_string(&dto).unwrap_or_else(|_| "{}".into()))
}

pub async fn render_errors(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let mut res = next.run(req).await;
    if let Some(PendingError(err)) = res.extensions_mut().remove::<PendingError>() {
        match &err {
            AppError::Internal(detail) => {
                tracing::error!(%method, %path, "Unexpected error occurred: {detail}")
            }
            AppError::Llm(m) => tracing::warn!(%method, %path, "LLM error: {m}"),
            other => tracing::warn!(%method, %path, "{}", other.message()),
        }
        let (status, body) = error_body(&err, &path);
        let mut new_res = Response::new(Body::from(body));
        *new_res.status_mut() = status;
        // 405 は Allow ヘッダなど元のヘッダを残す
        for (k, v) in res.headers() {
            if k != header::CONTENT_TYPE && k != header::CONTENT_LENGTH {
                new_res.headers_mut().insert(k.clone(), v.clone());
            }
        }
        new_res
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        return new_res;
    }
    res
}
