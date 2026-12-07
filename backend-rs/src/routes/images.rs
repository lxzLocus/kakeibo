//! `/images/**`（Java: config/WebConfig.java の静的リソース。`./chat-uploads/` を配信）

use axum::response::IntoResponse;
use axum::Router;
use tower_http::services::ServeDir;

use crate::app::AppState;
use crate::error::AppError;

pub fn router(upload_dir: &std::path::Path) -> Router<AppState> {
    let not_found = tower::service_fn(|_req| async { Ok::<_, std::convert::Infallible>(AppError::NotFound.into_response()) });
    let serve = ServeDir::new(upload_dir).append_index_html_on_directories(false).not_found_service(not_found);
    Router::new().nest_service("/images", serve)
}
