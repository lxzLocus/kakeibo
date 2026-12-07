//! 家計簿アプリ kakeibo のバックエンド（Java/Spring Boot 版の Rust 移植）。
//!
//! HTTP API・DB スキーマは Java 版と同一。挙動の根拠は各モジュールのコメントに Java 側の
//! ファイル名を書いてある。台帳は `MIGRATION.md`。

pub mod app;
pub mod config;
pub mod cors;
pub mod crypto;
pub mod error;
pub mod extract;
pub mod javafmt;
pub mod models;
pub mod routes;
pub mod services;
pub mod time;

pub use app::{build_router, AppState};
