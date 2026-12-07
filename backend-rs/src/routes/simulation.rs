//! `/simulation`（Java: controller/SimulationController.java, service/SimulationService.java,
//! service/simulation/MonteCarloSimulationService.java）

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Datelike, NaiveDate};
use rand::Rng;
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;

use crate::app::AppState;
use crate::error::{AppError, AppResult};
use crate::extract::{QueryParams, UserId};
use crate::javafmt::{java_d2i, java_hashmap_order, java_round};
use crate::models::{Entry, FixedCost};
use crate::routes::entries::entries_of_user;
use crate::routes::goals::find_goal;
use crate::services::dates::{months_between, plus_months, YearMonth};
use crate::services::posting::FIXED_COST_COLS;

pub fn router() -> Router<AppState> {
    Router::new().route("/simulation", get(run))
}

const DEFAULT_AGE: i32 = 30;
const DEFAULT_INSURANCE_COVERAGE_RATE: f64 = 0.3;

/// Java の `Math.max` / `Math.min`（NaN を伝播する）
fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
fn jmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

/// 月次合計の平均と母標準偏差（HashMap<YearMonth, Double> の反復順で足す）。
fn monthly_stats(entries: &[Entry], kind: &str) -> (f64, f64) {
    let mut totals: Vec<(YearMonth, f64)> = Vec::new();
    for e in entries {
        if e.kind != kind || e.exclude_from_simulation {
            continue;
        }
        let ym = YearMonth::from_date(e.entry_date);
        let v = e.amount.to_f64().unwrap_or(0.0);
        match totals.iter_mut().find(|(m, _)| *m == ym) {
            Some((_, t)) => *t += v,
            None => totals.push((ym, v)),
        }
    }
    if totals.is_empty() {
        return (0.0, 0.0);
    }
    // YearMonth.hashCode() = year ^ (month << 27)
    let keyed = totals.into_iter().map(|(m, v)| ((m, v), m.year ^ ((m.month as i32) << 27))).collect();
    let vals: Vec<f64> = java_hashmap_order(keyed).into_iter().map(|(_, v)| v).collect();
    let mut mean = 0.0;
    for t in &vals {
        mean += t;
    }
    mean /= vals.len() as f64;
    let mut var = 0.0;
    for t in &vals {
        var += (t - mean).powi(2);
    }
    var /= vals.len() as f64;
    (mean, var.sqrt())
}

async fn run(State(st): State<AppState>, UserId(uid): UserId, q: QueryParams) -> AppResult<Json<SimulationResultDto>> {
    let age = q.opt_i32("age")?;
    let insurance = q.opt_f64("insuranceCoverageRate")?;
    let income = q.opt_f64("monthlyIncome")?;
    let variable = q.opt_f64("variableExpense")?;
    let savings = q.opt_f64("currentSavings")?;
    let illness = q.opt_f64("illnessRiskMultiplier")?;
    let seasonal = q.opt_f64("seasonalIntensity")?;
    let impulse = q.opt_f64("impulseIntensity")?;

    let goal = find_goal(&st.db, uid)
        .await?
        .ok_or_else(|| AppError::bad("貯蓄目標が未設定です。先に目標を登録してください。"))?;
    crate::routes::users::require_user(&st.db, uid, format!("ユーザーが見つかりません: {uid}")).await?;
    let today = crate::time::today();
    if goal.target_date <= today {
        return Err(AppError::bad("目標日は今日より後の日付を指定してください。"));
    }
    let entries = entries_of_user(&st.db, uid).await?;
    let (income_mean, _) = monthly_stats(&entries, "INCOME");
    let (expense_mean, expense_std) = monthly_stats(&entries, "EXPENSE");
    let fixed: f64 = sqlx::query_as::<_, FixedCost>(&format!(
        "SELECT {FIXED_COST_COLS} FROM fixed_cost WHERE user_id = $1 ORDER BY id ASC"
    ))
    .bind(uid)
    .fetch_all(&st.db)
    .await?
    .iter()
    .map(|f| f.amount.to_f64().unwrap_or(0.0))
    .sum();

    let input = SimulationInput {
        start: today,
        goal_date: goal.target_date,
        age: age.unwrap_or(DEFAULT_AGE),
        current_savings: savings.map(|v| jmax(0.0, v)).unwrap_or_else(|| goal.current_savings.to_f64().unwrap_or(0.0)),
        goal_amount: goal.target_amount.to_f64().unwrap_or(0.0),
        monthly_income: income.map(|v| jmax(0.0, v)).unwrap_or(income_mean),
        fixed_expense: fixed,
        variable_expense: variable.map(|v| jmax(0.0, v)).unwrap_or(expense_mean),
        expense_volatility: expense_std,
        insurance: insurance.map(|v| jmax(0.0, jmin(1.0, v))).unwrap_or(DEFAULT_INSURANCE_COVERAGE_RATE),
        illness_mult: illness.map(|v| jmax(0.0, v)).unwrap_or(1.0),
        seasonal_mult: seasonal.map(|v| jmax(0.0, v)).unwrap_or(1.0),
        impulse_mult: impulse.map(|v| jmax(0.0, v)).unwrap_or(1.0),
    };
    // CPU を使うのでブロッキングスレッドで回す
    let res = tokio::task::spawn_blocking(move || simulate(&input))
        .await
        .map_err(|e| AppError::internal(e.to_string()))??;
    Ok(Json(res))
}

// ---------------------------------------------------------------------------
// モンテカルロ本体
// ---------------------------------------------------------------------------

const SIMULATION_COUNT: usize = 2_000;
const SAVING_RATE_ADJ: f64 = 1.0;
const VARIANCE_ADJ: f64 = 1.0;
const IMPULSE_PROB: f64 = 0.15;
const IMPULSE_SIZE_ADJ: f64 = 1.0;
const ILLNESS_COST_ADJ: f64 = 1.0;
/// [年齢下限, 年齢上限, 年間発生率%, コスト下限, コスト上限]
const AGE_RISK: [[i64; 5]; 6] = [
    [20, 29, 4, 50_000, 300_000],
    [30, 39, 6, 80_000, 500_000],
    [40, 49, 10, 150_000, 1_000_000],
    [50, 59, 16, 250_000, 1_500_000],
    [60, 69, 24, 400_000, 2_500_000],
    [70, 99, 35, 600_000, 4_000_000],
];
const AGE_ANNUAL_PROB: [f64; 6] = [0.04, 0.06, 0.10, 0.16, 0.24, 0.35];

fn seasonal_rate(month: u32) -> f64 {
    match month {
        1 => 0.40,
        5 => 0.50,
        8 => 0.30,
        12 => 0.60,
        _ => 0.0,
    }
}
const SEASONAL_ANNUAL_SUM: f64 = 0.40 + 0.50 + 0.30 + 0.60;

pub struct SimulationInput {
    pub start: NaiveDate,
    pub goal_date: NaiveDate,
    pub age: i32,
    pub current_savings: f64,
    pub goal_amount: f64,
    pub monthly_income: f64,
    pub fixed_expense: f64,
    pub variable_expense: f64,
    pub expense_volatility: f64,
    pub insurance: f64,
    pub illness_mult: f64,
    pub seasonal_mult: f64,
    pub impulse_mult: f64,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SimulationResultDto {
    pub start_date: NaiveDate,
    pub goal_date: NaiveDate,
    pub total_months: i32,
    pub goal_amount: i64,
    pub current_savings: i64,
    pub monthly_income: i64,
    pub fixed_expense: i64,
    pub variable_expense: i64,
    pub monthly_surplus: i64,
    pub needed_monthly_savings: i64,
    pub achievement_rate: i64,
    pub labels: Vec<String>,
    pub snap_dates: Vec<NaiveDate>,
    pub p10: Vec<i64>,
    pub p25: Vec<i64>,
    pub p50: Vec<i64>,
    pub p75: Vec<i64>,
    pub p90: Vec<i64>,
    pub final_p10: i64,
    pub final_p50: i64,
    pub final_p90: i64,
    pub goal_achievement_dates: GoalAchievementDates,
}

#[derive(Serialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct GoalAchievementDates {
    pub achieving_rate: i64,
    pub achievable: bool,
    pub estimated_only: bool,
    pub earliest: Option<NaiveDate>,
    pub optimistic: Option<NaiveDate>,
    pub median: Option<NaiveDate>,
    pub median_months_ahead: Option<i32>,
}

fn risk_band(age: i32) -> usize {
    match age {
        a if a < 30 => 0,
        a if a < 40 => 1,
        a if a < 50 => 2,
        a if a < 60 => 3,
        a if a < 70 => 4,
        _ => 5,
    }
}

fn label(offset: i32, total: i32, d: NaiveDate) -> String {
    let ym = || format!("{:04}/{:02}", d.year(), d.month());
    if offset == 0 || total <= 6 {
        return ym();
    }
    if total <= 24 {
        return if offset % 2 == 0 { ym() } else { String::new() };
    }
    if d.month() == 1 { format!("{}年", d.year()) } else { String::new() }
}

pub fn simulate(inp: &SimulationInput) -> AppResult<SimulationResultDto> {
    let total = months_between(inp.start, inp.goal_date) as i32;
    if total <= 0 {
        return Err(AppError::bad("目標日は現在より後の日付を指定してください。"));
    }
    let vol = if inp.expense_volatility > 0.0 { inp.expense_volatility } else { inp.variable_expense * 0.35 };
    let seasonal_drag = inp.variable_expense * SEASONAL_ANNUAL_SUM / 12.0 * VARIANCE_ADJ * inp.seasonal_mult;
    let impulse_drag = 0.4 * IMPULSE_PROB * inp.impulse_mult * IMPULSE_SIZE_ADJ * inp.variable_expense;

    let interval = 1.max((total as f64 / 48.0).ceil() as i32);
    let mut offsets: Vec<i32> = (0..=total).step_by(interval as usize).collect();
    if *offsets.last().unwrap() != total {
        offsets.push(total);
    }
    let snaps = offsets.len();
    let calendar: Vec<u32> = (1..=total).map(|m| plus_months(inp.start, m as i64 - 1).month()).collect();

    let mut paths = vec![vec![0f64; snaps]; SIMULATION_COUNT];
    let mut hit = vec![-1i32; SIMULATION_COUNT];
    let mut achieved = 0usize;
    let mut rng = rand::thread_rng();
    for sim in 0..SIMULATION_COUNT {
        let mut balance = inp.current_savings;
        let mut reached = false;
        let mut si = 0;
        paths[sim][si] = balance;
        si += 1;
        for month in 1..=total {
            let age_at = java_d2i(inp.age as f64 + month as f64 / 12.0);
            let band = risk_band(age_at);
            let surplus = inp.monthly_income - inp.fixed_expense - inp.variable_expense;
            let planned = surplus * SAVING_RATE_ADJ;
            let noise = (rng.gen::<f64>() * 2.0 - 1.0) * vol * VARIANCE_ADJ;
            let impulse = if rng.gen::<f64>() < IMPULSE_PROB * inp.impulse_mult {
                -(rng.gen::<f64>() * inp.variable_expense * 0.8 * IMPULSE_SIZE_ADJ)
            } else {
                0.0
            };
            let rate = seasonal_rate(calendar[(month - 1) as usize]);
            let seasonal = if rate > 0.0 {
                inp.variable_expense * rate * (0.7 + rng.gen::<f64>() * 0.6) * VARIANCE_ADJ * inp.seasonal_mult
            } else {
                0.0
            };
            balance += planned + seasonal_drag + impulse_drag - noise + impulse - seasonal;
            if rng.gen::<f64>() < AGE_ANNUAL_PROB[band] / 12.0 * inp.illness_mult {
                let min = AGE_RISK[band][3] as f64;
                let max = AGE_RISK[band][4] as f64;
                let gross = (min + rng.gen::<f64>() * (max - min)) * ILLNESS_COST_ADJ;
                balance -= java_round(gross * (1.0 - inp.insurance)) as f64;
            }
            if balance < 0.0 {
                balance = 0.0;
            }
            if !reached && balance >= inp.goal_amount {
                reached = true;
                hit[sim] = month;
            }
            if si < snaps && month == offsets[si] {
                paths[sim][si] = balance;
                si += 1;
            }
        }
        while si < snaps {
            paths[sim][si] = balance;
            si += 1;
        }
        if reached {
            achieved += 1;
        }
    }

    // パーセンタイル
    let idx = [
        (SIMULATION_COUNT as f64 * 0.10) as usize,
        (SIMULATION_COUNT as f64 * 0.25) as usize,
        (SIMULATION_COUNT as f64 * 0.50) as usize,
        (SIMULATION_COUNT as f64 * 0.75) as usize,
        (SIMULATION_COUNT as f64 * 0.90) as usize,
    ];
    let mut pct = vec![vec![0f64; snaps]; 5];
    let mut col = vec![0f64; SIMULATION_COUNT];
    for s in 0..snaps {
        for (i, p) in paths.iter().enumerate() {
            col[i] = p[s];
        }
        col.sort_by(|a, b| a.total_cmp(b));
        for p in 0..5 {
            pct[p][s] = col[idx[p]];
        }
    }

    let effective = (inp.monthly_income - inp.fixed_expense - inp.variable_expense) * SAVING_RATE_ADJ;
    let dates = achievement_dates(
        &hit,
        inp.start,
        inp.goal_date,
        total,
        effective,
        java_round(inp.current_savings),
        java_round(inp.goal_amount),
    );

    let mut labels = Vec::with_capacity(snaps);
    let mut snap_dates = Vec::with_capacity(snaps);
    for &o in &offsets {
        let d = plus_months(inp.start, o as i64);
        snap_dates.push(d);
        labels.push(label(o, total, d));
    }
    let to_long = |v: &Vec<f64>| v.iter().map(|x| java_round(*x)).collect::<Vec<i64>>();
    Ok(SimulationResultDto {
        start_date: inp.start,
        goal_date: inp.goal_date,
        total_months: total,
        goal_amount: java_round(inp.goal_amount),
        current_savings: java_round(inp.current_savings),
        monthly_income: java_round(inp.monthly_income),
        fixed_expense: java_round(inp.fixed_expense),
        variable_expense: java_round(inp.variable_expense),
        monthly_surplus: java_round(inp.monthly_income - inp.fixed_expense - inp.variable_expense),
        needed_monthly_savings: java_round((inp.goal_amount - inp.current_savings) / total as f64),
        achievement_rate: java_round(achieved as f64 / SIMULATION_COUNT as f64 * 100.0),
        labels,
        snap_dates,
        p10: to_long(&pct[0]),
        p25: to_long(&pct[1]),
        p50: to_long(&pct[2]),
        p75: to_long(&pct[3]),
        p90: to_long(&pct[4]),
        final_p10: java_round(pct[0][snaps - 1]),
        final_p50: java_round(pct[2][snaps - 1]),
        final_p90: java_round(pct[4][snaps - 1]),
        goal_achievement_dates: dates,
    })
}

fn achievement_dates(
    hit: &[i32],
    start: NaiveDate,
    goal_date: NaiveDate,
    total: i32,
    effective: f64,
    current: i64,
    goal: i64,
) -> GoalAchievementDates {
    let mut months: Vec<i32> = hit.iter().copied().filter(|m| *m > 0).collect();
    months.sort_unstable();
    let n = months.len();
    if n == 0 {
        if effective <= 0.0 {
            return GoalAchievementDates { achieving_rate: 0, achievable: false, estimated_only: false, ..Default::default() };
        }
        let shortfall = goal - current;
        let extra = java_d2i((shortfall as f64 / effective).ceil());
        let est = plus_months(start, total as i64 + extra as i64);
        let after = months_between(goal_date, est);
        return GoalAchievementDates {
            achieving_rate: 0,
            achievable: true,
            estimated_only: true,
            earliest: Some(est),
            optimistic: Some(est),
            median: Some(est),
            median_months_ahead: Some((-after) as i32),
        };
    }
    let at = |f: f64| ((n as f64 * f) as usize).min(n - 1);
    let p10 = plus_months(start, months[at(0.10)] as i64);
    let p25 = plus_months(start, months[at(0.25)] as i64);
    let p50 = plus_months(start, months[at(0.50)] as i64);
    GoalAchievementDates {
        achieving_rate: java_round(n as f64 / SIMULATION_COUNT as f64 * 100.0),
        achievable: true,
        estimated_only: false,
        earliest: Some(p10),
        optimistic: Some(p25),
        median: Some(p50),
        median_months_ahead: Some(months_between(p50, goal_date) as i32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(income: f64) -> SimulationInput {
        SimulationInput {
            start: NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(),
            goal_date: NaiveDate::from_ymd_opt(2028, 12, 31).unwrap(),
            age: 30,
            current_savings: 100_000.0,
            goal_amount: 1_000_000.0,
            monthly_income: income,
            fixed_expense: 100_000.0,
            variable_expense: 80_000.0,
            expense_volatility: 0.0,
            insurance: 0.3,
            illness_mult: 1.0,
            seasonal_mult: 1.0,
            impulse_mult: 1.0,
        }
    }

    #[test]
    fn deterministic_parts() {
        let r = simulate(&input(300_000.0)).unwrap();
        assert_eq!(r.total_months, 24);
        assert_eq!(r.labels.len(), 25);
        assert_eq!(r.labels[0], "2026/12");
        assert_eq!(r.labels[1], "");
        assert_eq!(r.labels[2], "2027/02");
        assert_eq!(r.snap_dates[24], NaiveDate::from_ymd_opt(2028, 12, 7).unwrap());
        assert_eq!(r.monthly_surplus, 120_000);
        assert_eq!(r.needed_monthly_savings, 37_500);
        assert_eq!(r.p10[0], 100_000);
        assert!(r.achievement_rate > 50);
        assert!(r.goal_achievement_dates.achievable);
    }

    #[test]
    fn never_reaching_goal() {
        let r = simulate(&input(100_000.0)).unwrap();
        assert_eq!(r.achievement_rate, 0);
        let d = &r.goal_achievement_dates;
        assert!(!d.achievable && !d.estimated_only && d.median.is_none());
    }
}
