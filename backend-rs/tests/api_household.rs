//! Import / Inventory / Meal の API テスト。

mod common;

use common::{app, assert_error};
use serde_json::json;

#[tokio::test]
async fn import_csv_preview_and_commit() {
    let t = app().await;
    let uid = t.new_user().await;
    t.call("POST", "/categories", Some(uid), Some(json!({"name": "食費"}))).await;
    let pool = t.call("POST", "/pools", Some(uid), Some(json!({"name": "財布", "kind": "CASH"}))).await.json()["id"].as_i64().unwrap();
    let csv = "\u{FEFF}日付,金額,カテゴリ,店舗,メモ,タイプ,口座,備考,除外\r\n\
               2026-05-01,\"1,200\",食費,イオン,\"牛乳, パン\",,財布,,\r\n\
               \r\n\
               2026-05-02,3000,給与,,,収入,不明口座,臨時,1\r\n\
               2026/05/03,abc,,,,,,,\r\n\
               2026-05-04,-5,,イオン,,,,,\r\n";
    let r = t.call("POST", "/import/preview", Some(uid), Some(json!({"format": "CSV", "content": csv}))).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let v = r.json();
    assert_eq!(v["totalRows"], 4);
    assert_eq!(v["okCount"], 1);
    assert_eq!(v["warningCount"], 1);
    assert_eq!(v["errorCount"], 2);
    assert!(v["headerError"].is_null());
    let rows = v["rows"].as_array().unwrap();
    assert_eq!(rows[0]["line"], 2);
    assert_eq!(rows[0]["amount"], 1200);
    assert_eq!(rows[0]["memo"], "牛乳, パン");
    assert_eq!(rows[0]["newCategory"], false);
    assert_eq!(rows[0]["newStore"], true);
    assert_eq!(rows[0]["pool"], "財布");
    assert_eq!(rows[1]["line"], 4);
    assert_eq!(rows[1]["type"], "INCOME");
    assert_eq!(rows[1]["newCategory"], true);
    assert_eq!(rows[1]["status"], "WARNING");
    assert_eq!(rows[1]["pool"], "主口座（未検出: 不明口座）");
    assert_eq!(rows[1]["note"], "臨時");
    assert_eq!(rows[1]["excludeFromSimulation"], true);
    assert_eq!(rows[2]["message"], "日付の形式が不正です（yyyy-MM-dd）: 2026/05/03");
    assert!(rows[2]["amount"].is_null());
    assert_eq!(rows[3]["message"], "金額は0より大きい必要があります: -5");
    assert_eq!(rows[3]["newStore"], false, "ERROR 行は新規判定しない");

    let r = t.call("POST", "/import", Some(uid), Some(json!({"format": "csv", "content": csv}))).await;
    let v = r.json();
    assert_eq!(v["successCount"], 2);
    assert_eq!(v["errorCount"], 2);
    assert_eq!(v["errors"][0], "行4: 口座「不明口座」が見つからないため主口座に登録します");
    assert_eq!(v["createdEntryIds"].as_array().unwrap().len(), 2);
    let entries = t.get("/entries", uid).await.json();
    let e = entries.as_array().unwrap().iter().find(|e| e["memo"] == "牛乳, パン").unwrap().clone();
    assert_eq!(e["fundPoolId"], pool);
    assert_eq!(e["storeName"], "イオン");

    let r = t.call("POST", "/import", Some(uid), Some(json!({"format": "csv", "content": "a,b\n1,2"}))).await;
    assert_eq!(r.json()["errorCount"], 1);
    assert!(r.json()["errors"][0].as_str().unwrap().starts_with("必須カラム「日付」と「金額」"));
    let r = t.call("POST", "/import", Some(uid), Some(json!({"format": "xml", "content": "x"}))).await;
    assert_error(&r, 400, "Bad Request", "サポートされていないフォーマットです: xml（csv または markdown を指定してください）", "/import");
    let r = t.call("POST", "/import", Some(uid), Some(json!({"format": " "}))).await;
    assert_eq!(r.json()["validationErrors"]["content"], "インポートデータは必須です");
}

#[tokio::test]
async fn import_markdown() {
    let t = app().await;
    let uid = t.new_user().await;
    let md = "---\ndate: 2026-05-10\ntotal: 2,480\ntype: groceries\nstore: 業務スーパー\n---\n# レシート\n- 鶏肉\n* 卵\n\n";
    let r = t.call("POST", "/import/preview", Some(uid), Some(json!({"format": "markdown", "content": md}))).await;
    let row = r.json()["rows"][0].clone();
    assert_eq!(row["category"], "食費");
    assert_eq!(row["amount"], 2480);
    assert_eq!(row["memo"], "# レシート, 鶏肉, 卵");
    let r = t.call("POST", "/import", Some(uid), Some(json!({"format": "markdown", "content": md}))).await;
    assert_eq!(r.json()["successCount"], 1);
    let r = t.call("POST", "/import/preview", Some(uid), Some(json!({"format": "markdown", "content": "no front"}))).await;
    assert_eq!(r.json()["headerError"], "Markdownのフロントマッター（---で囲まれた部分）が見つかりません");
}

#[tokio::test]
async fn inventory_and_meals() {
    let t = app().await;
    let uid = t.new_user().await;
    let today = chrono::Utc::now().date_naive();
    let soon = (today + chrono::Duration::days(1)).to_string();
    let r = t
        .call("POST", "/inventory", Some(uid), Some(json!({"itemName": "鶏むね肉", "quantity": 4, "purchasePrice": 600, "expiryDate": soon})))
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    let inv = r.json();
    assert_eq!(inv["unit"], "個");
    assert_eq!(inv["storage"], "REFRIGERATED");
    assert_eq!(inv["isConsumed"], false);
    assert!(inv["daysUntilExpiry"].as_i64().unwrap() >= 0);
    let inv_id = inv["id"].as_i64().unwrap();
    let r = t.call("POST", "/inventory", Some(uid), Some(json!({"itemName": "米", "quantity": 1, "storage": "ROOM_TEMP"}))).await;
    let rice = r.json()["id"].as_i64().unwrap();
    assert!(r.json()["daysUntilExpiry"].is_null());

    let r = t.call("POST", "/inventory", Some(uid), Some(json!({"itemName": "x", "quantity": 0}))).await;
    assert_eq!(r.json()["validationErrors"]["quantity"], "数量は0より大きい必要があります");
    let r = t.call("POST", "/inventory", Some(uid), Some(json!({"itemName": "x", "quantity": 1, "storage": "HOT"}))).await;
    assert_error(&r, 400, "Bad Request", "No enum constant com.study.kakeibo.entity.StorageType.HOT", "/inventory");
    let r = t.call("POST", "/inventory", Some(uid), Some(json!({"itemName": "x", "quantity": 1, "expiryDate": "明日"}))).await;
    assert_eq!(r.json()["message"], "日付の形式が正しくありません。yyyy-MM-dd 形式で指定してください");

    assert_eq!(t.get("/inventory", uid).await.json().as_array().unwrap().len(), 2);
    assert_eq!(t.get("/inventory?storage=ROOM_TEMP", uid).await.json().as_array().unwrap().len(), 1);
    let exp = t.get("/inventory/expiring?days=3", uid).await.json();
    assert_eq!(exp.as_array().unwrap().len(), 1);
    assert_eq!(exp[0]["id"], inv_id);

    // 食事: 鶏むね肉 1/4 → 150円、2人前 → 75円
    let r = t
        .call(
            "POST",
            "/meals",
            Some(uid),
            Some(json!({"mealDatetime": "2026-05-10T19:00:00", "mealType": "DINNER", "title": "親子丼", "servings": 2,
                        "items": [{"inventoryId": inv_id, "quantityUsed": 1}, {"inventoryId": rice, "quantityUsed": 0.5}]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    let m = r.json();
    assert!(r.text.contains("\"estimatedTotalCost\":150.00"), "{}", r.text);
    assert!(r.text.contains("\"costPerServing\":75.00"), "{}", r.text);
    assert_eq!(m["mealDatetime"], "2026-05-10T19:00:00");
    assert_eq!(m["items"][0]["itemName"], "鶏むね肉");
    assert_eq!(m["items"][1]["estimatedCost"], 0);
    let meal_id = m["id"].as_i64().unwrap();

    let r = t.call("POST", "/meals", Some(uid), Some(json!({"mealDatetime": "2026-05-10T19:00:00", "mealType": "DINNER", "title": "x", "servings": null, "items": [{"quantityUsed": -1}]}))).await;
    let ve = r.json()["validationErrors"].clone();
    assert_eq!(ve["servings"], "人数は必須です");
    assert_eq!(ve["items[0].inventoryId"], "食材IDは必須です");
    assert_eq!(ve["items[0].quantityUsed"], "使用量は0より大きい必要があります");
    let r = t.call("POST", "/meals", Some(uid), Some(json!({"mealDatetime": "2026-05-10T07:00", "mealType": "BRUNCH", "title": "x"}))).await;
    assert_eq!(r.json()["message"], "No enum constant com.study.kakeibo.entity.MealType.BRUNCH");

    let list = t.get("/meals?since=2026-05-10&until=2026-05-10", uid).await;
    assert!(list.text.contains("\"estimatedTotalCost\":150.00"), "{}", list.text);
    assert_eq!(list.json()[0]["items"].as_array().unwrap().len(), 2);
    let r = t.get("/meals?since=2026-05-10", uid).await;
    assert_eq!(r.json()["message"], "必須パラメーターが不足しています: until");
    let r = t.get(&format!("/meals/{meal_id}"), uid).await;
    assert_eq!(r.json()["title"], "親子丼");
    let other = t.new_user().await;
    let r = t.get(&format!("/meals/{meal_id}"), other).await;
    assert_eq!(r.json()["message"], "Meal not found or permission denied");
    assert_eq!(t.call("DELETE", &format!("/meals/{meal_id}"), Some(uid), None).await.status, 204);

    let r = t.call("PUT", &format!("/inventory/{inv_id}/consume"), Some(uid), None).await;
    assert_eq!(r.json()["isConsumed"], true);
    assert!(r.text.contains("\"quantity\":4.00"), "{}", r.text);
    let r = t.call("PUT", &format!("/inventory/{rice}"), Some(uid), Some(json!({"itemName": "無洗米", "quantity": 2, "unit": "kg"}))).await;
    assert_eq!(r.json()["unit"], "kg");
    assert_eq!(r.json()["storage"], "REFRIGERATED");
    assert_eq!(t.call("DELETE", &format!("/inventory/{rice}"), Some(other), None).await.json()["message"], "Inventory not found or permission denied");
    assert_eq!(t.call("DELETE", &format!("/inventory/{inv_id}"), Some(uid), None).await.status, 204);
}
