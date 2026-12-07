//! Java / Jackson の書式・文字列処理を再現する小物。
//! 出力の細部（丸め・日付書式・HashMap の反復順）を Java 版に合わせるために使う。

use chrono::{NaiveDate, NaiveDateTime, Timelike};

// ---------------------------------------------------------------------------
// 日付・時刻（Jackson の既定書式 = ISO_LOCAL_DATE / ISO_LOCAL_DATE_TIME）
// ---------------------------------------------------------------------------

/// `LocalDateTime` の Jackson 出力: `yyyy-MM-ddTHH:mm:ss[.fraction]`。
/// 秒は常に出し、小数部は末尾の 0 を取り除く（ナノ秒が 0 なら小数部なし）。
pub fn format_ldt(t: &NaiveDateTime) -> String {
    let base = t.format("%Y-%m-%dT%H:%M:%S").to_string();
    let nanos = t.nanosecond() % 1_000_000_000;
    if nanos == 0 {
        return base;
    }
    let mut frac = format!("{nanos:09}");
    while frac.ends_with('0') {
        frac.pop();
    }
    format!("{base}.{frac}")
}

/// `LocalDateTime.toString()`（Java の toString は秒が 0 なら省略し、小数は 3 桁単位）。
/// EvaluationResponseDto.lastRunAt は `toString()` の結果を文字列で返している。
pub fn ldt_to_string(t: &NaiveDateTime) -> String {
    let mut s = t.format("%Y-%m-%dT%H:%M").to_string();
    let sec = t.second();
    let nanos = t.nanosecond() % 1_000_000_000;
    if sec > 0 || nanos > 0 {
        s.push_str(&format!(":{sec:02}"));
        if nanos > 0 {
            if nanos % 1_000_000 == 0 {
                s.push_str(&format!(".{:03}", nanos / 1_000_000));
            } else if nanos % 1_000 == 0 {
                s.push_str(&format!(".{:06}", nanos / 1_000));
            } else {
                s.push_str(&format!(".{nanos:09}"));
            }
        }
    }
    s
}

pub fn format_date(d: &NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// `LocalDate.parse`（ISO_LOCAL_DATE・STRICT）。`yyyy-MM-dd` 以外と実在しない日付は None。
pub fn parse_local_date(s: &str) -> Option<NaiveDate> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<u32> {
        let part = &s[r];
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    NaiveDate::from_ymd_opt(digits(0..4)? as i32, digits(5..7)?, digits(8..10)?)
}

/// `LocalDateTime.parse`（ISO_LOCAL_DATE_TIME）: `yyyy-MM-ddTHH:mm[:ss[.f{1,9}]]`。
pub fn parse_local_datetime(s: &str) -> Option<NaiveDateTime> {
    let (d, t) = s.split_once('T')?;
    let date = parse_local_date(d)?;
    let tb = t.as_bytes();
    if tb.len() < 5 || tb[2] != b':' {
        return None;
    }
    let num = |p: &str| -> Option<u32> {
        if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) {
            p.parse().ok()
        } else {
            None
        }
    };
    if t[0..2].len() != 2 || t[3..5].len() != 2 {
        return None;
    }
    let h = num(&t[0..2])?;
    let m = num(&t[3..5])?;
    let mut sec = 0;
    let mut nanos = 0;
    let rest = &t[5..];
    if !rest.is_empty() {
        let rest = rest.strip_prefix(':')?;
        if rest.len() < 2 {
            return None;
        }
        sec = num(&rest[0..2])?;
        let frac = &rest[2..];
        if !frac.is_empty() {
            let f = frac.strip_prefix('.')?;
            if f.is_empty() || f.len() > 9 || !f.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            nanos = format!("{f:0<9}").parse().ok()?;
        }
    }
    date.and_hms_nano_opt(h, m, sec, nanos)
}

/// serde 用: `NaiveDateTime` を Jackson 書式で出す。
pub mod ldt {
    use chrono::NaiveDateTime;
    use serde::Serializer;

    pub fn serialize<S: Serializer>(t: &NaiveDateTime, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::format_ldt(t))
    }

    pub mod option {
        use chrono::NaiveDateTime;
        use serde::Serializer;

        pub fn serialize<S: Serializer>(t: &Option<NaiveDateTime>, s: S) -> Result<S::Ok, S::Error> {
            match t {
                Some(t) => s.serialize_str(&super::super::format_ldt(t)),
                None => s.serialize_none(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 数値
// ---------------------------------------------------------------------------

/// `Math.round(double)`（= floor(x + 0.5) を正確に計算）。NaN は 0、範囲外は飽和。
pub fn java_round(x: f64) -> i64 {
    if x.is_nan() {
        return 0;
    }
    let f = x.floor();
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    if r >= i64::MAX as f64 {
        i64::MAX
    } else if r <= i64::MIN as f64 {
        i64::MIN
    } else {
        r as i64
    }
}

/// `(int) Math.round(double)` ではなく `(int) d`（0 方向への切り捨て・飽和）。
pub fn java_d2i(x: f64) -> i32 {
    if x.is_nan() {
        0
    } else if x >= i32::MAX as f64 {
        i32::MAX
    } else if x <= i32::MIN as f64 {
        i32::MIN
    } else {
        x.trunc() as i32
    }
}

/// `String.format("%.Nf", x)`（Java は最短表現の 10 進数を HALF_UP で丸める）。
/// `plus` が true なら `%+.Nf`。
pub fn format_fixed(x: f64, prec: usize, plus: bool) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { if plus { "+Infinity".into() } else { "Infinity".into() } } else { "-Infinity".into() };
    }
    let neg = x.is_sign_negative();
    // 最短表現（Rust の `{:e}` は最短で往復できる桁を出す）
    let sci = format!("{:e}", x.abs());
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let digits: Vec<u8> = mant.bytes().filter(|c| *c != b'.').map(|c| c - b'0').collect();
    // 値 = 0.d1d2d3... × 10^(exp+1)
    let point = exp + 1; // 整数部の桁数（負なら先頭に 0 が並ぶ）
    // 小数点以下 prec 桁までの桁列を作る
    let total = point + prec as i32; // 残す桁数
    let mut kept: Vec<u8> = Vec::new();
    let mut round_up = false;
    if total < 0 {
        // 全部 0 に丸まる（HALF_UP でも 0.5 未満）
    } else {
        for i in 0..total {
            kept.push(if (i as usize) < digits.len() { digits[i as usize] } else { 0 });
        }
        if (total as usize) < digits.len() {
            round_up = digits[total as usize] >= 5;
        }
    }
    if round_up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    // kept は (整数部+小数部) の桁。足りなければ先頭を 0 で埋める
    while kept.len() < prec + 1 {
        kept.insert(0, 0);
    }
    let int_len = kept.len() - prec;
    let mut int_part: String = kept[..int_len].iter().map(|d| (b'0' + d) as char).collect();
    let int_trim = int_part.trim_start_matches('0');
    int_part = if int_trim.is_empty() { "0".into() } else { int_trim.to_string() };
    let frac: String = kept[int_len..].iter().map(|d| (b'0' + d) as char).collect();
    let mut s = String::new();
    if neg {
        s.push('-');
    } else if plus {
        s.push('+');
    }
    s.push_str(&int_part);
    if prec > 0 {
        s.push('.');
        s.push_str(&frac);
    }
    s
}

/// `String.format("%,d円", v)`。
pub fn yen(v: i64) -> String {
    format!("{}円", group_thousands(v))
}

pub fn group_thousands(v: i64) -> String {
    let neg = v < 0;
    let s = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if neg {
        format!("-{out}")
    } else {
        out
    }
}

// ---------------------------------------------------------------------------
// 文字列（Java の trim / isBlank / strip / length）
// ---------------------------------------------------------------------------

/// `Character.isWhitespace`（ノーブレークスペースは含まない）。
pub fn is_java_whitespace(c: char) -> bool {
    match c {
        '\u{0009}'..='\u{000D}' | '\u{001C}'..='\u{001F}' => true,
        '\u{00A0}' | '\u{2007}' | '\u{202F}' => false,
        ' ' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}' | '\u{2028}' | '\u{2029}'
        | '\u{205F}' | '\u{3000}' => true,
        _ => false,
    }
}

/// `String.isBlank()`。
pub fn is_blank(s: &str) -> bool {
    s.chars().all(is_java_whitespace)
}

pub fn opt_is_blank(s: &Option<String>) -> bool {
    s.as_deref().map(is_blank).unwrap_or(true)
}

/// `String.trim()`（U+0020 以下の文字を前後から除く）。
pub fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

/// `String.strip()`（Character.isWhitespace を前後から除く）。
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_java_whitespace)
}

/// `String.length()`（UTF-16 のコード単位数）。
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `s.substring(0, n)`（UTF-16 単位）。サロゲートペアの途中では切らずに手前で止める。
pub fn utf16_prefix(s: &str, n: usize) -> String {
    let mut count = 0;
    let mut out = String::new();
    for c in s.chars() {
        let w = c.len_utf16();
        if count + w > n {
            break;
        }
        count += w;
        out.push(c);
    }
    out
}

/// `BufferedReader.readLine()` 相当の行分割（\n, \r, \r\n）。
pub fn read_lines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\n' || b[i] == b'\r' {
            out.push(&s[start..i]);
            if b[i] == b'\r' && i + 1 < b.len() && b[i + 1] == b'\n' {
                i += 1;
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < b.len() {
        out.push(&s[start..]);
    }
    out
}

// ---------------------------------------------------------------------------
// java.util.HashMap の反復順
// ---------------------------------------------------------------------------
// Java 版は Collectors.groupingBy / HashMap の結果を「安定ソート」しているため、
// 金額が同じ要素の並びは HashMap の反復順で決まる。それを再現する。

/// `String.hashCode()`。
pub fn java_string_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u as i32);
    }
    h
}

/// `Long.hashCode()`。
pub fn java_long_hash(v: i64) -> i32 {
    (v ^ ((v as u64) >> 32) as i64) as i32
}

/// 挿入順に並んだ (キー, hashCode) から、HashMap の反復順を返す。
/// 容量は 16 から始まり、要素数が 0.75 倍を超えるたびに倍になる。バケット内は挿入順。
pub fn java_hashmap_order<K>(items: Vec<(K, i32)>) -> Vec<K> {
    let n = items.len();
    let mut cap: usize = 16;
    while n > cap * 3 / 4 {
        cap *= 2;
    }
    let mut indexed: Vec<(usize, usize, K)> = items
        .into_iter()
        .enumerate()
        .map(|(i, (k, h))| {
            let h = h as u32;
            let spread = h ^ (h >> 16);
            ((spread as usize) & (cap - 1), i, k)
        })
        .collect();
    indexed.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    indexed.into_iter().map(|(_, _, k)| k).collect()
}

/// 挿入順を保ちつつ集計するための小さな連想配列（キー比較は線形でよい規模）。
#[derive(Debug, Clone)]
pub struct InsertionMap<K, V> {
    pub entries: Vec<(K, V)>,
}

impl<K: PartialEq + Clone, V> Default for InsertionMap<K, V> {
    fn default() -> Self {
        InsertionMap { entries: Vec::new() }
    }
}

impl<K: PartialEq + Clone, V> InsertionMap<K, V> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn get(&self, k: &K) -> Option<&V> {
        self.entries.iter().find(|(kk, _)| kk == k).map(|(_, v)| v)
    }
    pub fn get_mut(&mut self, k: &K) -> Option<&mut V> {
        self.entries.iter_mut().find(|(kk, _)| kk == k).map(|(_, v)| v)
    }
    pub fn entry_or_insert_with(&mut self, k: K, f: impl FnOnce() -> V) -> &mut V {
        if let Some(pos) = self.entries.iter().position(|(kk, _)| *kk == k) {
            &mut self.entries[pos].1
        } else {
            self.entries.push((k, f()));
            let last = self.entries.len() - 1;
            &mut self.entries[last].1
        }
    }
    pub fn contains_key(&self, k: &K) -> bool {
        self.entries.iter().any(|(kk, _)| kk == k)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ldt_format_like_jackson() {
        let t = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap().and_hms_micro_opt(10, 5, 0, 120000).unwrap();
        assert_eq!(format_ldt(&t), "2026-12-07T10:05:00.12");
        let t = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap().and_hms_opt(3, 4, 0).unwrap();
        assert_eq!(format_ldt(&t), "2026-01-02T03:04:00");
        assert_eq!(ldt_to_string(&t), "2026-01-02T03:04");
        let t = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap().and_hms_micro_opt(3, 4, 5, 123400).unwrap();
        assert_eq!(ldt_to_string(&t), "2026-01-02T03:04:05.123400");
    }

    #[test]
    fn parse_dates_strictly() {
        assert!(parse_local_date("2026-02-28").is_some());
        assert!(parse_local_date("2026-02-30").is_none());
        assert!(parse_local_date("2026-2-3").is_none());
        assert!(parse_local_date(" 2026-02-03").is_none());
        assert_eq!(
            parse_local_datetime("2026-12-07T08:30").unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 7).unwrap().and_hms_opt(8, 30, 0).unwrap()
        );
        assert!(parse_local_datetime("2026-12-07T08:30:15.5").is_some());
        assert!(parse_local_datetime("2026-12-07 08:30").is_none());
    }

    #[test]
    fn java_round_semantics() {
        assert_eq!(java_round(2.5), 3);
        assert_eq!(java_round(-2.5), -2);
        assert_eq!(java_round(-2.6), -3);
        assert_eq!(java_round(0.49999999999999994), 0);
    }

    #[test]
    fn format_fixed_half_up() {
        assert_eq!(format_fixed(2.5, 0, true), "+3");
        assert_eq!(format_fixed(0.5, 0, false), "1");
        assert_eq!(format_fixed(-12.5, 0, true), "-13");
        assert_eq!(format_fixed(-0.4, 0, true), "-0");
        assert_eq!(format_fixed(0.0, 0, true), "+0");
        assert_eq!(format_fixed(33.333333333333336, 0, true), "+33");
        assert_eq!(format_fixed(99.5, 0, true), "+100");
        assert_eq!(format_fixed(1.005, 2, false), "1.01"); // 最短表現 1.005 を HALF_UP
    }

    #[test]
    fn yen_grouping() {
        assert_eq!(yen(1234567), "1,234,567円");
        assert_eq!(yen(-1000), "-1,000円");
        assert_eq!(yen(0), "0円");
    }

    #[test]
    fn whitespace_rules() {
        assert!(is_blank(" \t\u{3000}"));
        assert!(!is_blank("\u{00A0}"));
        assert_eq!(trim("\u{3000}a "), "\u{3000}a");
        assert_eq!(strip("\u{3000}a "), "a");
    }

    #[test]
    fn hash_order_matches_java() {
        // Java: new HashMap<Long,..>() に 20, 3, 17 を入れると反復順は 17, 3, 20
        // （容量16: 17→1, 3→3, 20→4）
        let order = java_hashmap_order(vec![(20i64, java_long_hash(20)), (3, java_long_hash(3)), (17, java_long_hash(17))]);
        assert_eq!(order, vec![17, 3, 20]);
        assert_eq!(java_string_hash("食費"), "食費".encode_utf16().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(u as i32)));
        assert_eq!(java_string_hash("abc"), 96354);
    }

    #[test]
    fn readline_split() {
        assert_eq!(read_lines("a\r\nb\rc\n\nd"), vec!["a", "b", "c", "", "d"]);
        assert_eq!(read_lines("a\n"), vec!["a"]);
    }
}

/// BigDecimal を Jackson と同じく JSON の数値（scale 維持）で出力する。
/// rust_decimal の既定 Serialize は文字列になるため、Serialize する DTO の Decimal には必ず付ける。
pub fn ser_dec<S: serde::Serializer>(d: &rust_decimal::Decimal, s: S) -> Result<S::Ok, S::Error> {
    use serde::Serialize;
    let n: serde_json::Number = d.to_string().parse().map_err(serde::ser::Error::custom)?;
    n.serialize(s)
}

pub fn ser_opt_dec<S: serde::Serializer>(d: &Option<rust_decimal::Decimal>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => ser_dec(d, s),
        None => s.serialize_none(),
    }
}

/// `Double.toString(double)`（Jackson の double 出力）。
/// 1e-3 <= |x| < 1e7 は通常表記（整数なら ".0" 付き）、それ以外は "1.0E7" 形式。
pub fn java_double_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let a = x.abs();
    if (1e-3..1e7).contains(&a) {
        let s = format!("{x}");
        if s.contains('.') { s } else { format!("{s}.0") }
    } else {
        let s = format!("{x:e}");
        let (m, e) = s.split_once('e').unwrap();
        let m = if m.contains('.') { m.to_string() } else { format!("{m}.0") };
        format!("{m}E{e}")
    }
}

/// double を Jackson と同じ表記で JSON 数値として出力する（NaN/Infinity は Jackson 同様に文字列）。
pub fn ser_f64<S: serde::Serializer>(x: &f64, s: S) -> Result<S::Ok, S::Error> {
    use serde::Serialize;
    if !x.is_finite() {
        return java_double_string(*x).serialize(s);
    }
    let n: serde_json::Number = java_double_string(*x).parse().map_err(serde::ser::Error::custom)?;
    n.serialize(s)
}

pub fn ser_opt_f64<S: serde::Serializer>(x: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match x {
        Some(x) => ser_f64(x, s),
        None => s.serialize_none(),
    }
}

/// `List<BigDecimal>` 用。
pub fn ser_dec_vec<S: serde::Serializer>(v: &[rust_decimal::Decimal], s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq;
    struct D<'a>(&'a rust_decimal::Decimal);
    impl serde::Serialize for D<'_> {
        fn serialize<S2: serde::Serializer>(&self, s: S2) -> Result<S2::Ok, S2::Error> {
            ser_dec(self.0, s)
        }
    }
    let mut seq = s.serialize_seq(Some(v.len()))?;
    for d in v {
        seq.serialize_element(&D(d))?;
    }
    seq.end()
}

#[cfg(test)]
mod double_tests {
    use super::*;

    #[test]
    fn double_to_string_like_java() {
        assert_eq!(java_double_string(100.0), "100.0");
        assert_eq!(java_double_string(33.333333333333336), "33.333333333333336");
        assert_eq!(java_double_string(1e7), "1.0E7");
        assert_eq!(java_double_string(1.5e-4), "1.5E-4");
        assert_eq!(java_double_string(-12.5), "-12.5");
    }
}
