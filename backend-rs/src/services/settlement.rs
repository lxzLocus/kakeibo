//! クレジットカードの自動引き落とし（Java: service/CardSettlementService.java）。
//!
//! 締め日ごとの利用額を集計し、引き落とし日に「引き落とし元口座 → カード」の振替を作る。
//! 冪等: fund_transfer.auto_card_id + transfer_date で既存判定。

use chrono::NaiveDate;
use rust_decimal::Decimal;

use crate::error::AppResult;
use crate::models::{FundPool, POOL_COLS};
use crate::services::dates::YearMonth;

/// その月の締め日（null は月末、月の日数を超える指定は末日）。
pub fn closing_date_of(m: YearMonth, closing_day: Option<i32>) -> NaiveDate {
    match closing_day {
        None => m.at_end_of_month(),
        Some(d) => m.at_day((d.max(1) as u32).min(m.length_of_month())),
    }
}

/// 引き落とし日。offset_months=0（「翌月」）は締め日 close より後で最初の payment_day（Java 版と同じ）。
/// offset_months=n はその n ヶ月後の payment_day（「翌々月」= 1）。
///
/// Java 版は「締め月 + n ヶ月の支払日、締め日以前ならさらに 1 ヶ月後」だったため、
/// 締め日 > 支払日のカードでは翌々月にしても翌月と同じ日になっていた（MIGRATION.md 要確認 #1、2026-12-08 修正）。
pub fn settlement_date_for(close: NaiveDate, payment_day: i32, offset_months: i32) -> NaiveDate {
    let day_in = |ym: YearMonth| ym.at_day((payment_day.max(1) as u32).min(ym.length_of_month()));
    let cm = YearMonth::from_date(close);
    let first = if day_in(cm) > close { cm } else { cm.plus_months(1) };
    day_in(first.plus_months(offset_months.max(0) as i64))
}

pub async fn apply(db: &sqlx::PgPool, user_id: i64) -> AppResult<i32> {
    let mut tx = db.begin().await?;
    let today = crate::time::today();
    let pools = sqlx::query_as::<_, FundPool>(&format!(
        "SELECT {POOL_COLS} FROM fund_pool WHERE user_id = $1 ORDER BY sort_order ASC, id ASC"
    ))
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut created = 0;
    for card in &pools {
        if card.kind != "CARD" || !card.auto_settle {
            continue;
        }
        let (Some(payment_day), Some(src)) = (card.payment_day, card.settlement_pool_id) else { continue };
        if src == card.id || !pools.iter().any(|p| p.id == src) {
            continue;
        }
        let first_use: Option<NaiveDate> =
            sqlx::query_scalar("SELECT MIN(entry_date) FROM entry WHERE fund_pool_id = $1 AND type = 'EXPENSE'")
                .bind(card.id)
                .fetch_one(&mut *tx)
                .await?;
        let Some(first_use) = first_use else { continue };
        let fm = YearMonth::from_date(first_use);
        let start = if closing_date_of(fm, card.closing_day) < first_use { fm.plus_months(1) } else { fm };
        let end = YearMonth::from_date(today).plus_months(1);
        let mut m = start;
        while m <= end {
            let close = closing_date_of(m, card.closing_day);
            let prev_close = closing_date_of(m.minus_months(1), card.closing_day);
            let settle = settlement_date_for(close, payment_day, card.settlement_offset_months);
            m = m.plus_months(1);
            if settle > today {
                continue;
            }
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM fund_transfer WHERE auto_card_id = $1 AND transfer_date = $2)",
            )
            .bind(card.id)
            .bind(settle)
            .fetch_one(&mut *tx)
            .await?;
            if exists {
                continue;
            }
            let amount: Decimal = sqlx::query_scalar(
                "SELECT COALESCE(SUM(amount), 0) FROM entry
                 WHERE fund_pool_id = $1 AND type = 'EXPENSE' AND entry_date > $2 AND entry_date <= $3",
            )
            .bind(card.id)
            .bind(prev_close)
            .bind(close)
            .fetch_one(&mut *tx)
            .await?;
            if amount <= Decimal::ZERO {
                continue;
            }
            let closed_month = m.minus_months(1).month;
            sqlx::query(
                "INSERT INTO fund_transfer (user_id, from_pool_id, to_pool_id, amount, transfer_date, memo, auto_card_id, created_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(user_id)
            .bind(src)
            .bind(card.id)
            .bind(amount)
            .bind(settle)
            .bind(format!("{}月締め分の引き落とし（{}）", closed_month, card.name))
            .bind(card.id)
            .bind(crate::time::db_stamp())
            .execute(&mut *tx)
            .await?;
            created += 1;
        }
    }
    tx.commit().await?;
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, dd: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, dd).unwrap()
    }

    #[test]
    fn settlement_dates() {
        let ym = YearMonth::of(2026, 2).unwrap();
        assert_eq!(closing_date_of(ym, None), d(2026, 2, 28));
        assert_eq!(closing_date_of(ym, Some(31)), d(2026, 2, 28));
        assert_eq!(closing_date_of(ym, Some(15)), d(2026, 2, 15));
        // 15日締め・10日払い → 翌月10日
        assert_eq!(settlement_date_for(d(2026, 2, 15), 10, 0), d(2026, 3, 10));
        // 15日締め・27日払い → 同月27日
        assert_eq!(settlement_date_for(d(2026, 2, 15), 27, 0), d(2026, 2, 27));
        // 月末締め・10日払い → 翌月10日（本番のカード設定に近い例）
        assert_eq!(settlement_date_for(d(2026, 1, 31), 10, 0), d(2026, 2, 10));
        // offset=1（「翌々月」）は offset=0 の 1 ヶ月後。Java 版はここが翌月と同じ日になっていた
        assert_eq!(settlement_date_for(d(2026, 1, 31), 10, 1), d(2026, 3, 10));
        assert_eq!(settlement_date_for(d(2026, 1, 31), 27, 1), d(2026, 3, 27));
        assert_eq!(settlement_date_for(d(2026, 2, 15), 10, 1), d(2026, 4, 10));
        assert_eq!(settlement_date_for(d(2026, 2, 15), 27, 1), d(2026, 3, 27));
        // 支払日が短い月の日数を超える場合は末日に丸める（1/31 締め・31日払い・翌々月 → 3/31）
        assert_eq!(settlement_date_for(d(2026, 1, 31), 31, 0), d(2026, 2, 28));
        assert_eq!(settlement_date_for(d(2026, 1, 31), 31, 1), d(2026, 3, 31));
        // 本番のカード4枚（すべて offset=0）は Java 版と同じ日付になること
        for (close, pay) in [(d(2026, 7, 12), 27), (d(2026, 9, 10), 2), (d(2026, 9, 15), 10), (d(2026, 9, 1), 1)] {
            assert_eq!(settlement_date_for(close, pay, 0), java_settlement_date_for(close, pay, 0), "{close} {pay}");
        }
        assert_eq!(settlement_date_for(d(2026, 7, 12), 27, 0), d(2026, 7, 27));
    }

    #[test]
    fn offset0_matches_java_exhaustively() {
        // 「翌月」（offset=0）は修正前と 1 日も変わらないこと: 2026-2027 の全締め日 × 支払日 1..=31
        let mut close = d(2026, 1, 1);
        while close <= d(2027, 12, 31) {
            for pay in 1..=31 {
                assert_eq!(settlement_date_for(close, pay, 0), java_settlement_date_for(close, pay, 0), "{close} {pay}");
            }
            close = close.succ_opt().unwrap();
        }
    }

    /// 比較用: Java 版 CardSettlementService.settlementDateFor そのまま
    fn java_settlement_date_for(close: NaiveDate, payment_day: i32, offset_months: i32) -> NaiveDate {
        let cm = YearMonth::from_date(close).plus_months(offset_months as i64);
        let day_in = |ym: YearMonth| ym.at_day((payment_day.max(1) as u32).min(ym.length_of_month()));
        let cand = day_in(cm);
        if cand <= close { day_in(cm.plus_months(1)) } else { cand }
    }
}
