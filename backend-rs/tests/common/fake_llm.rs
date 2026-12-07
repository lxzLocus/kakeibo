//! テスト用の OpenAI 互換サーバー（/v1/chat/completions）。
//! リクエスト内容に応じて決まった応答を返し、受け取ったリクエストを記録する。

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

#[derive(Clone, Default)]
pub struct FakeLlm {
    pub requests: Arc<Mutex<Vec<Value>>>,
}

pub struct Running {
    pub base_url: String,
    pub fake: FakeLlm,
}

fn completion(content: Value) -> Value {
    json!({ "choices": [{ "message": { "role": "assistant", "content": content } }] })
}

fn all_text(v: &Value) -> String {
    v["messages"].to_string()
}

async fn handle(State(f): State<FakeLlm>, Json(body): Json<Value>) -> Response {
    f.requests.lock().unwrap().push(body.clone());
    let model = body["model"].as_str().unwrap_or("").to_string();
    let text = all_text(&body);
    if model == "broken" {
        return (StatusCode::UNAUTHORIZED, "{\"error\":{\"message\":\"invalid api key\"}}").into_response();
    }
    if model == "html" {
        return (StatusCode::OK, "<html><body>not api</body></html>").into_response();
    }
    if body.get("tools").is_some() {
        if model == "no-tools" {
            return (StatusCode::BAD_REQUEST, "{\"error\":\"tools not supported\"}").into_response();
        }
        // 1 回目はツール要求、ツール結果を受け取ったら最終回答
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        if let Some(tool_msg) = msgs.iter().rev().find(|m| m["role"] == "tool") {
            let r = format!("ツールの結果: {}", tool_msg["content"].as_str().unwrap_or(""));
            return Json(completion(json!(r))).into_response();
        }
        return Json(json!({
            "choices": [{ "message": {
                "role": "assistant", "content": null,
                "tool_calls": [{ "id": "call_1", "type": "function",
                    "function": { "name": "get_month_summary", "arguments": "{\"year\":2026,\"month\":\"5\"}" } }]
            } }]
        }))
        .into_response();
    }
    if body["stream"] == json!(true) {
        let events = [
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"考え中\"}}]}\n\n",
            ": keep-alive\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"こんに\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ちは\"}}]}\n\n",
            "data: [DONE]\n\n",
        ];
        let stream = futures_util::stream::iter(events.into_iter().map(|e| Ok::<_, std::convert::Infallible>(e.to_string())));
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    let reply = if text.contains("タイトルだけ") {
        json!("「食費の相談」")
    } else if text.contains("質問(") {
        json!("1. 外食費を減らすには？\n2. 予算の立て方は\n3) 「貯金のコツ」\n4. 余分")
    } else if text.contains("ユーザーメモリ") {
        json!("- 一人暮らし\n- 外食が多い")
    } else if text.contains("レシート") {
        json!("```json\n{\"entryDate\":\"2026-05-01\",\"totalAmount\":\"1280\",\"storeName\":\"イオン\",\"suggestedCategoryName\":\"食費\",\"items\":[{\"name\":\"牛乳\",\"price\":198},{\"name\":\"パン\",\"price\":1082.0}]}\n```")
    } else if text.contains("JSON配列") {
        json!("推定です:\n[{\"quantity\":\"1L\",\"price\":\"220円\"},{\"quantity\":\"12ロール\",\"price\":598.0}]")
    } else if text.contains("JSONオブジェクトのみ") && text.contains("商品名") {
        json!("{\"quantity\":\"6個\",\"price\":250}")
    } else if text.contains("レシート") {
        json!("```json\n{\"entryDate\":\"2026-05-01\",\"totalAmount\":\"1280\",\"storeName\":\"イオン\",\"suggestedCategoryName\":\"食費\",\"items\":[{\"name\":\"牛乳\",\"price\":198},{\"name\":\"パン\",\"price\":1082.0}]}\n```")
    } else if text.contains("要約") {
        json!("要約: 食費の相談")
    } else {
        json!("AIの回答です")
    };
    Json(completion(reply)).into_response()
}

pub async fn start() -> Running {
    let fake = FakeLlm::default();
    let app = Router::new().route("/v1/chat/completions", post(handle)).with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Running { base_url: format!("http://{addr}"), fake }
}

impl FakeLlm {
    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    pub fn last(&self) -> Value {
        self.requests.lock().unwrap().last().cloned().unwrap_or(Value::Null)
    }
    pub fn all(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}
