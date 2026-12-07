//! `/analytics`（Java: controller/AnalyticsController.java, service/impl/AnalyticsServiceImpl.java,
//! service/benchmark/HouseholdBenchmarkData.java）

use std::collections::HashMap;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::NaiveDate;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::Serialize;
use sqlx::PgPool;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{QueryParams, UserId};
use crate::javafmt::{format_fixed, java_hashmap_order, java_long_hash, java_round, java_string_hash};
use crate::models::Entry;
use crate::routes::entries::{entries_between, entries_of_user};
use crate::routes::users::require_user;
use crate::services::benchmark;
use crate::services::dates::YearMonth;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/analytics/monthly", get(monthly))
        .route("/analytics/trend", get(trend))
        .route("/analytics/analyze", get(analyze))
        .route("/analytics/benchmark", get(benchmark_handler))
}

fn user_not_found(uid: i64) -> String {
    format!("User not found with id: {uid}")
}

/// `YearMonth.of` が失敗すると Java は DateTimeException → 500。
fn year_month(year: i32, month: i32) -> AppResult<YearMonth> {
    YearMonth::of(year, month)
        .ok_or_else(|| AppError::internal(format!("Invalid value for MonthOfYear (valid values 1 - 12): {month}")))
}

fn month_label(year: i32, month: i32) -> String {
    // String.format("%d-%02d", year, month)
    if month < 0 {
        format!("{year}--{:01}", -month)
    } else {
        format!("{year}-{month:02}")
    }
}

async fn names(db: &PgPool, table: &str, ids: &[i64]) -> AppResult<HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(sqlx::query_as::<_, (i64, String)>(&format!("SELECT id, name FROM {table} WHERE id = ANY($1)"))
        .bind(ids)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect())
}

async fn category_names(db: &PgPool, entries: &[Entry]) -> AppResult<HashMap<i64, String>> {
    let mut ids: Vec<i64> = entries.iter().map(|e| e.category_id).collect();
    ids.sort_unstable();
    ids.dedup();
    names(db, "category", &ids).await
}

fn sum<'a>(it: impl Iterator<Item = &'a Decimal>) -> Decimal {
    it.fold(Decimal::ZERO, |a, b| a + b)
}

fn pct_of(amount: Decimal, total: Decimal) -> f64 {
    if total > Decimal::ZERO {
        (amount * Decimal::from(100) / total)
            .round_dp_with_strategy(1, RoundingStrategy::MidpointAwayFromZero)
            .to_f64()
            .unwrap_or(0.0)
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// /analytics/monthly
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsResponseDto {
    pub month: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    pub total_income: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    pub total_expense: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    pub balance: Decimal,
    pub transaction_count: i32,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    pub daily_average_expense: Decimal,
    pub by_category: Vec<CategorySummary>,
    pub by_store: Vec<StoreSummary>,
    pub daily_trend: Vec<DailySummary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategorySummary {
    pub category_id: i64,
    pub name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    pub amount: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_f64")]
    pub percentage: f64,
    pub transaction_count: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreSummary {
    store_id: i64,
    name: String,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    amount: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_f64")]
    percentage: f64,
    transaction_count: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailySummary {
    date: NaiveDate,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    income: Decimal,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    expense: Decimal,
}

/// `Collectors.groupingBy(key)`（HashMap<Long, List>）の反復順でグループを返す。
fn group_by_long<'a>(entries: impl Iterator<Item = &'a Entry>, key: impl Fn(&Entry) -> i64) -> Vec<(i64, Vec<&'a Entry>)> {
    let mut groups: Vec<(i64, Vec<&Entry>)> = Vec::new();
    for e in entries {
        let k = key(e);
        match groups.iter_mut().find(|(kk, _)| *kk == k) {
            Some((_, v)) => v.push(e),
            None => groups.push((k, vec![e])),
        }
    }
    let keyed: Vec<((i64, Vec<&Entry>), i32)> = groups.into_iter().map(|g| {
        let h = java_long_hash(g.0);
        (g, h)
    }).collect();
    java_hashmap_order(keyed)
}

async fn monthly(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<AnalyticsResponseDto>> {
    let year = q.req_i32("year")?;
    let month = q.req_i32("month")?;
    Ok(Json(monthly_summary(&st.db, uid, year, month).await?))
}

/// `AnalyticsService.getMonthlySummary`（チャットからも使う）
pub async fn monthly_summary(db: &PgPool, uid: i64, year: i32, month: i32) -> AppResult<AnalyticsResponseDto> {
    require_user(db, uid, user_not_found(uid)).await?;
    let ym = year_month(year, month)?;
    let start = ym.at_day(1);
    let end = ym.at_end_of_month();
    let days = ym.length_of_month();
    let entries = entries_between(db, uid, start, end).await?;
    let cats = category_names(db, &entries).await?;
    let mut store_ids: Vec<i64> = entries.iter().filter_map(|e| e.store_id).collect();
    store_ids.sort_unstable();
    store_ids.dedup();
    let stores = names(db, "store", &store_ids).await?;

    let total_income = sum(entries.iter().filter(|e| e.kind == "INCOME").map(|e| &e.amount));
    let total_expense = sum(entries.iter().filter(|e| e.kind == "EXPENSE").map(|e| &e.amount));
    let balance = total_income - total_expense;
    let daily_avg = if total_expense > Decimal::ZERO {
        let mut d = (total_expense / Decimal::from(days)).round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
        d.rescale(0);
        d
    } else {
        Decimal::ZERO
    };

    let mut by_category: Vec<CategorySummary> = group_by_long(entries.iter().filter(|e| e.kind == "EXPENSE"), |e| e.category_id)
        .into_iter()
        .map(|(cid, es)| {
            let amount = sum(es.iter().map(|e| &e.amount));
            CategorySummary {
                category_id: cid,
                name: cats.get(&cid).cloned().unwrap_or_default(),
                amount,
                percentage: pct_of(amount, total_expense),
                transaction_count: es.len() as i32,
            }
        })
        .collect();
    by_category.sort_by(|a, b| b.amount.cmp(&a.amount));

    let mut by_store: Vec<StoreSummary> = group_by_long(
        entries.iter().filter(|e| e.kind == "EXPENSE" && e.store_id.is_some()),
        |e| e.store_id.unwrap(),
    )
    .into_iter()
    .map(|(sid, es)| {
        let amount = sum(es.iter().map(|e| &e.amount));
        StoreSummary {
            store_id: sid,
            name: stores.get(&sid).cloned().unwrap_or_default(),
            amount,
            percentage: pct_of(amount, total_expense),
            transaction_count: es.len() as i32,
        }
    })
    .collect();
    by_store.sort_by(|a, b| b.amount.cmp(&a.amount));

    let mut daily = Vec::with_capacity(days as usize);
    let mut cur = start;
    while cur <= end {
        let day: Vec<&Entry> = entries.iter().filter(|e| e.entry_date == cur).collect();
        daily.push(DailySummary {
            date: cur,
            income: sum(day.iter().filter(|e| e.kind == "INCOME").map(|e| &e.amount)),
            expense: sum(day.iter().filter(|e| e.kind == "EXPENSE").map(|e| &e.amount)),
        });
        cur = cur.succ_opt().unwrap();
    }

    Ok(AnalyticsResponseDto {
        month: month_label(year, month),
        total_income,
        total_expense,
        balance,
        transaction_count: entries.len() as i32,
        daily_average_expense: daily_avg,
        by_category,
        by_store,
        daily_trend: daily,
    })
}

// ---------------------------------------------------------------------------
// /analytics/trend
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrendResponseDto {
    months: Vec<String>,
    #[serde(serialize_with = "crate::javafmt::ser_dec_vec")]
    monthly_income: Vec<Decimal>,
    #[serde(serialize_with = "crate::javafmt::ser_dec_vec")]
    monthly_expense: Vec<Decimal>,
    #[serde(serialize_with = "crate::javafmt::ser_dec_vec")]
    monthly_balance: Vec<Decimal>,
    categories: Vec<CategoryTrend>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CategoryTrend {
    category_id: i64,
    name: Option<String>,
    #[serde(serialize_with = "crate::javafmt::ser_dec_vec")]
    monthly: Vec<Decimal>,
    #[serde(serialize_with = "crate::javafmt::ser_dec")]
    total: Decimal,
}

async fn trend(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<TrendResponseDto>> {
    let year = q.req_i32("year")?;
    let month = q.req_i32("month")?;
    let months = q.i32_or("months", 6)?;
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let span = months.clamp(1, 24) as usize;
    let anchor = year_month(year, month)?;
    let first = anchor.minus_months(span as i64 - 1);
    let entries = entries_between(&st.db, uid, first.at_day(1), anchor.at_end_of_month()).await?;
    let cats = category_names(&st.db, &entries).await?;

    let labels: Vec<String> = (0..span).map(|i| first.plus_months(i as i64).label()).collect();
    let mut income = vec![Decimal::ZERO; span];
    let mut expense = vec![Decimal::ZERO; span];
    // 挿入順の (categoryId, 月次配列)
    let mut cat_monthly: Vec<(i64, Vec<Decimal>)> = Vec::new();
    for e in &entries {
        let ym = YearMonth::from_date(e.entry_date);
        let Some(i) = (0..span).find(|&i| first.plus_months(i as i64) == ym) else { continue };
        if e.kind == "INCOME" {
            income[i] += e.amount;
        } else if e.kind == "EXPENSE" {
            expense[i] += e.amount;
            let pos = match cat_monthly.iter().position(|(c, _)| *c == e.category_id) {
                Some(p) => p,
                None => {
                    cat_monthly.push((e.category_id, vec![Decimal::ZERO; span]));
                    cat_monthly.len() - 1
                }
            };
            cat_monthly[pos].1[i] += e.amount;
        }
    }
    let balance: Vec<Decimal> = (0..span).map(|i| income[i] - expense[i]).collect();
    let keyed = cat_monthly.into_iter().map(|c| {
        let h = java_long_hash(c.0);
        (c, h)
    }).collect();
    let mut categories: Vec<CategoryTrend> = java_hashmap_order(keyed)
        .into_iter()
        .map(|(cid, monthly)| {
            let total = sum(monthly.iter());
            CategoryTrend { category_id: cid, name: cats.get(&cid).cloned(), monthly, total }
        })
        .collect();
    categories.sort_by(|a, b| b.total.cmp(&a.total));
    Ok(Json(TrendResponseDto {
        months: labels,
        monthly_income: income,
        monthly_expense: expense,
        monthly_balance: balance,
        categories,
    }))
}

// ---------------------------------------------------------------------------
// /analytics/analyze
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisResponseDto {
    pub month: String,
    pub months_analyzed: i32,
    pub total_expense: i64,
    pub avg_monthly_expense: i64,
    pub median_monthly_expense: i64,
    #[serde(serialize_with = "crate::javafmt::ser_opt_f64")]
    pub total_vs_avg_pct: Option<f64>,
    pub categories: Vec<CategoryComparison>,
    pub highlights: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryComparison {
    pub name: String,
    pub amount: i64,
    pub avg_amount: i64,
    #[serde(serialize_with = "crate::javafmt::ser_opt_f64")]
    pub diff_pct: Option<f64>,
    pub direction: &'static str,
}

/// `BigDecimal.longValue()`（小数部切り捨て）
fn long_value(d: &Decimal) -> i64 {
    d.trunc().to_i64().unwrap_or(0)
}

fn avg_round(v: &[i64]) -> i64 {
    if v.is_empty() {
        0
    } else {
        java_round(v.iter().map(|x| *x as f64).sum::<f64>() / v.len() as f64)
    }
}

async fn analyze(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<AnalysisResponseDto>> {
    let year = q.req_i32("year")?;
    let month = q.req_i32("month")?;
    Ok(Json(analyze_for(&st.db, uid, year, month).await?))
}

/// `AnalyticsService.analyze`（評価バッチからも使う）
pub async fn analyze_for(db: &PgPool, uid: i64, year: i32, month: i32) -> AppResult<AnalysisResponseDto> {
    require_user(db, uid, user_not_found(uid)).await?;
    let target = year_month(year, month)?;
    let all = entries_of_user(db, uid).await?;
    let cats = category_names(db, &all).await?;

    let mut monthly_expense: Vec<(YearMonth, i64)> = Vec::new();
    // 月 → (カテゴリ名 → 金額)（いずれも挿入順）
    let mut monthly_cat: Vec<(YearMonth, Vec<(String, i64)>)> = Vec::new();
    for e in &all {
        if e.kind != "EXPENSE" {
            continue;
        }
        let ym = YearMonth::from_date(e.entry_date);
        let amt = long_value(&e.amount);
        match monthly_expense.iter_mut().find(|(m, _)| *m == ym) {
            Some((_, v)) => *v += amt,
            None => monthly_expense.push((ym, amt)),
        }
        let cat = cats.get(&e.category_id).cloned().unwrap_or_else(|| "その他".into());
        let pos = match monthly_cat.iter().position(|(m, _)| *m == ym) {
            Some(p) => p,
            None => {
                monthly_cat.push((ym, Vec::new()));
                monthly_cat.len() - 1
            }
        };
        let m = &mut monthly_cat[pos].1;
        match m.iter_mut().find(|(c, _)| *c == cat) {
            Some((_, v)) => *v += amt,
            None => m.push((cat, amt)),
        }
    }
    let target_total = monthly_expense.iter().find(|(m, _)| *m == target).map(|(_, v)| *v).unwrap_or(0);
    let mut baseline: Vec<i64> = monthly_expense.iter().filter(|(m, _)| *m != target).map(|(_, v)| *v).collect();
    baseline.sort_unstable();
    let n = baseline.len();
    let avg = if n > 0 { avg_round(&baseline) } else { 0 };
    let median = if n > 0 { baseline[n / 2] } else { 0 };
    let total_vs_avg = if n > 0 && avg > 0 { Some((target_total - avg) as f64 * 100.0 / avg as f64) } else { None };

    let mut cat_history: HashMap<String, Vec<i64>> = HashMap::new();
    for (m, cs) in &monthly_cat {
        if *m == target {
            continue;
        }
        for (c, v) in cs {
            cat_history.entry(c.clone()).or_default().push(*v);
        }
    }
    let target_cats: Vec<(String, i64)> = monthly_cat.iter().find(|(m, _)| *m == target).map(|(_, c)| c.clone()).unwrap_or_default();
    let keyed = target_cats.into_iter().map(|c| {
        let h = java_string_hash(&c.0);
        (c, h)
    }).collect();
    let mut categories: Vec<CategoryComparison> = java_hashmap_order(keyed)
        .into_iter()
        .map(|(name, amt)| {
            let hist = cat_history.get(&name).cloned().unwrap_or_default();
            let cat_avg = avg_round(&hist);
            let diff = if cat_avg > 0 { Some((amt - cat_avg) as f64 * 100.0 / cat_avg as f64) } else { None };
            let dir = if hist.is_empty() {
                "new"
            } else {
                match diff {
                    None => "flat",
                    Some(d) if d > 10.0 => "up",
                    Some(d) if d < -10.0 => "down",
                    _ => "flat",
                }
            };
            CategoryComparison { name, amount: amt, avg_amount: cat_avg, diff_pct: diff, direction: dir }
        })
        .collect();
    categories.sort_by(|a, b| b.amount.cmp(&a.amount));

    let mut highlights = Vec::new();
    if n == 0 {
        highlights.push("比較できる過去データがまだありません。数ヶ月記録すると平均・中央値との比較ができます。".to_string());
    } else {
        if let Some(p) = total_vs_avg {
            let w = if p >= 5.0 {
                "高め"
            } else if p <= -5.0 {
                "低め（抑えられています）"
            } else {
                "平均並み"
            };
            highlights.push(format!("この月の支出は平均より {}%（{}）。", format_fixed(p, 0, true), w));
        }
        let mut ups: Vec<&CategoryComparison> = categories.iter().filter(|c| c.direction == "up" && c.diff_pct.is_some()).collect();
        ups.sort_by(|a, b| b.diff_pct.unwrap().total_cmp(&a.diff_pct.unwrap()));
        for c in ups.into_iter().take(2) {
            highlights.push(format!("{} が平均より {}% 増えています。", c.name, format_fixed(c.diff_pct.unwrap(), 0, true)));
        }
        let mut downs: Vec<&CategoryComparison> =
            categories.iter().filter(|c| c.direction == "down" && c.diff_pct.is_some()).collect();
        downs.sort_by(|a, b| a.diff_pct.unwrap().total_cmp(&b.diff_pct.unwrap()));
        for c in downs.into_iter().take(2) {
            highlights.push(format!("{} は平均より {}% 抑えられています。", c.name, format_fixed(c.diff_pct.unwrap(), 0, true)));
        }
    }
    Ok(AnalysisResponseDto {
        month: month_label(year, month),
        months_analyzed: n as i32,
        total_expense: target_total,
        avg_monthly_expense: avg,
        median_monthly_expense: median,
        total_vs_avg_pct: total_vs_avg,
        categories,
        highlights,
    })
}

// ---------------------------------------------------------------------------
// /analytics/benchmark
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BenchmarkResponseDto {
    month: String,
    household: &'static str,
    age_group: Option<String>,
    total_expense: i64,
    avg_income3m: Option<i64>,
    #[serde(serialize_with = "crate::javafmt::ser_opt_f64")]
    spending_rate: Option<f64>,
    income_band: Option<&'static str>,
    source_note: &'static str,
    by_age: Vec<BenchmarkItem>,
    by_income: Vec<BenchmarkItem>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BenchmarkItem {
    category: &'static str,
    amount: i64,
    #[serde(serialize_with = "crate::javafmt::ser_f64")]
    user_pct: f64,
    #[serde(serialize_with = "crate::javafmt::ser_f64")]
    avg_pct: f64,
    #[serde(serialize_with = "crate::javafmt::ser_f64")]
    diff_pct: f64,
}

fn round1(x: f64) -> f64 {
    java_round(x * 10.0) as f64 / 10.0
}

fn build_comparison(cat_amount: &[i64; 10], total: i64, refs: Option<&[f64; 10]>) -> Vec<BenchmarkItem> {
    let Some(refs) = refs else { return vec![] };
    if total <= 0 {
        return vec![];
    }
    let ref_sum: f64 = refs.iter().sum();
    if ref_sum <= 0.0 {
        return vec![];
    }
    let mut items: Vec<BenchmarkItem> = benchmark::CATEGORIES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let user = cat_amount[i] as f64 * 100.0 / total as f64;
            let avg = refs[i] * 100.0 / ref_sum;
            BenchmarkItem {
                category: name,
                amount: cat_amount[i],
                user_pct: round1(user),
                avg_pct: round1(avg),
                diff_pct: round1(user - avg),
            }
        })
        .collect();
    items.sort_by(|a, b| b.amount.cmp(&a.amount));
    items
}

async fn benchmark_handler(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<BenchmarkResponseDto>> {
    let year = q.req_i32("year")?;
    let month = q.req_i32("month")?;
    let age_group = q.opt_str("ageGroup");
    let household = q.opt_str("household");
    require_user(&st.db, uid, user_not_found(uid)).await?;
    let hh = benchmark::normalize_household(household.as_deref());
    let age = age_group.filter(|a| benchmark::AGE_GROUPS.contains(&a.as_str()));
    let target = year_month(year, month)?;
    let all = entries_of_user(&st.db, uid).await?;
    let cats = category_names(&st.db, &all).await?;

    let mut cat_amount = [0i64; 10];
    let mut total = 0i64;
    let mut income3m = 0i64;
    let income_from = target.minus_months(2);
    for e in &all {
        let ym = YearMonth::from_date(e.entry_date);
        let amt = long_value(&e.amount);
        if e.kind == "EXPENSE" && ym == target {
            let idx = benchmark::category_index(cats.get(&e.category_id).map(|s| s.as_str()));
            cat_amount[idx] += amt;
            total += amt;
        } else if e.kind == "INCOME" && ym >= income_from && ym <= target {
            income3m += amt;
        }
    }
    let avg_income = if income3m > 0 { Some(java_round(income3m as f64 / 3.0)) } else { None };
    let spending_rate = match avg_income {
        Some(a) if a > 0 => Some(java_round(total as f64 * 1000.0 / a as f64) as f64 / 10.0),
        _ => None,
    };
    let band = avg_income.map(|a| benchmark::income_band_label(hh, a));
    let by_age = build_comparison(&cat_amount, total, age.as_deref().and_then(|a| benchmark::by_age(hh, a)));
    let by_income = build_comparison(&cat_amount, total, band.and_then(|b| benchmark::by_income(hh, b)));
    Ok(Json(BenchmarkResponseDto {
        month: month_label(year, month),
        household: hh,
        age_group: age,
        total_expense: total,
        avg_income3m: avg_income,
        spending_rate,
        income_band: band,
        source_note: benchmark::SOURCE_NOTE,
        by_age,
        by_income,
    }))
}
