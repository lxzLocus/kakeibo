//! テーブル行（Java 版 `entity/*.java` に対応）。スキーマは Flyway V1〜V8 が正。
//!
//! 取得クエリは Hibernate が発行する SQL と同じく「単一テーブル・ORDER BY 無し」を基本にし、
//! 結合先（カテゴリ名など）は別クエリで引く。ORDER BY が無いときの行順（ヒープ順）を
//! Java 版と揃えるため。

use chrono::{NaiveDate, NaiveDateTime};
use rust_decimal::Decimal;
use sqlx::FromRow;

#[derive(Debug, Clone, FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub email: String,
    pub password: String,
    pub created_at: NaiveDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct Category {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    #[sqlx(rename = "type")]
    pub kind: String,
    pub sort_order: i32,
    pub group_name: Option<String>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Store {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    #[sqlx(rename = "type")]
    pub kind: Option<String>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Entry {
    pub id: i64,
    pub user_id: i64,
    pub category_id: i64,
    pub store_id: Option<i64>,
    pub fund_pool_id: Option<i64>,
    pub fixed_cost_id: Option<i64>,
    #[sqlx(rename = "type")]
    pub kind: String,
    pub amount: Decimal,
    pub entry_date: NaiveDate,
    pub exclude_from_simulation: bool,
    pub memo: Option<String>,
    pub note: Option<String>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

pub const ENTRY_COLS: &str = "id, user_id, category_id, store_id, fund_pool_id, fixed_cost_id, type, amount, entry_date, \
     exclude_from_simulation, memo, note, created_at, updated_at";

#[derive(Debug, Clone, FromRow)]
pub struct FixedCost {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub amount: Decimal,
    pub payment_day: Option<i32>,
    pub auto_post: bool,
    pub category_id: Option<i64>,
    pub payment_pool_id: Option<i64>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct FundPool {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub initial_balance: Decimal,
    pub is_primary: bool,
    pub sort_order: i32,
    pub kind: String,
    pub color: Option<String>,
    pub closing_day: Option<i32>,
    pub payment_day: Option<i32>,
    pub settlement_pool_id: Option<i64>,
    pub auto_settle: bool,
    pub settlement_offset_months: i32,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

pub const POOL_COLS: &str = "id, user_id, name, initial_balance, is_primary, sort_order, kind, color, closing_day, \
     payment_day, settlement_pool_id, auto_settle, settlement_offset_months, created_at, updated_at";

#[derive(Debug, Clone, FromRow)]
pub struct FundTransfer {
    pub id: i64,
    pub user_id: i64,
    pub from_pool_id: i64,
    pub to_pool_id: i64,
    pub amount: Decimal,
    pub transfer_date: NaiveDate,
    pub memo: Option<String>,
    pub auto_card_id: Option<i64>,
    pub created_at: NaiveDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct Goal {
    pub id: i64,
    pub user_id: i64,
    pub target_name: String,
    pub target_amount: Decimal,
    pub current_savings: Decimal,
    pub target_date: NaiveDate,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Inventory {
    pub id: i64,
    pub user_id: i64,
    pub item_name: String,
    pub quantity: Decimal,
    pub unit: Option<String>,
    pub purchase_price: Option<Decimal>,
    pub purchase_date: Option<NaiveDate>,
    pub expiry_date: Option<NaiveDate>,
    pub is_consumed: bool,
    pub storage: Option<String>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Meal {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub meal_type: String,
    pub meal_datetime: NaiveDateTime,
    pub servings: i32,
    pub note: Option<String>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MealItem {
    pub id: i64,
    pub meal_id: i64,
    pub inventory_id: i64,
    pub quantity_used: Decimal,
    pub estimated_cost: Option<Decimal>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ShoppingItem {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub quantity: Option<String>,
    pub estimated_price: Option<i32>,
    pub checked: bool,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ChatSession {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub summary: Option<String>,
    pub summarized_until_message_id: Option<i64>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ChatMessage {
    pub id: i64,
    pub session_id: i64,
    pub role: String,
    pub content: String,
    pub content_type: Option<String>,
    pub image_path: Option<String>,
    pub created_at: NaiveDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct UserEvaluation {
    pub id: i64,
    pub user_id: i64,
    pub frequency: String,
    pub last_run_at: Option<NaiveDateTime>,
    pub result_json: Option<String>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct UserLlmConfig {
    pub id: i64,
    pub user_id: i64,
    pub purpose: String,
    pub base_url: String,
    pub model: String,
    pub api_key_enc: String,
    pub supports_vision: bool,
    pub direct_ocr: bool,
    pub supports_tools: Option<bool>,
    pub created_at: NaiveDateTime,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct UserMemory {
    pub id: i64,
    pub user_id: i64,
    pub content: Option<String>,
    pub updated_at: Option<NaiveDateTime>,
}
