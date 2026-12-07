//! `java.time.YearMonth` / `LocalDate.plusMonths` / `ChronoUnit.MONTHS.between` の再現。

use chrono::{Datelike, NaiveDate};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct YearMonth {
    pub year: i32,
    pub month: u32,
}

impl YearMonth {
    /// `YearMonth.of(year, month)`。月が 1〜12 以外なら Java は DateTimeException（→ 500）。
    pub fn of(year: i32, month: i32) -> Option<Self> {
        if (1..=12).contains(&month) && (-999_999_999..=999_999_999).contains(&year) {
            Some(YearMonth { year, month: month as u32 })
        } else {
            None
        }
    }

    pub fn from_date(d: NaiveDate) -> Self {
        YearMonth { year: d.year(), month: d.month() }
    }

    fn index(&self) -> i64 {
        self.year as i64 * 12 + (self.month as i64 - 1)
    }

    fn from_index(i: i64) -> Self {
        YearMonth { year: i.div_euclid(12) as i32, month: (i.rem_euclid(12) + 1) as u32 }
    }

    pub fn plus_months(&self, n: i64) -> Self {
        Self::from_index(self.index() + n)
    }

    pub fn minus_months(&self, n: i64) -> Self {
        self.plus_months(-n)
    }

    pub fn length_of_month(&self) -> u32 {
        let next = self.plus_months(1);
        let first_next = NaiveDate::from_ymd_opt(next.year, next.month, 1).unwrap();
        (first_next - NaiveDate::from_ymd_opt(self.year, self.month, 1).unwrap()).num_days() as u32
    }

    pub fn at_day(&self, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(self.year, self.month, day).expect("valid day")
    }

    pub fn at_end_of_month(&self) -> NaiveDate {
        self.at_day(self.length_of_month())
    }

    /// `YearMonth.toString()` → "2026-02"
    pub fn label(&self) -> String {
        format!("{}-{:02}", self.year, self.month)
    }
}

/// `LocalDate.plusMonths(n)`（月末を超える日は末日に丸める）。
pub fn plus_months(d: NaiveDate, n: i64) -> NaiveDate {
    let ym = YearMonth::from_date(d).plus_months(n);
    let day = d.day().min(ym.length_of_month());
    ym.at_day(day)
}

/// `ChronoUnit.MONTHS.between(start, end)`（満了した月数。日が足りなければ 1 減らす）。
pub fn months_between(start: NaiveDate, end: NaiveDate) -> i64 {
    let mut total = YearMonth::from_date(end).index() - YearMonth::from_date(start).index();
    let days = end.day() as i64 - start.day() as i64;
    if total > 0 && days < 0 {
        total -= 1;
    } else if total < 0 && days > 0 {
        total += 1;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, dd: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, dd).unwrap()
    }

    #[test]
    fn month_math() {
        assert_eq!(plus_months(d(2026, 1, 31), 1), d(2026, 2, 28));
        assert_eq!(plus_months(d(2026, 12, 7), 1), d(2027, 1, 7));
        assert_eq!(months_between(d(2026, 12, 7), d(2027, 1, 6)), 0);
        assert_eq!(months_between(d(2026, 12, 7), d(2027, 1, 7)), 1);
        assert_eq!(months_between(d(2027, 1, 7), d(2026, 12, 8)), 0);
        assert_eq!(YearMonth::of(2024, 2).unwrap().length_of_month(), 29);
        assert_eq!(YearMonth::of(2026, 1).unwrap().minus_months(2).label(), "2025-11");
    }
}
