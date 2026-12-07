//! ルーターと共有状態。

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Request};
use axum::http::Method;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use sqlx::PgPool;
use tower_http::catch_panic::CatchPanicLayer;

use crate::config::Config;
use crate::cors::{cors_layer, CorsPolicy};
use crate::crypto::TextEncryptor;
use crate::error::{render_errors, AppError};
use crate::routes;
use crate::services::prompts::Prompts;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub cfg: Arc<Config>,
    pub enc: Arc<TextEncryptor>,
    pub http: reqwest::Client,
    pub prompts: Arc<Prompts>,
}

impl AppState {
    pub fn new(db: PgPool, cfg: Config) -> Result<Self, String> {
        let enc = TextEncryptor::delux(&cfg.encryption_password, &cfg.encryption_salt).map_err(|e| e.to_string())?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let prompts = Prompts::new(cfg.prompts_dir.clone());
        Ok(AppState { db, cfg: Arc::new(cfg), enc: Arc::new(enc), http, prompts: Arc::new(prompts) })
    }
}

async fn not_found() -> AppError {
    AppError::NotFound
}

async fn method_not_allowed(method: Method) -> AppError {
    AppError::MethodNotAllowed(method.to_string())
}

/// Java 版 LoggingAspect の Controller ログ相当（リクエスト・処理時間）。
async fn access_log(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let start = Instant::now();
    let res = next.run(req).await;
    tracing::info!("{} {} -> {} ({}ms)", method, path, res.status().as_u16(), start.elapsed().as_millis());
    res
}

pub fn build_router(state: AppState) -> Router {
    let cors = Arc::new(CorsPolicy::new(&state.cfg.cors_allowed_origin_patterns));
    Router::new()
        .merge(routes::users::router())
        .merge(routes::llm_config::router())
        .merge(routes::categories::router())
        .merge(routes::stores::router())
        .merge(routes::entries::router())
        .merge(routes::goals::router())
        .merge(routes::fixed_costs::router())
        .merge(routes::pools::router())
        .merge(routes::analytics::router())
        .merge(routes::simulation::router())
        .merge(routes::evaluation::router())
        .merge(routes::admin::router())
        .merge(routes::import::router())
        .merge(routes::inventory::router())
        .merge(routes::meals::router())
        .merge(routes::shopping::router())
        .merge(routes::receipts::router())
        .merge(routes::chats::router())
        .merge(routes::images::router(&state.cfg.upload_dir))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(CatchPanicLayer::custom(|_err: Box<dyn std::any::Any + Send>| {
            AppError::internal("handler panicked").into_response()
        }))
        .layer(middleware::from_fn(render_errors))
        .layer(middleware::from_fn_with_state(cors, cors_layer))
        .layer(middleware::from_fn(access_log))
        // spring.servlet.multipart.max-request-size=30MB
        .layer(DefaultBodyLimit::max(30 * 1024 * 1024))
        .with_state(state)
}
