//! kakeibo バックエンドのエントリポイント。

use std::net::SocketAddr;
use std::time::Duration;

use kakeibo::config::Config;
use kakeibo::{build_router, AppState};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_ansi(false)
        .init();

    // メモリを抑えるためワーカースレッドは少なめ（既定 2。TOKIO_WORKER_THREADS で上書き可）
    let workers = std::env::var("TOKIO_WORKER_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(8)
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = rt.block_on(run()) {
        tracing::error!("fatal: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let cfg = Config::from_env();
    let opts = cfg.pg_connect_options()?;
    let max_conn = std::env::var("KAKEIBO_DB_MAX_CONNECTIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
    // DB がまだ起動していなくても待ち続ける（supervisor の再起動に頼らない）
    let pool = loop {
        match PgPoolOptions::new()
            .max_connections(max_conn)
            .min_connections(0)
            .acquire_timeout(Duration::from_secs(30))
            .idle_timeout(Some(Duration::from_secs(300)))
            .connect_with(opts.clone())
            .await
        {
            Ok(p) => break p,
            Err(e) => {
                tracing::warn!("DB 接続待ち: {e}");
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    };
    // スキーマ検証（Hibernate の ddl-auto=validate 相当の最低限。V8 まで適用済みか）
    let v8: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM information_schema.columns WHERE table_name = 'fund_pool' AND column_name = 'settlement_offset_months'",
    )
    .fetch_optional(&pool)
    .await
    .map_err(|e| e.to_string())?;
    if v8.is_none() {
        return Err("DB スキーマが見つかりません（Flyway V1〜V8 を適用してください。Rust 版はスキーマを作りません）".into());
    }

    let port = cfg.port;
    let state = AppState::new(pool, cfg)?;
    kakeibo::services::evaluation::spawn_scheduler(state.clone());
    let app = build_router(state);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| e.to_string())?;
    tracing::info!("kakeibo backend (rust) listening on {addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| e.to_string())
}

/// Ctrl+C / SIGTERM（supervisor・docker stop）で終了する。
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}
