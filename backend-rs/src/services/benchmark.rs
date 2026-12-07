//! 世帯平均との比較に使う参照データ（Java: service/benchmark/HouseholdBenchmarkData.java）。
//! 費目構成比（%）。数値は Java 版と同一の概算参考値。

pub const CATEGORIES: [&str; 10] =
    ["食料", "住居", "光熱・水道", "家具・家事用品", "被服及び履物", "保健医療", "交通・通信", "教育", "教養娯楽", "その他"];

pub const SINGLE: &str = "SINGLE";
pub const FAMILY: &str = "FAMILY";

pub const AGE_GROUPS: [&str; 6] = ["20代", "30代", "40代", "50代", "60代", "70代以上"];

pub const SOURCE_NOTE: &str = "参考値（総務省 家計調査ベース・概算）";

type Row = [f64; 10];

const FAMILY_BY_AGE: [Row; 6] = [
    [26., 9., 7., 4., 5., 3., 16., 2., 10., 18.],
    [26., 8., 7., 5., 5., 4., 15., 5., 9., 16.],
    [25., 5., 7., 4., 4., 4., 15., 9., 9., 18.],
    [25., 5., 7., 4., 4., 5., 15., 5., 9., 21.],
    [27., 5., 8., 4., 4., 6., 14., 1., 10., 21.],
    [28., 5., 9., 4., 3., 7., 12., 0., 9., 23.],
];

const FAMILY_BY_INCOME: [(&str, Row); 5] = [
    ("〜30万", [30., 7., 10., 4., 3., 6., 13., 3., 8., 16.]),
    ("30〜40万", [28., 6., 9., 4., 4., 5., 14., 4., 9., 17.]),
    ("40〜50万", [27., 6., 8., 4., 4., 5., 15., 4., 9., 18.]),
    ("50〜60万", [25., 6., 7., 4., 4., 5., 15., 5., 10., 19.]),
    ("60万〜", [23., 6., 6., 4., 4., 5., 16., 6., 10., 20.]),
];

const SINGLE_BY_AGE: [Row; 6] = [
    [24., 16., 6., 3., 4., 3., 16., 0., 12., 16.],
    [25., 15., 6., 4., 3., 4., 16., 0., 11., 16.],
    [26., 13., 7., 4., 3., 4., 15., 0., 10., 18.],
    [26., 11., 7., 4., 3., 5., 15., 0., 10., 19.],
    [27., 10., 8., 4., 3., 6., 13., 0., 10., 19.],
    [28., 9., 9., 4., 3., 8., 11., 0., 9., 19.],
];

const SINGLE_BY_INCOME: [(&str, Row); 5] = [
    ("〜15万", [28., 15., 8., 3., 3., 5., 13., 0., 9., 16.]),
    ("15〜20万", [27., 14., 7., 4., 3., 5., 14., 0., 10., 16.]),
    ("20〜30万", [26., 13., 7., 4., 3., 5., 15., 0., 10., 17.]),
    ("30〜40万", [24., 12., 6., 4., 4., 4., 16., 0., 11., 19.]),
    ("40万〜", [22., 11., 6., 4., 4., 4., 16., 0., 12., 21.]),
];

const FAMILY_INCOME_LIMITS: [i64; 4] = [300_000, 400_000, 500_000, 600_000];
const SINGLE_INCOME_LIMITS: [i64; 4] = [150_000, 200_000, 300_000, 400_000];

pub fn by_age(household: &str, age_group: &str) -> Option<&'static Row> {
    let table = if household == FAMILY { &FAMILY_BY_AGE } else { &SINGLE_BY_AGE };
    AGE_GROUPS.iter().position(|a| *a == age_group).map(|i| &table[i])
}

pub fn income_band_label(household: &str, monthly_income: i64) -> &'static str {
    let (limits, table) =
        if household == FAMILY { (&FAMILY_INCOME_LIMITS, &FAMILY_BY_INCOME) } else { (&SINGLE_INCOME_LIMITS, &SINGLE_BY_INCOME) };
    for (i, l) in limits.iter().enumerate() {
        if monthly_income < *l {
            return table[i].0;
        }
    }
    table[table.len() - 1].0
}

pub fn by_income(household: &str, band: &str) -> Option<&'static Row> {
    let table = if household == FAMILY { &FAMILY_BY_INCOME } else { &SINGLE_BY_INCOME };
    table.iter().find(|(b, _)| *b == band).map(|(_, r)| r)
}

/// 未知は単身（`equalsIgnoreCase("FAMILY")`）。
pub fn normalize_household(h: Option<&str>) -> &'static str {
    match h {
        Some(h) if h.eq_ignore_ascii_case(FAMILY) => FAMILY,
        _ => SINGLE,
    }
}

/// カテゴリ名を 10大費目のインデックスへ（名前ヒューリスティック、優先度順）。
pub fn category_index(name: Option<&str>) -> usize {
    let Some(name) = name else { return 9 };
    let s = name.to_lowercase();
    let any = |keys: &[&str]| keys.iter().any(|k| s.contains(k));
    if any(&["家賃", "住居", "住宅", "管理費", "地代", "rent"]) {
        return 1;
    }
    if any(&["光熱", "水道", "電気", "電力", "ガス", "utility"]) {
        return 2;
    }
    if any(&["家具", "家事", "日用品", "雑貨", "消耗品"]) {
        return 3;
    }
    if any(&["被服", "衣", "服", "靴", "ファッション", "アパレル", "cloth"]) {
        return 4;
    }
    if any(&["医療", "病院", "薬", "保健", "健康", "ドラッグ", "health", "medical"]) {
        return 5;
    }
    if any(&[
        "交通", "通信", "電車", "バス", "タクシー", "ガソリン", "定期", "携帯", "スマホ", "通話", "ネット", "wifi", "traffic",
        "transport",
    ]) {
        return 6;
    }
    if any(&["教育", "学費", "塾", "習い事", "教材", "学校", "保育", "education"]) {
        return 7;
    }
    if any(&[
        "娯楽", "趣味", "教養", "レジャー", "書籍", "本", "映画", "ゲーム", "旅行", "エンタメ", "サブスク", "音楽", "hobby", "game",
    ]) {
        return 8;
    }
    if any(&["食", "飲食", "外食", "スーパー", "コンビニ", "カフェ", "ランチ", "ディナー", "grocery", "food"]) {
        return 0;
    }
    9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heuristics() {
        assert_eq!(category_index(Some("食費")), 0);
        assert_eq!(category_index(Some("住居費（食事込み）")), 1);
        assert_eq!(category_index(Some("Netflix")), 9);
        assert_eq!(category_index(Some("ネット代")), 6);
        assert_eq!(category_index(None), 9);
        assert_eq!(income_band_label(SINGLE, 150_000), "15〜20万");
        assert_eq!(income_band_label(FAMILY, 9_000_000), "60万〜");
        assert_eq!(normalize_household(Some("family")), FAMILY);
    }
}
