//! LLM 設定 / Shopping / Receipt / Chat（SSE・ツール）/ images の API テスト。
//! LLM はテスト内で起動する OpenAI 互換の偽サーバー（tests/common/fake_llm.rs）を使う。

mod common;

use axum::body::Body;
use axum::http::Request;
use common::fake_llm;
use common::{app, assert_error, TestApp};
use serde_json::json;

async fn set_llm(t: &TestApp, uid: i64, purpose: &str, base: &str, model: &str, extra: serde_json::Value) {
    let mut body = json!({"baseUrl": base, "model": model, "apiKey": "sk-test-1234567890abcdef"});
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    let r = t.call("PUT", &format!("/users/me/llm-config/{purpose}"), Some(uid), Some(body)).await;
    assert_eq!(r.status, 200, "{}", r.text);
}

fn multipart(fields: &[(&str, Option<(&str, &str)>, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "----kakeibotestboundary";
    let mut body = Vec::new();
    for (name, file, data) in fields {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match file {
            Some((fname, ct)) => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\nContent-Type: {ct}\r\n\r\n").as_bytes(),
            ),
            None => body.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes()),
        }
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn post_multipart(t: &TestApp, path: &str, uid: i64, fields: &[(&str, Option<(&str, &str)>, &[u8])]) -> common::Resp {
    let (ct, body) = multipart(fields);
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("X-User-Id", uid.to_string())
        .header("Content-Type", ct)
        .body(Body::from(body))
        .unwrap();
    t.send(req).await
}

#[tokio::test]
async fn llm_config_crud_and_java_encrypted_key() {
    let t = app().await;
    let uid = t.new_user().await;
    let r = t.get("/users/me/llm-config", uid).await;
    assert_eq!(
        r.json()["chat"],
        json!({"configured": false, "baseUrl": null, "model": null, "hasKey": false, "maskedKey": null, "supportsVision": false, "directOcr": false})
    );
    let r = t.call("PUT", "/users/me/llm-config/Chat", Some(uid), Some(json!({"baseUrl": " https://x/v1 ", "model": "m", "apiKey": "  sk-abcd5678 "}))).await;
    let v = r.json();
    assert_eq!(v["maskedKey"], "****5678");
    assert_eq!(v["baseUrl"], "https://x/v1");
    assert!(!r.text.contains("sk-abcd"), "生のキーは返さない");
    // キー省略で更新 → 既存キー維持、supports_tools はリセット
    sqlx::query("UPDATE user_llm_config SET supports_tools = true WHERE user_id = $1").bind(uid).execute(&t.db).await.unwrap();
    let r = t.call("PUT", "/users/me/llm-config/chat", Some(uid), Some(json!({"baseUrl": "https://y", "model": "m2", "supportsVision": true}))).await;
    assert_eq!(r.json()["maskedKey"], "****5678");
    assert_eq!(r.json()["supportsVision"], true);
    let st: Option<bool> = sqlx::query_scalar("SELECT supports_tools FROM user_llm_config WHERE user_id = $1").bind(uid).fetch_one(&t.db).await.unwrap();
    assert_eq!(st, None);

    let r = t.call("PUT", "/users/me/llm-config/vision", Some(uid), Some(json!({"baseUrl": "https://y", "model": "m"}))).await;
    assert_error(&r, 400, "Bad Request", "APIキーを入力してください。", "/users/me/llm-config/vision");
    let r = t.call("PUT", "/users/me/llm-config/audio", Some(uid), Some(json!({"baseUrl": "x"}))).await;
    assert_eq!(r.json()["message"], "用途は chat または vision を指定してください。");
    let r = t.call("PUT", "/users/me/llm-config/chat", Some(uid), Some(json!({"baseUrl": " ", "model": "m"}))).await;
    assert_eq!(r.json()["message"], "ベースURLを入力してください。");

    // Java 版（Encryptors.delux）が暗号化した既存キーを復号できる
    sqlx::query("UPDATE user_llm_config SET api_key_enc = $1 WHERE user_id = $2 AND purpose = 'CHAT'")
        .bind("d1bcfcf7c4099747723974ab541a44743815181a55fd7f99e94ff9bc5506538a3c47c91ff062c13f92b8ae587334802b8f242670743245c8")
        .bind(uid)
        .execute(&t.db)
        .await
        .unwrap();
    let r = t.get("/users/me/llm-config", uid).await;
    assert_eq!(r.json()["chat"]["maskedKey"], "****cdef");

    assert_eq!(t.call("DELETE", "/users/me/llm-config/CHAT", Some(uid), None).await.status, 204);
    assert_eq!(t.get("/users/me/llm-config", uid).await.json()["chat"]["configured"], false);
}

#[tokio::test]
async fn shopping_with_and_without_llm() {
    let t = app().await;
    let llm = fake_llm::start().await;
    let uid = t.new_user().await;
    let r = t.call("POST", "/shopping", Some(uid), Some(json!({"name": " 牛乳 "}))).await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json(), json!({"id": r.json()["id"], "name": "牛乳", "quantity": null, "estimatedPrice": null, "checked": false}));
    t.call("POST", "/shopping", Some(uid), Some(json!({"name": "トイレットペーパー"}))).await;
    let r = t.call("POST", "/shopping", Some(uid), Some(json!({"name": ""}))).await;
    assert_eq!(r.json()["validationErrors"]["name"], "品名を入力してください。");

    // LLM 未設定で見積り対象あり → Java 同様 500（rollback-only）
    let r = t.call("POST", "/shopping/estimate-pending", Some(uid), None).await;
    assert_eq!(r.status, 500);

    set_llm(&t, uid, "chat", &llm.base_url, "test-model", json!({})).await;
    let r = t.call("POST", "/shopping/estimate-pending", Some(uid), None).await;
    let v = r.json();
    assert_eq!(v[0]["quantity"], "1L");
    assert_eq!(v[0]["estimatedPrice"], 220);
    assert_eq!(v[1]["estimatedPrice"], 5980, "598.0 の数字だけを拾う（Java と同じ）");
    assert_eq!(llm.fake.last()["max_completion_tokens"], 48 + 2 * 40);

    let id = v[0]["id"].as_i64().unwrap();
    let r = t.call("POST", &format!("/shopping/{id}/reestimate"), Some(uid), None).await;
    assert_eq!(r.json()["quantity"], "6個");
    assert_eq!(r.json()["estimatedPrice"], 250);
    let r = t.call("PATCH", &format!("/shopping/{id}"), Some(uid), Some(json!({"checked": true, "estimatedPrice": -1, "quantity": " "}))).await;
    assert_eq!(r.json(), json!({"id": id, "name": "牛乳", "quantity": null, "estimatedPrice": null, "checked": true}));
    assert_eq!(t.call("DELETE", &format!("/shopping/{id}"), Some(uid), None).await.status, 204);
    let r = t.call("DELETE", &format!("/shopping/{id}"), Some(uid), None).await;
    assert_eq!(r.json()["message"], format!("アイテムが見つかりません: {id}"));
}

#[tokio::test]
async fn receipt_scan_direct_mode() {
    let t = app().await;
    let llm = fake_llm::start().await;
    let uid = t.new_user().await;
    let png: &[u8] = b"\x89PNG\r\n\x1a\nfake";
    let r = post_multipart(&t, "/receipts/scan", uid, &[("file", Some(("r.png", "image/png")), png)]).await;
    assert_error(&r, 400, "Bad Request", "画像・OCR用のLLM API設定が未登録です。設定画面でベースURL・モデル・APIキーを登録してください。", "/receipts/scan");
    let r = post_multipart(&t, "/receipts/scan", uid, &[("file", Some(("r.txt", "text/plain")), b"x")]).await;
    assert_eq!(r.json()["message"], "画像ファイルを指定してください。");
    let r = post_multipart(&t, "/receipts/scan", uid, &[("file", Some(("r.png", "image/png")), b"")]).await;
    assert_eq!(r.json()["message"], "画像ファイルが空です。");
    let r = post_multipart(&t, "/receipts/scan", uid, &[("other", None, b"x")]).await;
    assert_eq!(r.status, 500);

    set_llm(&t, uid, "vision", &llm.base_url, "vision-model", json!({"directOcr": true})).await;
    let r = post_multipart(&t, "/receipts/scan", uid, &[("file", Some(("r.png", "image/png")), png)]).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let v = r.json();
    assert_eq!(v["totalAmount"], 1280);
    assert_eq!(v["items"][1]["price"], 1082);
    assert_eq!(v["memo"], "イオン\n牛乳, 198\nパン, 1082");
    let req = llm.fake.last();
    assert_eq!(req["max_completion_tokens"], 2048);
    let url = req["messages"][0]["content"][1]["image_url"]["url"].as_str().unwrap();
    assert!(url.starts_with("data:image/png;base64,"));
    assert!(req["messages"][0]["content"][0]["text"].as_str().unwrap().contains("（なし）"));
}

#[tokio::test]
async fn llm_errors_are_502() {
    let t = app().await;
    let llm = fake_llm::start().await;
    let uid = t.new_user().await;
    set_llm(&t, uid, "chat", &llm.base_url, "broken", json!({})).await;
    sqlx::query("UPDATE user_llm_config SET supports_tools = false WHERE user_id = $1").bind(uid).execute(&t.db).await.unwrap();
    let sid = t.call("POST", "/chats", Some(uid), None).await.json()["id"].as_i64().unwrap();
    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), uid, &[("content", None, "こんにちは".as_bytes())]).await;
    assert_eq!(r.status, 502, "{}", r.text);
    let v = r.json();
    assert_eq!(v["error"], "LLM Error");
    assert_eq!(
        v["message"],
        format!(
            "LLM APIエラー (HTTP 401)。APIキーが正しいか確認してください。 [接続先: {}/v1/chat/completions / 応答: {{\"error\":{{\"message\":\"invalid api key\"}}}}]",
            llm.base_url
        )
    );
    // 1 トランザクションなのでユーザーメッセージも残らない
    let msgs = t.get(&format!("/chats/{sid}/messages"), uid).await.json();
    assert_eq!(msgs.as_array().unwrap().len(), 0);

    set_llm(&t, uid, "chat", "http://127.0.0.1:9", "m", json!({})).await;
    sqlx::query("UPDATE user_llm_config SET supports_tools = false WHERE user_id = $1").bind(uid).execute(&t.db).await.unwrap();
    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), uid, &[("content", None, b"x")]).await;
    assert_eq!(r.status, 502);
    assert!(r.json()["message"].as_str().unwrap().starts_with("LLM APIに接続できませんでした（接続先: http://127.0.0.1:9/v1/chat/completions）"));
}

#[tokio::test]
async fn chat_sessions_messages_tools_and_memory() {
    let t = app().await;
    let llm = fake_llm::start().await;
    let uid = t.new_user().await;
    let other = t.new_user().await;

    let r = t.call("POST", "/chats", Some(uid), None).await;
    assert_eq!(r.status, 201, "{}", r.text);
    let s = r.json();
    assert_eq!(s["title"], "新しいチャット");
    assert_eq!(s["messageCount"], 0);
    let sid = s["id"].as_i64().unwrap();
    let r = t.call("POST", "/chats", Some(uid), Some(json!({"title": " 予算 "}))).await;
    assert_eq!(r.json()["title"], "予算");

    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), uid, &[("content", None, b"hi")]).await;
    assert_error(&r, 400, "Bad Request", "チャット用のLLM API設定が未登録です。設定画面でベースURL・モデル・APIキーを登録してください。", &format!("/chats/{sid}/messages"));
    set_llm(&t, uid, "chat", &llm.base_url, "tool-model", json!({})).await;
    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), uid, &[("content", None, b"  ")]).await;
    assert_eq!(r.json()["message"], "メッセージを入力してください。");
    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), uid, &[("file", Some(("a.png", "image/png")), b"png")]).await;
    assert_eq!(r.json()["message"], "このチャットモデルは画像に対応していません。設定で画像対応モデルを指定し「画像対応」をONにしてください。");
    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), other, &[("content", None, b"x")]).await;
    assert_eq!(r.json()["message"], format!("チャットが見つかりません: {sid}"));

    // ツール付き: 1 回目にツール要求 → get_month_summary を実行 → 2 回目で最終回答
    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), uid, &[("content", None, " 5月の食費は？ ".as_bytes())]).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let v = r.json();
    assert_eq!(v["userMessage"]["content"], "5月の食費は？");
    assert_eq!(v["userMessage"]["imageUrl"], serde_json::Value::Null);
    assert_eq!(v["aiMessage"]["role"], "assistant");
    assert_eq!(v["aiMessage"]["content"], "ツールの結果: 2026-05: 収入 0円 / 支出 0円 / 収支 0円。");
    assert_eq!(v["relatedQuestions"], json!(["外食費を減らすには？", "予算の立て方は", "貯金のコツ"]));
    let cached: Option<bool> = sqlx::query_scalar("SELECT supports_tools FROM user_llm_config WHERE user_id = $1").bind(uid).fetch_one(&t.db).await.unwrap();
    assert_eq!(cached, Some(true));
    let s = t.get(&format!("/chats/{sid}"), uid).await.json();
    assert_eq!(s["title"], "食費の相談");
    assert_eq!(s["messageCount"], 2);
    assert_eq!(t.get("/chats/memory", uid).await.json()["content"], "- 一人暮らし\n- 外食が多い");
    // system プロンプトに家計コンテキストが入る
    let first = &llm.fake.all()[0];
    let system = first["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("の家計スナップショット"), "{system}");
    assert_eq!(first["tool_choice"], "auto");
    assert_eq!(first["tools"][0]["function"]["name"], "get_month_summary");

    // セッション一覧・タイトル変更・メッセージ編集/削除
    assert_eq!(t.get("/chats", uid).await.json().as_array().unwrap().len(), 2);
    let r = t.call("PATCH", &format!("/chats/{sid}"), Some(uid), Some(json!({"title": ""}))).await;
    assert_eq!(r.json()["validationErrors"]["title"], "must not be blank");
    let r = t.call("PATCH", &format!("/chats/{sid}"), Some(uid), Some(json!({"title": "x".repeat(101)}))).await;
    assert_eq!(r.json()["validationErrors"]["title"], "size must be between 0 and 100");
    let r = t.call("PATCH", &format!("/chats/{sid}"), Some(uid), Some(json!({"title": " 新題 "}))).await;
    assert_eq!(r.json()["title"], "新題");
    let msgs = t.get(&format!("/chats/{sid}/messages"), uid).await.json();
    let (m1, m2) = (msgs[0]["id"].as_i64().unwrap(), msgs[1]["id"].as_i64().unwrap());
    let r = t.call("PATCH", &format!("/chats/{sid}/messages/{m2}"), Some(uid), Some(json!({"content": " 修正 "}))).await;
    assert_eq!(r.json()["content"], "修正");
    let r = t.call("PATCH", &format!("/chats/{sid}/messages/999999999"), Some(uid), Some(json!({"content": "a"}))).await;
    assert_eq!(r.json()["message"], "メッセージが見つかりません: 999999999");
    assert_eq!(t.call("DELETE", &format!("/chats/{sid}/messages/{m1}"), Some(uid), None).await.status, 204);
    assert_eq!(t.get(&format!("/chats/{sid}/messages"), uid).await.json().as_array().unwrap().len(), 0);
    assert_eq!(t.call("DELETE", "/chats/memory", Some(uid), None).await.status, 204);
    assert_eq!(t.get("/chats/memory", uid).await.json()["content"], "");
    let r = t.call("PATCH", "/chats/memory", Some(uid), Some(json!({"title": "a"}))).await;
    assert_eq!(r.json()["message"], "パラメータの型が正しくありません: sessionId");
    assert_eq!(t.call("DELETE", &format!("/chats/{sid}"), Some(uid), None).await.status, 204);
    assert_eq!(t.get(&format!("/chats/{sid}"), uid).await.json()["message"], format!("チャットが見つかりません: {sid}"));
}

#[tokio::test]
async fn chat_tool_fallback_and_sse_stream_with_image() {
    let t = app().await;
    let llm = fake_llm::start().await;
    let uid = t.new_user().await;
    // ツール非対応モデル: ツール付きは 400 → ツール無しで再試行して非対応をキャッシュ
    set_llm(&t, uid, "chat", &llm.base_url, "no-tools", json!({"supportsVision": true})).await;
    let sid = t.call("POST", "/chats", Some(uid), None).await.json()["id"].as_i64().unwrap();
    let r = post_multipart(&t, &format!("/chats/{sid}/messages"), uid, &[("content", None, b"hello")]).await;
    assert_eq!(r.json()["aiMessage"]["content"], "AIの回答です");
    let cached: Option<bool> = sqlx::query_scalar("SELECT supports_tools FROM user_llm_config WHERE user_id = $1").bind(uid).fetch_one(&t.db).await.unwrap();
    assert_eq!(cached, Some(false));

    // ストリーミング（画像つき）
    let png: &[u8] = b"\x89PNG\r\n\x1a\nimage-bytes";
    let r = post_multipart(&t, &format!("/chats/{sid}/messages/stream"), uid, &[("file", Some(("a.png", "image/png")), png)]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.headers["content-type"], "text/event-stream");
    let events: Vec<(String, serde_json::Value)> = r
        .text
        .split("\n\n")
        .filter(|b| !b.is_empty())
        .map(|b| {
            let mut lines = b.lines();
            let name = lines.next().unwrap().strip_prefix("event:").unwrap().to_string();
            let data = lines.next().unwrap().strip_prefix("data:").unwrap();
            (name, serde_json::from_str(data).unwrap())
        })
        .collect();
    let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["user", "reasoning", "chunk", "chunk", "done", "title", "related"], "{}", r.text);
    let user = &events[0].1;
    assert_eq!(user["content"], "");
    let image_url = user["imageUrl"].as_str().unwrap().to_string();
    assert!(image_url.starts_with("/api/images/") && image_url.ends_with(".png"));
    assert_eq!(events[1].1["text"], "考え中");
    assert_eq!(events[4].1["content"], "こんにちは");
    assert_eq!(events[5].1["title"], "食費の相談");
    // 最新メッセージの画像はマルチモーダルで送られる
    let stream_req = llm.fake.all().into_iter().find(|r| r["stream"] == json!(true)).unwrap();
    let last = stream_req["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["content"][0]["text"], "この画像について相談したいです。");
    assert!(last["content"][1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,"));

    // アップロード画像は /images/** で配信される
    let file = image_url.strip_prefix("/api").unwrap();
    let r = t.get(file, uid).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.headers["content-type"], "image/png");
    let r = t.get("/images/none.png", uid).await;
    assert_error(&r, 404, "Not Found", "リクエストされたリソースが見つかりません", "/images/none.png");

    // 存在しないセッション → SSE の error イベント（HTTP 200）
    let r = post_multipart(&t, "/chats/999999999/messages/stream", uid, &[("content", None, b"x")]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.text, "event:error\ndata:{\"message\":\"チャットが見つかりません: 999999999\"}\n\n");
}
