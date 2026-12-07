//! 時刻。Java 版は起動時に JVM 既定タイムゾーンを Asia/Tokyo に固定し、
//! `timestamp`（タイムゾーン無し）列に JST のローカル時刻を保存している。
//! 日本は夏時間が無いので UTC+9 の固定オフセットで同じ結果になる。

use chrono::{Duration, NaiveDate, NaiveDateTime, Timelike, Utc};

/// JST の現在時刻（マイクロ秒に丸め。PostgreSQL の timestamp(6) と同じ精度）。
pub fn now() -> NaiveDateTime {
    let t = Utc::now().naive_utc() + Duration::hours(9);
    let micros = t.nanosecond() / 1_000 * 1_000;
    t.with_nanosecond(micros).unwrap_or(t)
}

/// JST の今日（`LocalDate.now()`）。
pub fn today() -> NaiveDate {
    now().date()
}
