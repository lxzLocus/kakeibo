//! 時刻。Java 版は起動時に JVM 既定タイムゾーンを Asia/Tokyo に固定しているので、
//! `LocalDateTime.now()` / `LocalDate.now()` は JST になる（日本は夏時間が無いので UTC+9 固定で同じ）。
//!
//! ただし Hibernate の `@CreationTimestamp` / `@UpdateTimestamp` が入れる `created_at` / `updated_at` は
//! UTC で保存されている（本番と同じイメージを同じ DB で動かして実測、2026-12-08）。
//! 既存データと揃えるため、それらの列には [`db_stamp`] を使う。
//! `@PrePersist` で `LocalDateTime.now()` を入れる列（user.created_at）や業務ロジックの時刻は [`now`]（JST）。

use chrono::{Duration, NaiveDate, NaiveDateTime, Timelike, Utc};

fn to_micros(t: NaiveDateTime) -> NaiveDateTime {
    let micros = t.nanosecond() / 1_000 * 1_000;
    t.with_nanosecond(micros).unwrap_or(t)
}

/// JST の現在時刻（マイクロ秒に丸め。PostgreSQL の timestamp(6) と同じ精度）。
pub fn now() -> NaiveDateTime {
    to_micros(Utc::now().naive_utc() + Duration::hours(9))
}

/// `@CreationTimestamp` / `@UpdateTimestamp` 相当の `created_at` / `updated_at` に入れる値（UTC）。
pub fn db_stamp() -> NaiveDateTime {
    to_micros(Utc::now().naive_utc())
}

/// JST の今日（`LocalDate.now()`）。
pub fn today() -> NaiveDate {
    now().date()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_stamp_is_utc_and_now_is_jst() {
        // created_at / updated_at（Hibernate の自動タイムスタンプ）は UTC、業務の現在時刻は JST
        let diff = now() - db_stamp();
        assert!((diff - Duration::hours(9)).num_seconds().abs() <= 1, "{diff}");
    }
}
