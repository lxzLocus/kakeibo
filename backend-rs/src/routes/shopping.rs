//! `/shopping`（Java: controller/ShoppingController.java, service/ShoppingService.java）

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{de_opt_bool, de_opt_i32, de_opt_string, path_id, JsonBody, UserId, Violations};
use crate::javafmt::{is_blank, trim};
use crate::models::ShoppingItem;
use crate::services::llm::{self, message};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/shopping", get(list).post(add))
        .route("/shopping/estimate-pending", post(estimate_pending))
        .route("/shopping/{id}", patch(update).delete(remove))
        .route("/shopping/{id}/reestimate", post(reestimate))
}

const COLS: &str = "id, user_id, name, quantity, estimated_price, checked, created_at, updated_at";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ShoppingItemResponseDto {
    id: i64,
    name: String,
    quantity: Option<String>,
    estimated_price: Option<i32>,
    checked: bool,
}

fn to_dto(i: ShoppingItem) -> ShoppingItemResponseDto {
    ShoppingItemResponseDto { id: i.id, name: i.name, quantity: i.quantity, estimated_price: i.estimated_price, checked: i.checked }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AddRequest {
    #[serde(deserialize_with = "de_opt_string")]
    name: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct UpdateRequest {
    #[serde(deserialize_with = "de_opt_string")]
    name: Option<String>,
    #[serde(deserialize_with = "de_opt_string")]
    quantity: Option<String>,
    #[serde(deserialize_with = "de_opt_i32")]
    estimated_price: Option<i32>,
    #[serde(deserialize_with = "de_opt_bool")]
    checked: Option<bool>,
}

async fn all_items(db: &PgPool, uid: i64) -> AppResult<Vec<ShoppingItem>> {
    Ok(sqlx::query_as::<_, ShoppingItem>(&format!(
        "SELECT {COLS} FROM shopping_item WHERE user_id = $1 ORDER BY created_at ASC, id ASC"
    ))
    .bind(uid)
    .fetch_all(db)
    .await?)
}

async fn owned(db: &PgPool, uid: i64, id: i64) -> AppResult<ShoppingItem> {
    sqlx::query_as::<_, ShoppingItem>(&format!("SELECT {COLS} FROM shopping_item WHERE id = $1 AND user_id = $2"))
        .bind(id)
        .bind(uid)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::bad(format!("アイテムが見つかりません: {id}")))
}

async fn save(db: &PgPool, i: &ShoppingItem) -> AppResult<()> {
    sqlx::query("UPDATE shopping_item SET name=$1, quantity=$2, estimated_price=$3, checked=$4, updated_at=$5 WHERE id=$6")
        .bind(&i.name)
        .bind(&i.quantity)
        .bind(i.estimated_price)
        .bind(i.checked)
        .bind(crate::time::db_stamp())
        .bind(i.id)
        .execute(db)
        .await?;
    Ok(())
}

/// `{quantity, price}` を反映する。
fn apply_node(item: &mut ShoppingItem, node: &Value) -> Result<(), ()> {
    let Value::Object(o) = node else { return Ok(()) };
    if let Some(q) = o.get("quantity").filter(|v| !v.is_null()) {
        let s = node_text(q);
        if !is_blank(&s) {
            item.quantity = Some(trim(&s).to_string());
        }
    }
    if let Some(p) = o.get("price").filter(|v| !v.is_null()) {
        let digits: String = node_text(p).chars().filter(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            // Integer.parseInt のオーバーフローは NumberFormatException（以降の反映を打ち切る）
            item.estimated_price = Some(digits.parse::<i32>().map_err(|_| ())?);
        }
    }
    Ok(())
}

fn node_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn apply_estimate(item: &mut ShoppingItem, raw: &str) {
    let (Some(start), Some(end)) = (raw.find('{'), raw.rfind('}')) else { return };
    if end <= start {
        return;
    }
    if let Ok(v) = serde_json::from_str::<Value>(&raw[start..=end]) {
        let _ = apply_node(item, &v);
    }
}

fn apply_batch_estimate(items: &mut [ShoppingItem], raw: &str) {
    let (Some(start), Some(end)) = (raw.find('['), raw.rfind(']')) else { return };
    if end <= start {
        return;
    }
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw[start..=end]) else { return };
    for (item, node) in items.iter_mut().zip(arr.iter()) {
        if apply_node(item, node).is_err() {
            return;
        }
    }
}

/// Java 版では LLM 設定の取得失敗（未登録・復号失敗）が @Transactional の境界を越えるため、
/// 外側のトランザクションが rollback-only になり、コミット時に UnexpectedRollbackException（500）になる。
/// その挙動を再現する（MIGRATION.md 要確認）。LLM 呼び出し自体の失敗は握りつぶして推定なしのまま返す。
async fn chat_config(st: &AppState, uid: i64) -> AppResult<llm::LlmConfig> {
    llm::decrypted_config(&st.db, &st.enc, uid, "CHAT").await.map_err(|e| {
        AppError::internal(format!(
            "UnexpectedRollbackException: Transaction silently rolled back because it has been marked as rollback-only ({})",
            e.message()
        ))
    })
}

async fn list(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<ShoppingItemResponseDto>>> {
    Ok(Json(all_items(&st.db, uid).await?.into_iter().map(to_dto).collect()))
}

async fn add(
    State(st): State<AppState>,
    UserId(uid): UserId,
    JsonBody(req): JsonBody<AddRequest>,
) -> AppResult<(StatusCode, Json<ShoppingItemResponseDto>)> {
    let mut v = Violations::new();
    v.not_blank("name", &req.name, "品名を入力してください。");
    v.finish()?;
    let name = trim(req.name.as_deref().unwrap()).to_string();
    let now = crate::time::db_stamp();
    let item = sqlx::query_as::<_, ShoppingItem>(&format!(
        "INSERT INTO shopping_item (user_id, name, quantity, estimated_price, checked, created_at, updated_at)
         VALUES ($1,$2,NULL,NULL,false,$3,$3) RETURNING {COLS}"
    ))
    .bind(uid)
    .bind(&name)
    .bind(now)
    .fetch_one(&st.db)
    .await?;
    Ok((StatusCode::CREATED, Json(to_dto(item))))
}

async fn estimate_pending(State(st): State<AppState>, UserId(uid): UserId) -> AppResult<Json<Vec<ShoppingItemResponseDto>>> {
    let all = all_items(&st.db, uid).await?;
    let mut pending: Vec<ShoppingItem> = all.iter().filter(|i| i.estimated_price.is_none()).cloned().collect();
    if pending.is_empty() {
        return Ok(Json(all.into_iter().map(to_dto).collect()));
    }
    let cfg = chat_config(&st, uid).await?;
    let mut list_str = String::new();
    for (i, p) in pending.iter().enumerate() {
        list_str.push_str(&format!("{}. {}\n", i + 1, p.name));
    }
    let prompt = format!(
        "あなたは日本の買い物価格の目安を答えるアシスタントです。\n\
         次の各商品について、日本のスーパー/ドラッグストア/コンビニで一般的に1つ購入する際の\
         「数量・容量の目安(quantity)」と「税込のおおよその価格（円・整数, price）」を推定してください。\n\
         不明でも一般的な相場で推定します。\n\
         出力は商品と同じ順序・同じ件数のJSON配列のみ（前後に説明文を付けない）。\n\
         商品:\n{list_str}\
         例: [{{\"quantity\":\"12ロール\",\"price\":600}},{{\"quantity\":\"1L\",\"price\":220}}]"
    );
    let max = 48 + pending.len() as i32 * 40;
    if let Ok(raw) = llm::chat(&st.http, &cfg, vec![message("user", prompt)], Some(max)).await {
        apply_batch_estimate(&mut pending, &raw);
        let mut tx = st.db.begin().await?;
        for p in &pending {
            sqlx::query("UPDATE shopping_item SET quantity=$1, estimated_price=$2, updated_at=$3 WHERE id=$4")
                .bind(&p.quantity)
                .bind(p.estimated_price)
                .bind(crate::time::db_stamp())
                .bind(p.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }
    Ok(Json(all_items(&st.db, uid).await?.into_iter().map(to_dto).collect()))
}

async fn update(
    State(st): State<AppState>,
    UserId(uid): UserId,
    Path(id): Path<String>,
    JsonBody(req): JsonBody<UpdateRequest>,
) -> AppResult<Json<ShoppingItemResponseDto>> {
    let id = path_id("id", &id)?;
    let mut item = owned(&st.db, uid, id).await?;
    if let Some(n) = req.name.as_deref().filter(|n| !is_blank(n)) {
        item.name = trim(n).to_string();
    }
    if let Some(q) = &req.quantity {
        item.quantity = if is_blank(q) { None } else { Some(trim(q).to_string()) };
    }
    if let Some(p) = req.estimated_price {
        item.estimated_price = if p < 0 { None } else { Some(p) };
    }
    if let Some(c) = req.checked {
        item.checked = c;
    }
    save(&st.db, &item).await?;
    Ok(Json(to_dto(item)))
}

async fn reestimate(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<Json<ShoppingItemResponseDto>> {
    let id = path_id("id", &id)?;
    let mut item = owned(&st.db, uid, id).await?;
    let cfg = chat_config(&st, uid).await?;
    let prompt = format!(
        "あなたは日本の買い物価格の目安を答えるアシスタントです。\n\
         商品名『{}』について、日本のスーパー/ドラッグストア/コンビニで\
         一般的に1つ購入する際の「数量・容量の目安」と「税込のおおよその価格（円・整数）」を推定してください。\n\
         不明な場合でも一般的な相場で推定します。\n\
         出力はJSONオブジェクトのみ（前後に説明文を付けない）。\n\
         例: {{\"quantity\":\"12ロール\",\"price\":600}}",
        item.name
    );
    if let Ok(raw) = llm::chat(&st.http, &cfg, vec![message("user", prompt)], Some(128)).await {
        apply_estimate(&mut item, &raw);
    }
    save(&st.db, &item).await?;
    Ok(Json(to_dto(item)))
}

async fn remove(State(st): State<AppState>, UserId(uid): UserId, Path(id): Path<String>) -> AppResult<StatusCode> {
    let id = path_id("id", &id)?;
    owned(&st.db, uid, id).await?;
    sqlx::query("DELETE FROM shopping_item WHERE id = $1").bind(id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}
