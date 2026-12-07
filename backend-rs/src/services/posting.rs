//! 固定費の毎月自動記帳（Java: service/FixedCostPostingService.java）。
//!
//! - 冪等: entry.fixed_cost_id + その月の範囲で既存チェック
//! - 追いつき: 固定費の作成月から当月まで未記帳の月を埋める
//! - 未来日は作らない
//! - exclude_from_simulation=true で作る

use sqlx::{Postgres, Transaction};

use crate::error::{AppError, AppResult};
use crate::models::FixedCost;
use crate::routes::categories::{find_by_user_and_name, insert_category, CATEGORY_COLS};
use crate::services::dates::YearMonth;

const DEFAULT_CATEGORY: &str = "固定費";

pub const FIXED_COST_COLS: &str =
    "id, user_id, name, amount, payment_day, auto_post, category_id, payment_pool_id, created_at, updated_at";

/// その月の記帳日。支払日未指定は月初、末日超えは末日に丸める。
fn posting_date(ym: YearMonth, payment_day: Option<i32>) -> chrono::NaiveDate {
    let day = match payment_day {
        None => 1,
        Some(d) => (d.max(1) as u32).min(ym.length_of_month()),
    };
    ym.at_day(day)
}

async fn resolve_category(tx: &mut Transaction<'_, Postgres>, user_id: i64, fc: &FixedCost) -> AppResult<i64> {
    if let Some(cid) = fc.category_id {
        let c: Option<(i64, i64)> = sqlx::query_as(&format!(
            "SELECT id, user_id FROM category WHERE id = $1 /* {CATEGORY_COLS} */"
        ))
        .bind(cid)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((id, owner)) = c {
            if owner == user_id {
                return Ok(id);
            }
        }
    }
    if let Some(c) = find_by_user_and_name(&mut **tx, user_id, DEFAULT_CATEGORY).await? {
        return Ok(c.id);
    }
    Ok(insert_category(&mut **tx, user_id, DEFAULT_CATEGORY, "EXPENSE", None, 0).await?.id)
}

/// 自動記帳が有効な固定費の未記帳ぶんを作成し、作成件数を返す（トランザクション内で呼ぶ）。
pub async fn apply_in_tx(tx: &mut Transaction<'_, Postgres>, user_id: i64) -> AppResult<i32> {
    let exists: bool = sqlx::query_scalar(r#"SELECT EXISTS(SELECT 1 FROM "user" WHERE id = $1)"#)
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;
    if !exists {
        return Err(AppError::bad(format!("User not found with id: {user_id}")));
    }
    let fixed_costs = sqlx::query_as::<_, FixedCost>(&format!(
        "SELECT {FIXED_COST_COLS} FROM fixed_cost WHERE user_id = $1 ORDER BY id ASC"
    ))
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await?;
    let today = crate::time::today();
    let current = YearMonth::from_date(today);
    let mut created = 0;
    for fc in fixed_costs {
        if !fc.auto_post || fc.amount <= rust_decimal::Decimal::ZERO {
            continue;
        }
        let category_id = resolve_category(tx, user_id, &fc).await?;
        let start = YearMonth::from_date(fc.created_at.date());
        if start > current {
            continue;
        }
        let mut ym = start;
        while ym <= current {
            let post_date = posting_date(ym, fc.payment_day);
            if post_date <= today {
                let posted: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM entry WHERE fixed_cost_id = $1 AND entry_date BETWEEN $2 AND $3)",
                )
                .bind(fc.id)
                .bind(ym.at_day(1))
                .bind(ym.at_end_of_month())
                .fetch_one(&mut **tx)
                .await?;
                if !posted {
                    let now = crate::time::db_stamp();
                    sqlx::query(
                        "INSERT INTO entry (user_id, category_id, store_id, fund_pool_id, fixed_cost_id, type, amount,
                            entry_date, exclude_from_simulation, memo, note, created_at, updated_at)
                         VALUES ($1,$2,NULL,$3,$4,'EXPENSE',$5,$6,true,$7,'固定費から自動記帳',$8,$8)",
                    )
                    .bind(user_id)
                    .bind(category_id)
                    .bind(fc.payment_pool_id)
                    .bind(fc.id)
                    .bind(fc.amount)
                    .bind(post_date)
                    .bind(&fc.name)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                    created += 1;
                }
            }
            ym = ym.plus_months(1);
        }
    }
    Ok(created)
}

pub async fn apply(db: &sqlx::PgPool, user_id: i64) -> AppResult<i32> {
    let mut tx = db.begin().await?;
    let n = apply_in_tx(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(n)
}
