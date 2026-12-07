//! 共通挙動（エラー・CORS）と User / Category / Store / Entry / Goal / FixedCost / Pool の API テスト。

mod common;

use axum::body::Body;
use axum::http::Request;
use common::{app, assert_error};
use serde_json::json;

// ---------------------------------------------------------------------------
// 共通: エラー応答
// ---------------------------------------------------------------------------

#[tokio::test]
async fn missing_and_invalid_user_header() {
    let t = app().await;
    let r = t.call("GET", "/categories", None, None).await;
    assert_error(&r, 400, "Bad Request", "必須ヘッダーが不足しています: X-User-Id", "/categories");
    assert!(r.json().get("validationErrors").is_none(), "null は出さない");

    let req = Request::builder().uri("/categories").header("X-User-Id", "abc").body(Body::empty()).unwrap();
    let r = t.send(req).await;
    assert_error(&r, 400, "Bad Request", "パラメータの型が正しくありません: X-User-Id", "/categories");
}

#[tokio::test]
async fn not_found_and_method_not_allowed() {
    let t = app().await;
    let r = t.call("GET", "/nope?x=1", Some(1), None).await;
    assert_error(&r, 404, "Not Found", "リクエストされたリソースが見つかりません", "/nope");
    let r = t.call("PATCH", "/categories", Some(1), None).await;
    assert_error(&r, 405, "Method Not Allowed", "許可されていないHTTPメソッドです: PATCH", "/categories");
}

#[tokio::test]
async fn bad_json_is_500_and_validation_is_400() {
    let t = app().await;
    let uid = t.new_user().await;
    let req = Request::builder()
        .method("POST")
        .uri("/categories")
        .header("X-User-Id", uid.to_string())
        .header("Content-Type", "application/json")
        .body(Body::from("{broken"))
        .unwrap();
    let r = t.send(req).await;
    assert_error(&r, 500, "Internal Server Error", "予期しないエラーが発生しました", "/categories");

    let r = t.call("POST", "/categories", Some(uid), Some(json!({"name": "  "}))).await;
    assert_error(&r, 400, "Validation Error", "入力値に誤りがあります", "/categories");
    assert_eq!(r.json()["validationErrors"]["name"], "Name must not be blank");

    let r = t.call("POST", "/entries", Some(uid), Some(json!({"memo": "x"}))).await;
    let v = r.json();
    assert_eq!(v["validationErrors"]["entryDate"], "Entry date must not be null");
    assert_eq!(v["validationErrors"]["amount"], "Amount must not be null");
    assert_eq!(v["validationErrors"]["categoryId"], "Category ID must not be null");
    assert_eq!(v["validationErrors"]["type"], "Entry type must not be null");
}

// ---------------------------------------------------------------------------
// CORS / セキュリティヘッダ
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cors_allowed_rejected_and_preflight() {
    let t = app().await;
    let uid = t.new_user().await;
    let req = Request::builder()
        .uri("/categories")
        .header("X-User-Id", uid.to_string())
        .header("Origin", "http://192.168.1.50:3000")
        .header("Host", "127.0.0.1:8080")
        .body(Body::empty())
        .unwrap();
    let r = t.send(req).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.headers["access-control-allow-origin"], "http://192.168.1.50:3000");
    assert_eq!(r.headers["access-control-allow-credentials"], "true");
    assert_eq!(r.headers["x-content-type-options"], "nosniff");
    assert_eq!(r.headers["x-frame-options"], "DENY");

    let req = Request::builder()
        .uri("/categories")
        .header("X-User-Id", uid.to_string())
        .header("Origin", "http://kakeibo.home")
        .header("Host", "127.0.0.1:8080")
        .body(Body::empty())
        .unwrap();
    let r = t.send(req).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.text, "Invalid CORS request");

    let req = Request::builder()
        .method("OPTIONS")
        .uri("/entries")
        .header("Origin", "http://localhost:3000")
        .header("Access-Control-Request-Method", "PUT")
        .header("Access-Control-Request-Headers", "content-type,x-user-id")
        .body(Body::empty())
        .unwrap();
    let r = t.send(req).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.headers["access-control-allow-origin"], "http://localhost:3000");
    assert_eq!(r.headers["access-control-allow-methods"], "GET,POST,PUT,DELETE,PATCH,OPTIONS");
    assert_eq!(r.headers["access-control-allow-headers"], "content-type, x-user-id");
    assert_eq!(r.headers["access-control-max-age"], "1800");

    // 同一オリジン（Origin = Host）は CORS 扱いしない
    let req = Request::builder()
        .uri("/categories")
        .header("X-User-Id", uid.to_string())
        .header("Origin", "http://kakeibo.home")
        .header("Host", "kakeibo.home")
        .body(Body::empty())
        .unwrap();
    assert_eq!(t.send(req).await.status, 200);
}

// ---------------------------------------------------------------------------
// User
// ---------------------------------------------------------------------------

#[tokio::test]
async fn user_register_login_profile_password() {
    let t = app().await;
    let email = format!("u{}@example.com", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    let r = t
        .call("POST", "/users/register", None, Some(json!({"username": "太郎", "email": email, "password": "pw123456"})))
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    let v = r.json();
    let uid = v["id"].as_i64().unwrap();
    assert_eq!(v["username"], "太郎");
    assert_eq!(v["email"], email.as_str());
    assert_eq!(v.as_object().unwrap().len(), 3);

    let hash: String = sqlx::query_scalar(r#"SELECT password FROM "user" WHERE id = $1"#).bind(uid).fetch_one(&t.db).await.unwrap();
    assert!(hash.starts_with("$2a$10$"), "Spring の BCrypt と同じ形式: {hash}");

    let r = t.call("POST", "/users/register", None, Some(json!({"username": "x", "email": email, "password": "p"}))).await;
    assert_error(&r, 400, "Bad Request", "Email is already in use.", "/users/register");

    let r = t.call("POST", "/users/login", None, Some(json!({"email": email, "password": "pw123456"}))).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["id"], uid);
    let r = t.call("POST", "/users/login", None, Some(json!({"email": email, "password": "wrong"}))).await;
    assert_error(&r, 400, "Bad Request", "Invalid email or password.", "/users/login");
    let r = t.call("POST", "/users/login", None, Some(json!({"email": email}))).await;
    assert_error(&r, 400, "Bad Request", "Invalid email or password.", "/users/login");

    let r = t.get("/users/me", uid).await;
    assert_eq!(r.json()["username"], "太郎");
    let r = t.get("/users/me", 999_999_999).await;
    assert_error(&r, 400, "Bad Request", "ユーザーが見つかりません。", "/users/me");

    let r = t.call("PUT", "/users/me/profile", Some(uid), Some(json!({"username": "  花子 ", "email": ""}))).await;
    assert_eq!(r.json()["username"], "花子");
    assert_eq!(r.json()["email"], email.as_str());

    let r = t.call("PUT", "/users/me/password", Some(uid), Some(json!({"currentPassword": "pw123456", "newPassword": "123"}))).await;
    assert_error(&r, 400, "Bad Request", "新しいパスワードは6文字以上にしてください。", "/users/me/password");
    let r = t.call("PUT", "/users/me/password", Some(uid), Some(json!({"currentPassword": "bad", "newPassword": "newpass1"}))).await;
    assert_error(&r, 400, "Bad Request", "現在のパスワードが正しくありません。", "/users/me/password");
    let r = t.call("PUT", "/users/me/password", Some(uid), Some(json!({"currentPassword": "pw123456", "newPassword": "newpass1"}))).await;
    assert_eq!(r.status, 204);
    assert_eq!(r.text, "");
    let r = t.call("POST", "/users/login", None, Some(json!({"email": email, "password": "newpass1"}))).await;
    assert_eq!(r.status, 200);
}

#[tokio::test]
async fn login_accepts_hash_made_by_spring() {
    // Java 版（spring-security-crypto 7.0.0 の BCryptPasswordEncoder）が "secret123" に対して作ったハッシュ
    let t = app().await;
    let email = format!("spring{}@example.com", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    sqlx::query(r#"INSERT INTO "user"(username,email,password,created_at) VALUES ('s',$1,$2,now())"#)
        .bind(&email)
        .bind("$2a$10$WB8f/1u0tdd4A6giA39hK./.ASPJ3fOuZtrv64ddsBEvlJtGhAxru")
        .execute(&t.db)
        .await
        .unwrap();
    let r = t.call("POST", "/users/login", None, Some(json!({"email": email, "password": "secret123"}))).await;
    assert_eq!(r.status, 200, "{}", r.text);
}

// ---------------------------------------------------------------------------
// Category
// ---------------------------------------------------------------------------

#[tokio::test]
async fn category_crud_usage_reorder_delete() {
    let t = app().await;
    let uid = t.new_user().await;
    let other = t.new_user().await;

    let r = t.call("POST", "/categories", Some(uid), Some(json!({"name": "食費", "groupName": "  生活 "}))).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let food = r.json();
    assert_eq!(food["type"], "EXPENSE");
    assert_eq!(food["groupName"], "生活");
    assert_eq!(food["userId"], uid);
    let food_id = food["categoryId"].as_i64().unwrap();
    let created_at = food["createdAt"].as_str().unwrap();
    assert!(regex_like_ldt(created_at), "{created_at}");

    let r = t.call("POST", "/categories", Some(uid), Some(json!({"name": "食費"}))).await;
    assert_error(&r, 400, "Bad Request", "Category with name '食費' already exists for this user.", "/categories");
    // 収入/支出で別々に持てる
    let r = t.call("POST", "/categories", Some(uid), Some(json!({"name": "食費", "type": "INCOME"}))).await;
    assert_eq!(r.status, 200);
    let r = t.call("POST", "/categories", Some(uid), Some(json!({"name": "日用品"}))).await;
    let daily_id = r.json()["categoryId"].as_i64().unwrap();
    let r = t.call("POST", "/categories", Some(uid), Some(json!({"name": "x", "type": "BOGUS"}))).await;
    assert_eq!(r.status, 500);

    let r = t.get("/categories", uid).await;
    let names: Vec<String> = r.json().as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, vec!["食費", "食費", "日用品"]);

    // 並べ替え（他人のIDや存在しないIDは無視）
    let r = t.call("PUT", "/categories/order", Some(uid), Some(json!([daily_id, 999999999, food_id]))).await;
    assert_eq!(r.status, 204);
    let r = t.get("/categories", uid).await;
    assert_eq!(r.json()[0]["categoryId"], daily_id);

    // 名前変更・グループ
    let r = t.call("PUT", &format!("/categories/{food_id}"), Some(uid), Some(json!({"name": "食料品"}))).await;
    assert_eq!(r.json()["name"], "食料品");
    assert_eq!(r.json()["groupName"], "生活");
    let r = t.call("PUT", &format!("/categories/{food_id}"), Some(other), Some(json!({"name": "x"}))).await;
    assert_error(&r, 400, "Bad Request", "permission error", &format!("/categories/{food_id}"));
    let r = t.call("PUT", &format!("/categories/{food_id}/group?groupName=%20"), Some(uid), None).await;
    assert!(r.json()["groupName"].is_null());

    // 使用状況と削除
    let r = t
        .call("POST", "/entries", Some(uid), Some(json!({"entryDate": "2026-05-01", "amount": 100, "categoryId": food_id, "type": "EXPENSE"})))
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    let r = t.get("/categories/usage", uid).await;
    assert_eq!(r.json()[food_id.to_string()], 1);

    let r = t.call("DELETE", &format!("/categories/{food_id}"), Some(uid), None).await;
    assert_error(&r, 400, "Bad Request", "このカテゴリには 1 件の取引があります。移動先カテゴリを指定してください。", &format!("/categories/{food_id}"));
    let r = t.call("DELETE", &format!("/categories/{food_id}?reassignTo={food_id}"), Some(uid), None).await;
    assert_eq!(r.json()["message"], "移動先には削除するカテゴリ以外を指定してください。");
    let r = t.call("DELETE", &format!("/categories/{food_id}?reassignTo={daily_id}"), Some(uid), None).await;
    assert_eq!(r.status, 204);
    let r = t.get("/entries", uid).await;
    assert_eq!(r.json()[0]["categoryId"], daily_id);
    assert_eq!(r.json()[0]["categoryName"], "日用品");
}

fn regex_like_ldt(s: &str) -> bool {
    let re = regex::Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d*[1-9])?$").unwrap();
    re.is_match(s)
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[tokio::test]
async fn store_crud_and_delete_detaches_entries() {
    let t = app().await;
    let uid = t.new_user().await;
    let r = t.call("POST", "/stores", Some(uid), Some(json!({"name": "イオン", "type": "スーパー"}))).await;
    let s = r.json();
    assert_eq!(s["type"], "スーパー");
    let sid = s["storeId"].as_i64().unwrap();
    let r = t.call("POST", "/stores", Some(uid), Some(json!({"name": "イオン"}))).await;
    assert_eq!(r.json()["message"], "Store with name 'イオン' already exists for this user.");
    let r = t.call("PUT", &format!("/stores/{sid}"), Some(uid), Some(json!({"name": "AEON"}))).await;
    assert_eq!(r.json()["name"], "AEON");
    assert!(r.json()["type"].is_null());

    let cat = t.call("POST", "/categories", Some(uid), Some(json!({"name": "食費"}))).await.json()["categoryId"].as_i64().unwrap();
    t.call("POST", "/entries", Some(uid), Some(json!({"entryDate": "2026-05-01", "amount": "300", "categoryId": cat, "storeId": sid, "type": "EXPENSE"})))
        .await;
    let r = t.get("/entries", uid).await;
    assert_eq!(r.json()[0]["storeName"], "AEON");
    let r = t.call("DELETE", &format!("/stores/{sid}"), Some(uid), None).await;
    assert_eq!(r.status, 204);
    let r = t.get("/entries", uid).await;
    assert!(r.json()[0]["storeId"].is_null());
    let r = t.call("DELETE", &format!("/stores/{sid}"), Some(uid), None).await;
    assert_eq!(r.json()["message"], format!("Store not found with id: {sid}"));
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn entry_crud_and_number_format() {
    let t = app().await;
    let uid = t.new_user().await;
    let other = t.new_user().await;
    let cat = t.call("POST", "/categories", Some(uid), Some(json!({"name": "給与", "type": "INCOME"}))).await.json()["categoryId"].as_i64().unwrap();

    let r = t
        .call(
            "POST",
            "/entries",
            Some(uid),
            Some(json!({"entryDate": "2026-05-25", "amount": 250000, "categoryId": cat, "type": "INCOME", "memo": "5月分", "fundPoolId": null})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    let e = r.json();
    // 作成直後はリクエストの BigDecimal がそのまま返る（Java 版と同じ）
    assert!(r.text.contains("\"amount\":250000"), "{}", r.text);
    assert_eq!(e["username"], "テスト");
    assert_eq!(e["entryDate"], "2026-05-25");
    assert_eq!(e["excludeFromSimulation"], false);
    assert!(e["storeId"].is_null() && e["storeName"].is_null());
    let id = e["id"].as_i64().unwrap();

    // DB から読むと numeric(38,2) の scale で返る
    let r = t.get("/entries", uid).await;
    assert!(r.text.contains("\"amount\":250000.00"), "{}", r.text);

    let r = t.call("POST", "/entries", Some(other), Some(json!({"entryDate": "2026-05-25", "amount": 1, "categoryId": cat, "type": "EXPENSE"}))).await;
    assert_error(&r, 400, "Bad Request", "Category does not belong to the user.", "/entries");

    let r = t.get("/entries?since=2026-05-26", uid).await;
    assert_eq!(r.json().as_array().unwrap().len(), 0);
    let r = t.get("/entries?since=2026-05-01&until=2026-05-31", uid).await;
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    let r = t.get("/entries?until=2026-05-24", uid).await;
    assert_eq!(r.json().as_array().unwrap().len(), 0);

    let r = t
        .call("PUT", &format!("/entries/{id}"), Some(uid), Some(json!({"entryDate": "2026-05-26", "amount": "1234.5", "categoryId": cat, "type": "INCOME", "excludeFromSimulation": true})))
        .await;
    assert!(r.text.contains("\"amount\":1234.5"), "{}", r.text);
    assert_eq!(r.json()["excludeFromSimulation"], true);
    let r = t.call("PUT", &format!("/entries/{id}"), Some(other), Some(json!({"entryDate": "2026-05-26", "amount": 1, "categoryId": cat, "type": "INCOME"}))).await;
    assert_eq!(r.json()["message"], "You do not have permission to update this entry.");

    let r = t.call("DELETE", &format!("/entries/{id}"), Some(other), None).await;
    assert_eq!(r.json()["message"], "You do not have permission to delete this entry.");
    let r = t.call("DELETE", &format!("/entries/{id}"), Some(uid), None).await;
    assert_eq!(r.status, 204);
    let r = t.call("DELETE", &format!("/entries/{id}"), Some(uid), None).await;
    assert_eq!(r.json()["message"], format!("Entry not found with id: {id}"));

    t.call("POST", "/entries", Some(uid), Some(json!({"entryDate": "2026-05-25", "amount": 1, "categoryId": cat, "type": "INCOME"}))).await;
    assert_eq!(t.call("DELETE", "/entries", Some(uid), None).await.status, 204);
    assert_eq!(t.get("/entries", uid).await.json().as_array().unwrap().len(), 0);
}

// ---------------------------------------------------------------------------
// Goal
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_upsert_get_delete() {
    let t = app().await;
    let uid = t.new_user().await;
    let r = t.get("/goals", uid).await;
    assert_eq!(r.status, 204);
    let r = t.call("PUT", "/goals", Some(uid), Some(json!({"targetName": " 旅行 ", "targetAmount": 500000, "targetDate": "2027-12-31"}))).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let g = r.json();
    assert_eq!(g["targetName"], "旅行");
    assert_eq!(g["currentSavings"], 0);
    let id = g["id"].as_i64().unwrap();
    let r = t.call("PUT", "/goals", Some(uid), Some(json!({"targetName": "旅行2", "targetAmount": 1, "targetDate": "2027-12-31", "currentSavings": 10}))).await;
    assert_eq!(r.json()["id"], id);
    let r = t.get("/goals", uid).await;
    assert!(r.text.contains("\"targetAmount\":1.00"), "{}", r.text);
    let r = t.call("PUT", "/goals", Some(uid), Some(json!({"targetName": "x", "targetAmount": 0, "targetDate": "2027-12-31"}))).await;
    assert_eq!(r.json()["message"], "目標金額は正の数で入力してください。");
    let r = t.call("PUT", "/goals", Some(uid), Some(json!({"targetName": "x", "targetAmount": 1}))).await;
    assert_eq!(r.json()["message"], "目標日を入力してください。");
    assert_eq!(t.call("DELETE", "/goals", Some(uid), None).await.status, 204);
    assert_eq!(t.get("/goals", uid).await.status, 204);
}

// ---------------------------------------------------------------------------
// FixedCost + 自動記帳
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fixed_cost_crud_and_auto_post() {
    let t = app().await;
    let uid = t.new_user().await;
    let r = t.call("POST", "/fixed-costs", Some(uid), Some(json!({"name": " 家賃 ", "amount": 80000, "paymentDay": 1, "autoPost": true}))).await;
    assert_eq!(r.status, 201, "{}", r.text);
    let fc = r.json();
    assert_eq!(fc["name"], "家賃");
    assert_eq!(fc["autoPost"], true);
    let id = fc["id"].as_i64().unwrap();

    let r = t.call("POST", "/fixed-costs", Some(uid), Some(json!({"name": "x", "amount": 1, "paymentDay": 32}))).await;
    assert_eq!(r.json()["message"], "支払日は1〜31で指定してください。");
    let r = t.call("POST", "/fixed-costs", Some(uid), Some(json!({"name": "x", "amount": -1}))).await;
    assert_eq!(r.json()["message"], "金額は0以上で入力してください。");

    // 今月1日ぶんが記帳される（作成月=今月）
    let r = t.call("POST", "/fixed-costs/apply", Some(uid), None).await;
    assert_eq!(r.json()["created"], 1);
    let r = t.call("POST", "/fixed-costs/apply", Some(uid), None).await;
    assert_eq!(r.json()["created"], 0, "冪等");
    let entries = t.get("/entries", uid).await.json();
    assert_eq!(entries[0]["memo"], "家賃");
    assert_eq!(entries[0]["note"], "固定費から自動記帳");
    assert_eq!(entries[0]["categoryName"], "固定費");
    assert_eq!(entries[0]["excludeFromSimulation"], true);

    // 2ヶ月前に作ったことにすると、追いつきで 2 件増える
    sqlx::query("UPDATE fixed_cost SET created_at = created_at - interval '62 days' WHERE id = $1").bind(id).execute(&t.db).await.unwrap();
    let r = t.call("POST", "/fixed-costs/apply", Some(uid), None).await;
    assert_eq!(r.json()["created"], 2);

    let r = t.call("PUT", &format!("/fixed-costs/{id}"), Some(uid), Some(json!({"name": "家賃2", "amount": 1}))).await;
    assert_eq!(r.json()["autoPost"], false);
    assert!(r.json()["paymentDay"].is_null());
    let other = t.new_user().await;
    let r = t.call("PUT", &format!("/fixed-costs/{id}"), Some(other), Some(json!({"name": "x", "amount": 1}))).await;
    assert_eq!(r.json()["message"], format!("固定費が見つかりません: {id}"));
    assert_eq!(t.get("/fixed-costs", uid).await.json().as_array().unwrap().len(), 1);
    assert_eq!(t.call("DELETE", &format!("/fixed-costs/{id}"), Some(uid), None).await.status, 204);
}

// ---------------------------------------------------------------------------
// Pool / 振替 / カード引き落とし
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pools_default_balance_transfers_and_card_settlement() {
    let t = app().await;
    let uid = t.new_user().await;

    // 1件も無ければメイン口座が自動作成される
    let r = t.get("/pools", uid).await;
    let pools = r.json();
    assert_eq!(pools.as_array().unwrap().len(), 1);
    assert_eq!(pools[0]["name"], "メイン口座");
    assert_eq!(pools[0]["primary"], true);
    assert_eq!(pools[0]["kind"], "BANK");
    let main_id = pools[0]["id"].as_i64().unwrap();

    let r = t.call("POST", "/pools", Some(uid), Some(json!({"name": "", "kind": "card"}))).await;
    assert_eq!(r.json()["message"], "口座名を入力してください。");

    // カード: 15日締め・翌月10日払い・メイン口座から自動引き落とし
    let r = t
        .call(
            "POST",
            "/pools",
            Some(uid),
            Some(json!({"name": "楽天カード", "kind": " card ", "color": "#bf0000", "closingDay": 15, "paymentDay": 40, "settlementPoolId": main_id, "autoSettle": true})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.text);
    let card = r.json();
    assert_eq!(card["kind"], "CARD");
    assert_eq!(card["paymentDay"], 31, "1〜31 に丸める");
    assert_eq!(card["autoSettle"], true);
    assert_eq!(card["primary"], false);
    assert_eq!(card["sortOrder"], 1);
    let card_id = card["id"].as_i64().unwrap();
    let r = t.call("PATCH", &format!("/pools/{card_id}"), Some(uid), Some(json!({"paymentDay": 10}))).await;
    assert_eq!(r.json()["paymentDay"], 10);

    let cat = t.call("POST", "/categories", Some(uid), Some(json!({"name": "食費"}))).await.json()["categoryId"].as_i64().unwrap();
    // 3ヶ月前の利用 → 締め後の引き落としが過去日になる
    let today = chrono::Utc::now().date_naive();
    let used = today - chrono::Duration::days(95);
    t.call("POST", "/entries", Some(uid), Some(json!({"entryDate": used.to_string(), "amount": 5000, "categoryId": cat, "type": "EXPENSE", "fundPoolId": card_id})))
        .await;
    let pools = t.get("/pools", uid).await.json();
    let card_bal = pools.as_array().unwrap().iter().find(|p| p["id"] == card_id).unwrap()["balance"].clone();
    assert_eq!(card_bal.to_string(), "-5000.00");

    let r = t.call("POST", "/pools/settle", Some(uid), None).await;
    assert_eq!(r.json()["cardSettlements"], 1, "{}", r.text);
    assert_eq!(r.json()["postedFixedCosts"], 0);
    let r = t.call("POST", "/pools/settle", Some(uid), None).await;
    assert_eq!(r.json()["cardSettlements"], 0, "冪等");
    let transfers = t.get("/pools/transfers", uid).await.json();
    assert_eq!(transfers[0]["fromPoolName"], "メイン口座");
    assert_eq!(transfers[0]["toPoolName"], "楽天カード");
    assert!(transfers[0]["memo"].as_str().unwrap().ends_with("月締め分の引き落とし（楽天カード）"));
    let pools = t.get("/pools", uid).await.json();
    let bal = |id: i64| pools.as_array().unwrap().iter().find(|p| p["id"] == id).unwrap()["balance"].to_string();
    assert_eq!(bal(card_id), "0.00");
    assert_eq!(bal(main_id), "-5000.00");
    // 引き落とし済みなので未払い明細は空
    assert_eq!(t.get(&format!("/pools/{card_id}/entries"), uid).await.json().as_array().unwrap().len(), 0);

    // 手動振替
    let r = t.call("POST", "/pools/transfers", Some(uid), Some(json!({"fromPoolId": main_id, "toPoolId": main_id, "amount": 1, "transferDate": "2026-01-01"}))).await;
    assert_eq!(r.json()["message"], "振替元と振替先には別の口座を選んでください。");
    let r = t.call("POST", "/pools/transfers", Some(uid), Some(json!({"toPoolId": main_id}))).await;
    assert_eq!(r.json()["validationErrors"]["fromPoolId"], "振替元を選択してください。");
    let r = t
        .call("POST", "/pools/transfers", Some(uid), Some(json!({"fromPoolId": main_id, "toPoolId": card_id, "amount": 100, "transferDate": "2026-01-01", "memo": "  "})))
        .await;
    assert_eq!(r.status, 201);
    assert!(r.json()["memo"].is_null());
    let tid = r.json()["id"].as_i64().unwrap();
    assert_eq!(t.call("DELETE", &format!("/pools/transfers/{tid}"), Some(uid), None).await.status, 204);

    // 主口座の削除 → 次の口座が主口座になる。最後の1つは消せない
    assert_eq!(t.call("DELETE", &format!("/pools/{main_id}"), Some(uid), None).await.status, 204);
    let pools = t.get("/pools", uid).await.json();
    assert_eq!(pools.as_array().unwrap().len(), 1);
    assert_eq!(pools[0]["primary"], true);
    assert_eq!(pools[0]["settlementPoolId"], serde_json::Value::Null);
    assert_eq!(pools[0]["autoSettle"], false);
    let r = t.call("DELETE", &format!("/pools/{card_id}"), Some(uid), None).await;
    assert_eq!(r.json()["message"], "最後の口座は削除できません。");
}

#[tokio::test]
async fn pools_heal_duplicate_default_pools() {
    let t = app().await;
    let uid = t.new_user().await;
    for _ in 0..3 {
        sqlx::query(
            "INSERT INTO fund_pool (user_id,name,initial_balance,is_primary,sort_order,kind,auto_settle,created_at) VALUES ($1,'メイン口座',0,true,0,'BANK',false,now())",
        )
        .bind(uid)
        .execute(&t.db)
        .await
        .unwrap();
    }
    let pools = t.get("/pools", uid).await.json();
    assert_eq!(pools.as_array().unwrap().len(), 1);
    assert_eq!(pools[0]["primary"], true);
}
