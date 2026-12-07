//! 統合テストの共通部品。
//!
//! テスト用 PostgreSQL（既定: postgres://postgres:password@localhost:55432/kakeibo）に対して
//! ルーターを直接呼ぶ。スキーマが無ければ Java 版の Flyway SQL（V1〜V8）を流す
//! （アプリ本体はスキーマを作らない。これはテスト専用）。
//! 各テストは新しいユーザーを登録して使うので、並行実行しても干渉しない。

#![allow(dead_code)]

pub mod fake_llm;

use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use kakeibo::config::Config;
use kakeibo::{build_router, AppState};
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tokio::sync::OnceCell;
use tower::ServiceExt;

static SCHEMA: OnceCell<()> = OnceCell::const_new();
static SEQ: AtomicU64 = AtomicU64::new(0);

pub fn database_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| "postgres://postgres:password@localhost:55432/kakeibo".into())
}

const MIGRATIONS: &[&str] = &[
    "V1__baseline_schema.sql",
    "V2__fixed_cost_auto_post.sql",
    "V3__fund_pool_kind_color.sql",
    "V4__card_settlement.sql",
    "V5__category_group.sql",
    "V6__user_memory.sql",
    "V7__llm_supports_tools.sql",
    "V8__card_settlement_offset.sql",
];

async fn ensure_schema(pool: &PgPool) {
    SCHEMA
        .get_or_init(|| async {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock(4242)").execute(&mut *tx).await.unwrap();
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM information_schema.tables WHERE table_name = 'fund_pool')",
            )
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            if !exists {
                let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../backend/src/main/resources/db/migration");
                for f in MIGRATIONS {
                    let sql = std::fs::read_to_string(dir.join(f)).unwrap();
                    sqlx::raw_sql(&sql).execute(&mut *tx).await.unwrap();
                }
            }
            tx.commit().await.unwrap();
        })
        .await;
}

pub struct TestApp {
    pub router: Router,
    pub db: PgPool,
    pub state: AppState,
}

pub fn test_config() -> Config {
    let mut cfg = Config::from_env();
    cfg.datasource_url = database_url();
    cfg.upload_dir = std::env::temp_dir().join("kakeibo-rs-test-uploads");
    cfg
}

pub async fn app() -> TestApp {
    app_with(test_config()).await
}

pub async fn app_with(cfg: Config) -> TestApp {
    let db = PgPoolOptions::new().max_connections(5).connect(&database_url()).await.expect("test db");
    ensure_schema(&db).await;
    let state = AppState::new(db.clone(), cfg).unwrap();
    TestApp { router: build_router(state.clone()), db, state }
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub text: String,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|e| panic!("not json ({e}): {}", self.text))
    }
}

impl TestApp {
    pub async fn send(&self, req: Request<Body>) -> Resp {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Resp { status, headers, text: String::from_utf8_lossy(&bytes).into_owned() }
    }

    pub async fn call(&self, method: &str, path: &str, uid: Option<i64>, body: Option<Value>) -> Resp {
        let mut b = Request::builder().method(method).uri(path);
        if let Some(u) = uid {
            b = b.header("X-User-Id", u.to_string());
        }
        let req = match body {
            Some(v) => b.header("Content-Type", "application/json").body(Body::from(v.to_string())).unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        self.send(req).await
    }

    pub async fn get(&self, path: &str, uid: i64) -> Resp {
        self.call("GET", path, Some(uid), None).await
    }

    /// ユーザーを新規登録して id を返す。
    pub async fn new_user(&self) -> i64 {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let email = format!("t{}-{}-{}@example.com", std::process::id(), n, uuid_like());
        let r = self
            .call(
                "POST",
                "/users/register",
                None,
                Some(serde_json::json!({"username": "テスト", "email": email, "password": "secret123"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.json()["id"].as_i64().unwrap()
    }
}

fn uuid_like() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}

/// エラー応答の共通形を確認する。
pub fn assert_error(r: &Resp, status: u16, error: &str, message: &str, path: &str) {
    assert_eq!(r.status.as_u16(), status, "{}", r.text);
    let v = r.json();
    assert_eq!(v["status"], status);
    assert_eq!(v["error"], error);
    assert_eq!(v["message"], message, "{}", r.text);
    assert_eq!(v["path"], path);
    assert!(v["timestamp"].as_str().unwrap().contains('T'));
}
