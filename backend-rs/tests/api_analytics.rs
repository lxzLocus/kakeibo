//! Analytics / Simulation / Evaluation / Admin の API テスト。

mod common;

use common::{app, assert_error, TestApp};
use serde_json::json;

async fn category(t: &TestApp, uid: i64, name: &str, kind: &str) -> i64 {
    t.call("POST", "/categories", Some(uid), Some(json!({"name": name, "type": kind}))).await.json()["categoryId"].as_i64().unwrap()
}

async fn entry(t: &TestApp, uid: i64, date: &str, amount: serde_json::Value, cat: i64, kind: &str, store: Option<i64>) {
    let r = t
        .call("POST", "/entries", Some(uid), Some(json!({"entryDate": date, "amount": amount, "categoryId": cat, "type": kind, "storeId": store})))
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
}

#[tokio::test]
async fn monthly_summary() {
    let t = app().await;
    let uid = t.new_user().await;
    let food = category(&t, uid, "食費", "EXPENSE").await;
    let rent = category(&t, uid, "家賃", "EXPENSE").await;
    let salary = category(&t, uid, "給与", "INCOME").await;
    let store = t.call("POST", "/stores", Some(uid), Some(json!({"name": "イオン"}))).await.json()["storeId"].as_i64().unwrap();
    entry(&t, uid, "2026-02-01", json!(300000), salary, "INCOME", None).await;
    entry(&t, uid, "2026-02-03", json!(1000), food, "EXPENSE", Some(store)).await;
    entry(&t, uid, "2026-02-03", json!("2000.5"), food, "EXPENSE", None).await;
    entry(&t, uid, "2026-02-27", json!(80000), rent, "EXPENSE", None).await;
    entry(&t, uid, "2026-03-01", json!(999), food, "EXPENSE", None).await;

    let r = t.get("/analytics/monthly?year=2026&month=2", uid).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let v = r.json();
    assert_eq!(v["month"], "2026-02");
    assert_eq!(v["transactionCount"], 4);
    assert!(r.text.contains("\"totalIncome\":300000.00"), "{}", r.text);
    assert!(r.text.contains("\"totalExpense\":83000.50"), "{}", r.text);
    assert!(r.text.contains("\"balance\":216999.50"), "{}", r.text);
    // 83000.50 / 28 = 2964.30… → 2964（scale 0）
    assert!(r.text.contains("\"dailyAverageExpense\":2964,"), "{}", r.text);
    assert_eq!(v["byCategory"][0]["name"], "家賃");
    assert_eq!(v["byCategory"][0]["percentage"], 96.4);
    assert_eq!(v["byCategory"][1]["transactionCount"], 2);
    assert_eq!(v["byStore"].as_array().unwrap().len(), 1);
    assert_eq!(v["byStore"][0]["name"], "イオン");
    assert_eq!(v["byStore"][0]["percentage"], 1.2);
    assert_eq!(v["dailyTrend"].as_array().unwrap().len(), 28);
    assert_eq!(v["dailyTrend"][2]["date"], "2026-02-03");
    assert!(r.text.contains("{\"date\":\"2026-02-03\",\"income\":0,\"expense\":3000.50}"), "{}", r.text);

    // 月が範囲外 → DateTimeException 相当（500）
    let r = t.get("/analytics/monthly?year=2026&month=13", uid).await;
    assert_eq!(r.status, 500);
    let r = t.get("/analytics/monthly?year=2026&month=2", 999_999_999).await;
    assert_error(&r, 400, "Bad Request", "User not found with id: 999999999", "/analytics/monthly");
}

#[tokio::test]
async fn query_param_errors() {
    let t = app().await;
    let uid = t.new_user().await;
    let r = t.get("/analytics/monthly?year=2026", uid).await;
    assert_error(&r, 400, "Bad Request", "必須パラメーターが不足しています: month", "/analytics/monthly");
    let r = t.get("/analytics/monthly?year=2026&month=x", uid).await;
    assert_error(&r, 400, "Bad Request", "パラメータの型が正しくありません: month", "/analytics/monthly");
    let r = t.call("DELETE", "/entries/abc", Some(uid), None).await;
    assert_error(&r, 400, "Bad Request", "パラメータの型が正しくありません: entryId", "/entries/abc");
    let r = t.get("/entries?since=2026-13-01", uid).await;
    assert_error(&r, 400, "Bad Request", "日付の形式が正しくありません。yyyy-MM-dd 形式で指定してください", "/entries");
}

#[tokio::test]
async fn trend_analyze_benchmark() {
    let t = app().await;
    let uid = t.new_user().await;
    let food = category(&t, uid, "食費", "EXPENSE").await;
    let fun = category(&t, uid, "趣味", "EXPENSE").await;
    let salary = category(&t, uid, "給与", "INCOME").await;
    for (m, f, h) in [("01", 30000, 5000), ("02", 30000, 5000), ("03", 60000, 1000)] {
        entry(&t, uid, &format!("2026-{m}-10"), json!(f), food, "EXPENSE", None).await;
        entry(&t, uid, &format!("2026-{m}-11"), json!(h), fun, "EXPENSE", None).await;
        entry(&t, uid, &format!("2026-{m}-25"), json!(250000), salary, "INCOME", None).await;
    }

    let r = t.get("/analytics/trend?year=2026&month=3&months=3", uid).await;
    let v = r.json();
    assert_eq!(v["months"], json!(["2026-01", "2026-02", "2026-03"]));
    assert!(r.text.contains("\"monthlyExpense\":[35000.00,35000.00,61000.00]"), "{}", r.text);
    assert_eq!(v["categories"][0]["name"], "食費");
    assert!(r.text.contains("\"total\":120000.00"), "{}", r.text);
    let r = t.get("/analytics/trend?year=2026&month=3&months=99", uid).await;
    assert_eq!(r.json()["months"].as_array().unwrap().len(), 24);

    let r = t.get("/analytics/analyze?year=2026&month=3", uid).await;
    let v = r.json();
    assert_eq!(v["monthsAnalyzed"], 2);
    assert_eq!(v["totalExpense"], 61000);
    assert_eq!(v["avgMonthlyExpense"], 35000);
    assert_eq!(v["medianMonthlyExpense"], 35000);
    assert_eq!(v["categories"][0]["name"], "食費");
    assert_eq!(v["categories"][0]["direction"], "up");
    assert_eq!(v["categories"][0]["diffPct"], 100.0);
    assert_eq!(v["categories"][1]["direction"], "down");
    assert_eq!(v["highlights"][0], "この月の支出は平均より +74%（高め）。");
    assert_eq!(v["highlights"][1], "食費 が平均より +100% 増えています。");
    assert_eq!(v["highlights"][2], "趣味 は平均より -80% 抑えられています。");

    let r = t.get("/analytics/analyze?year=2025&month=1", t.new_user().await).await;
    assert!(r.json()["totalVsAvgPct"].is_null());
    assert_eq!(r.json()["highlights"][0], "比較できる過去データがまだありません。数ヶ月記録すると平均・中央値との比較ができます。");

    let r = t.get("/analytics/benchmark?year=2026&month=3&ageGroup=30代&household=family", uid).await;
    let v = r.json();
    assert_eq!(v["household"], "FAMILY");
    assert_eq!(v["ageGroup"], "30代");
    assert_eq!(v["avgIncome3m"], 250000);
    assert_eq!(v["incomeBand"], "〜30万");
    assert_eq!(v["spendingRate"], 24.4);
    assert_eq!(v["byAge"][0]["category"], "食料");
    assert_eq!(v["byAge"][0]["amount"], 60000);
    assert_eq!(v["byAge"][0]["userPct"], 98.4);
    assert_eq!(v["byAge"].as_array().unwrap().len(), 10);
    let r = t.get("/analytics/benchmark?year=2026&month=3&ageGroup=10代", uid).await;
    let v = r.json();
    assert_eq!(v["household"], "SINGLE");
    assert!(v["ageGroup"].is_null());
    assert_eq!(v["byAge"], json!([]));
    assert_eq!(v["sourceNote"], "参考値（総務省 家計調査ベース・概算）");
}

#[tokio::test]
async fn simulation_runs() {
    let t = app().await;
    let uid = t.new_user().await;
    let r = t.get("/simulation", uid).await;
    assert_error(&r, 400, "Bad Request", "貯蓄目標が未設定です。先に目標を登録してください。", "/simulation");
    let goal_date = (chrono::Utc::now().date_naive() + chrono::Duration::days(800)).to_string();
    t.call("PUT", "/goals", Some(uid), Some(json!({"targetName": "車", "targetAmount": 2000000, "targetDate": goal_date, "currentSavings": 100000}))).await;
    let r = t.get("/simulation?monthlyIncome=300000&variableExpense=100000&age=45&insuranceCoverageRate=2", uid).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let v = r.json();
    assert_eq!(v["goalAmount"], 2000000);
    assert_eq!(v["currentSavings"], 100000);
    assert_eq!(v["monthlyIncome"], 300000);
    assert_eq!(v["fixedExpense"], 0);
    assert_eq!(v["monthlySurplus"], 200000);
    let months = v["totalMonths"].as_i64().unwrap();
    assert!((25..=27).contains(&months));
    assert_eq!(v["labels"].as_array().unwrap().len() as i64, months + 1);
    assert_eq!(v["p50"][0], 100000);
    assert!(v["achievementRate"].as_i64().unwrap() > 50);
    assert_eq!(v["goalAchievementDates"]["achievable"], true);
    let r = t.get("/simulation?age=abc", uid).await;
    assert_error(&r, 400, "Bad Request", "パラメータの型が正しくありません: age", "/simulation");
}

#[tokio::test]
async fn evaluation_and_admin() {
    let t = app().await;
    let uid = t.new_user().await;
    let r = t.get("/evaluation", uid).await;
    assert_eq!(r.json(), json!({"frequency": "OFF", "lastRunAt": null, "summary": null}));
    let r = t.call("PUT", "/evaluation/frequency?frequency=%20weekly%20", Some(uid), None).await;
    assert_eq!(r.json()["frequency"], "WEEKLY");
    let r = t.call("PUT", "/evaluation/frequency?frequency=hourly", Some(uid), None).await;
    assert_eq!(r.json()["message"], "頻度は OFF / DAILY / WEEKLY / MONTHLY で指定してください。");
    let r = t.call("PUT", "/evaluation/frequency", Some(uid), None).await;
    assert_eq!(r.json()["message"], "必須パラメーターが不足しています: frequency");
    let r = t.call("POST", "/evaluation/run", Some(uid), None).await;
    let v = r.json();
    assert!(v["lastRunAt"].as_str().unwrap().contains('T'));
    assert_eq!(v["summary"], "比較できる過去データがまだありません。数ヶ月記録すると平均・中央値との比較ができます。");
    let json: String = sqlx::query_scalar("SELECT result_json FROM user_evaluation WHERE user_id = $1").bind(uid).fetch_one(&t.db).await.unwrap();
    assert!(json.starts_with("{\"month\":"), "{json}");

    // バッチ: 期限が来ていれば実行される
    sqlx::query("UPDATE user_evaluation SET last_run_at = last_run_at - interval '8 days', result_json = NULL WHERE user_id = $1")
        .bind(uid)
        .execute(&t.db)
        .await
        .unwrap();
    kakeibo::services::evaluation::run_due_batches(&t.db).await.unwrap();
    let json: Option<String> = sqlx::query_scalar("SELECT result_json FROM user_evaluation WHERE user_id = $1").bind(uid).fetch_one(&t.db).await.unwrap();
    assert!(json.is_some());

    let r = t.get("/admin/overview", uid).await;
    assert_eq!(r.status, 200, "{}", r.text);
    let v = r.json();
    assert_eq!(v["version"], "0.1.0");
    assert_eq!(v["counts"]["entries"], 0);
    assert_eq!(v["llm"][0], json!({"purpose": "CHAT", "configured": false, "model": null, "baseUrl": null, "supportsVision": false, "supportsTools": null, "directOcr": false}));
    assert_eq!(v["memory"], json!({"present": false, "length": 0, "updatedAt": null}));
    assert_eq!(v["evaluation"]["frequency"], "WEEKLY");
    assert_eq!(v["automation"]["cardSettlementTransfers"], 0);
    assert_eq!(v["pools"], json!([]));
    let r = t.get("/admin/overview", 999_999_999).await;
    assert_eq!(r.json()["message"], "User not found with id: 999999999");
}
