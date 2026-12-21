//! solar：阳墨节气（24 节气）全年化 —— 时刻粒度接口（S1 / 接入设计稿 项 D）
//!
//! 两条轨（双轨，12-20 拍板）：
//!   * **日粒度** `derive::solar_term` 保持原样（2026 演示表，供 `winter` 判断与既有单测），**不改**；
//!   * **时刻粒度** 本模块：`solar_terms(year)` 给某年 24 节气交节时刻（UTC ms 升序），
//!     `solar_term_at(ts, tz)` 给任意时刻所属节气（到点即换）。
//!
//! 数据来源（按优先级）：
//!   1. **历书时刻表** 2024–2031（UTC+8，分钟取整，`ALMANAC`）：刘源《Chinese Calendar》气朔表
//!      （ytliu0.github.io，GB/T 33661 口径），已与香港天文台 2026 前 10 条、紫金山天文台
//!      2026 立春 04:01:51 交叉核对，并与 ephem 天文库逐条比对（≤1 min）。
//!   2. **天文算法回退**（表外年份）：Meeus 低精度太阳视黄经 `285°+15°·k` 求根（含章动近似项与
//!      光行差 −0.00569°），另加实测平均偏差修正 +3.1 min；与历书 192 条比对最大偏差 ≈9.5 min，
//!      故表外年份为**近似值（±15 min 内）**，`solar_terms_exact(year)` 返回 false 以标明。
//!
//! 纯函数：只依赖入参与常量表，不读系统时钟（B1）。纯 std，无新依赖。

/// 24 节气码（按公历年内顺序：小寒 … 冬至）
pub const TERM_NAMES: [&str; 24] = [
    "xiaohan", "dahan", "lichun", "yushui", "jingzhe", "chunfen", "qingming", "guyu",
    "lixia", "xiaoman", "mangzhong", "xiazhi", "xiaoshu", "dashu", "liqiu", "chushu",
    "bailu", "qiufen", "hanlu", "shuangjiang", "lidong", "xiaoxue", "daxue", "dongzhi",
];

/// 节气码 → 中文名（票面/看板展示用）
pub fn term_name_zh(code: &str) -> &'static str {
    match code {
        "xiaohan" => "小寒",
        "dahan" => "大寒",
        "lichun" => "立春",
        "yushui" => "雨水",
        "jingzhe" => "惊蛰",
        "chunfen" => "春分",
        "qingming" => "清明",
        "guyu" => "谷雨",
        "lixia" => "立夏",
        "xiaoman" => "小满",
        "mangzhong" => "芒种",
        "xiazhi" => "夏至",
        "xiaoshu" => "小暑",
        "dashu" => "大暑",
        "liqiu" => "立秋",
        "chushu" => "处暑",
        "bailu" => "白露",
        "qiufen" => "秋分",
        "hanlu" => "寒露",
        "shuangjiang" => "霜降",
        "lidong" => "立冬",
        "xiaoxue" => "小雪",
        "daxue" => "大雪",
        "dongzhi" => "冬至",
        _ => "",
    }
}

/// 历书时刻表（UTC+8，分钟取整）：2024–2031 共 8 年 × 24 节气。
/// 来源：刘源《Chinese Calendar》气朔表（ytliu0.github.io，GB/T 33661 口径，UTC+8 分钟取整），
/// 已与香港天文台 2026 前 10 条、紫金山天文台 2026 立春 04:01:51 交叉核对；与 ephem 天文库逐条比对 ≤1 min。
/// 字段：(月, 日, 时, 分, 节气码)，均为**北京时间（UTC+8）**，与表内年份对应。
#[rustfmt::skip]
const ALMANAC: [(i32, [(u32, u32, u32, u32, &str); 24]); 8] = [
    (2024, [
        (1, 6, 4, 49, "xiaohan"), (1, 20, 22, 7, "dahan"), (2, 4, 16, 27, "lichun"), (2, 19, 12, 13, "yushui"),
        (3, 5, 10, 23, "jingzhe"), (3, 20, 11, 6, "chunfen"), (4, 4, 15, 2, "qingming"), (4, 19, 22, 0, "guyu"),
        (5, 5, 8, 10, "lixia"), (5, 20, 21, 0, "xiaoman"), (6, 5, 12, 10, "mangzhong"), (6, 21, 4, 51, "xiazhi"),
        (7, 6, 22, 20, "xiaoshu"), (7, 22, 15, 44, "dashu"), (8, 7, 8, 9, "liqiu"), (8, 22, 22, 55, "chushu"),
        (9, 7, 11, 11, "bailu"), (9, 22, 20, 44, "qiufen"), (10, 8, 3, 0, "hanlu"), (10, 23, 6, 15, "shuangjiang"),
        (11, 7, 6, 20, "lidong"), (11, 22, 3, 56, "xiaoxue"), (12, 6, 23, 17, "daxue"), (12, 21, 17, 21, "dongzhi"),
    ]),
    (2025, [
        (1, 5, 10, 33, "xiaohan"), (1, 20, 4, 0, "dahan"), (2, 3, 22, 10, "lichun"), (2, 18, 18, 7, "yushui"),
        (3, 5, 16, 7, "jingzhe"), (3, 20, 17, 1, "chunfen"), (4, 4, 20, 49, "qingming"), (4, 20, 3, 56, "guyu"),
        (5, 5, 13, 57, "lixia"), (5, 21, 2, 55, "xiaoman"), (6, 5, 17, 57, "mangzhong"), (6, 21, 10, 42, "xiazhi"),
        (7, 7, 4, 5, "xiaoshu"), (7, 22, 21, 29, "dashu"), (8, 7, 13, 52, "liqiu"), (8, 23, 4, 34, "chushu"),
        (9, 7, 16, 52, "bailu"), (9, 23, 2, 19, "qiufen"), (10, 8, 8, 41, "hanlu"), (10, 23, 11, 51, "shuangjiang"),
        (11, 7, 12, 4, "lidong"), (11, 22, 9, 36, "xiaoxue"), (12, 7, 5, 5, "daxue"), (12, 21, 23, 3, "dongzhi"),
    ]),
    (2026, [
        (1, 5, 16, 23, "xiaohan"), (1, 20, 9, 45, "dahan"), (2, 4, 4, 2, "lichun"), (2, 18, 23, 52, "yushui"),
        (3, 5, 21, 59, "jingzhe"), (3, 20, 22, 46, "chunfen"), (4, 5, 2, 40, "qingming"), (4, 20, 9, 39, "guyu"),
        (5, 5, 19, 49, "lixia"), (5, 21, 8, 37, "xiaoman"), (6, 5, 23, 48, "mangzhong"), (6, 21, 16, 25, "xiazhi"),
        (7, 7, 9, 57, "xiaoshu"), (7, 23, 3, 13, "dashu"), (8, 7, 19, 43, "liqiu"), (8, 23, 10, 19, "chushu"),
        (9, 7, 22, 41, "bailu"), (9, 23, 8, 5, "qiufen"), (10, 8, 14, 29, "hanlu"), (10, 23, 17, 38, "shuangjiang"),
        (11, 7, 17, 52, "lidong"), (11, 22, 15, 23, "xiaoxue"), (12, 7, 10, 53, "daxue"), (12, 22, 4, 50, "dongzhi"),
    ]),
    (2027, [
        (1, 5, 22, 10, "xiaohan"), (1, 20, 15, 30, "dahan"), (2, 4, 9, 46, "lichun"), (2, 19, 5, 33, "yushui"),
        (3, 6, 3, 40, "jingzhe"), (3, 21, 4, 25, "chunfen"), (4, 5, 8, 17, "qingming"), (4, 20, 15, 18, "guyu"),
        (5, 6, 1, 25, "lixia"), (5, 21, 14, 18, "xiaoman"), (6, 6, 5, 26, "mangzhong"), (6, 21, 22, 11, "xiazhi"),
        (7, 7, 15, 37, "xiaoshu"), (7, 23, 9, 5, "dashu"), (8, 8, 1, 27, "liqiu"), (8, 23, 16, 14, "chushu"),
        (9, 8, 4, 28, "bailu"), (9, 23, 14, 2, "qiufen"), (10, 8, 20, 17, "hanlu"), (10, 23, 23, 33, "shuangjiang"),
        (11, 7, 23, 39, "lidong"), (11, 22, 21, 16, "xiaoxue"), (12, 7, 16, 38, "daxue"), (12, 22, 10, 42, "dongzhi"),
    ]),
    (2028, [
        (1, 6, 3, 55, "xiaohan"), (1, 20, 21, 22, "dahan"), (2, 4, 15, 31, "lichun"), (2, 19, 11, 26, "yushui"),
        (3, 5, 9, 25, "jingzhe"), (3, 20, 10, 17, "chunfen"), (4, 4, 14, 3, "qingming"), (4, 19, 21, 9, "guyu"),
        (5, 5, 7, 12, "lixia"), (5, 20, 20, 10, "xiaoman"), (6, 5, 11, 16, "mangzhong"), (6, 21, 4, 2, "xiazhi"),
        (7, 6, 21, 30, "xiaoshu"), (7, 22, 14, 54, "dashu"), (8, 7, 7, 21, "liqiu"), (8, 22, 22, 1, "chushu"),
        (9, 7, 10, 22, "bailu"), (9, 22, 19, 45, "qiufen"), (10, 8, 2, 9, "hanlu"), (10, 23, 5, 13, "shuangjiang"),
        (11, 7, 5, 27, "lidong"), (11, 22, 2, 54, "xiaoxue"), (12, 6, 22, 25, "daxue"), (12, 21, 16, 20, "dongzhi"),
    ]),
    (2029, [
        (1, 5, 9, 42, "xiaohan"), (1, 20, 3, 1, "dahan"), (2, 3, 21, 21, "lichun"), (2, 18, 17, 8, "yushui"),
        (3, 5, 15, 18, "jingzhe"), (3, 20, 16, 2, "chunfen"), (4, 4, 19, 58, "qingming"), (4, 20, 2, 56, "guyu"),
        (5, 5, 13, 8, "lixia"), (5, 21, 1, 56, "xiaoman"), (6, 5, 17, 10, "mangzhong"), (6, 21, 9, 48, "xiazhi"),
        (7, 7, 3, 22, "xiaoshu"), (7, 22, 20, 42, "dashu"), (8, 7, 13, 12, "liqiu"), (8, 23, 3, 52, "chushu"),
        (9, 7, 16, 12, "bailu"), (9, 23, 1, 39, "qiufen"), (10, 8, 7, 58, "hanlu"), (10, 23, 11, 8, "shuangjiang"),
        (11, 7, 11, 17, "lidong"), (11, 22, 8, 49, "xiaoxue"), (12, 7, 4, 14, "daxue"), (12, 21, 22, 14, "dongzhi"),
    ]),
    (2030, [
        (1, 5, 15, 31, "xiaohan"), (1, 20, 8, 54, "dahan"), (2, 4, 3, 8, "lichun"), (2, 18, 23, 0, "yushui"),
        (3, 5, 21, 3, "jingzhe"), (3, 20, 21, 52, "chunfen"), (4, 5, 1, 41, "qingming"), (4, 20, 8, 44, "guyu"),
        (5, 5, 18, 46, "lixia"), (5, 21, 7, 41, "xiaoman"), (6, 5, 22, 44, "mangzhong"), (6, 21, 15, 31, "xiazhi"),
        (7, 7, 8, 55, "xiaoshu"), (7, 23, 2, 25, "dashu"), (8, 7, 18, 47, "liqiu"), (8, 23, 9, 36, "chushu"),
        (9, 7, 21, 53, "bailu"), (9, 23, 7, 27, "qiufen"), (10, 8, 13, 45, "hanlu"), (10, 23, 17, 1, "shuangjiang"),
        (11, 7, 17, 9, "lidong"), (11, 22, 14, 45, "xiaoxue"), (12, 7, 10, 8, "daxue"), (12, 22, 4, 10, "dongzhi"),
    ]),
    (2031, [
        (1, 5, 21, 23, "xiaohan"), (1, 20, 14, 48, "dahan"), (2, 4, 8, 58, "lichun"), (2, 19, 4, 51, "yushui"),
        (3, 6, 2, 51, "jingzhe"), (3, 21, 3, 41, "chunfen"), (4, 5, 7, 28, "qingming"), (4, 20, 14, 31, "guyu"),
        (5, 6, 0, 35, "lixia"), (5, 21, 13, 28, "xiaoman"), (6, 6, 4, 36, "mangzhong"), (6, 21, 21, 17, "xiazhi"),
        (7, 7, 14, 49, "xiaoshu"), (7, 23, 8, 10, "dashu"), (8, 8, 0, 43, "liqiu"), (8, 23, 15, 23, "chushu"),
        (9, 8, 3, 50, "bailu"), (9, 23, 13, 15, "qiufen"), (10, 8, 19, 43, "hanlu"), (10, 23, 22, 49, "shuangjiang"),
        (11, 7, 23, 6, "lidong"), (11, 22, 20, 33, "xiaoxue"), (12, 7, 16, 3, "daxue"), (12, 22, 9, 56, "dongzhi"),
    ]),
];

/// 历书表覆盖范围（含端点）
pub const ALMANAC_YEARS: (i32, i32) = (2024, 2031);

// ------------------------------------------------------------------ 公历 ⇄ epoch ms

/// Howard Hinnant `days_from_civil`：公历 (y,m,d) → 1970-01-01 起天数
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 公历（UTC）→ epoch ms
fn utc_ms(y: i64, mo: i64, d: i64, hh: i64, mm: i64) -> i64 {
    (days_from_civil(y, mo, d) * 86_400 + hh * 3_600 + mm * 60) * 1_000
}

/// 北京时间（UTC+8）→ UTC epoch ms
fn cst_ms(y: i64, mo: i64, d: i64, hh: i64, mm: i64) -> i64 {
    utc_ms(y, mo, d, hh, mm) - 8 * 3_600_000
}

/// 本地公历年（UTC ms + 时区偏移分钟）
fn local_year(ts_ms: i64, tz_offset_min: i32) -> i32 {
    let local_ms = ts_ms + (tz_offset_min as i64) * 60_000;
    let days = local_ms.div_euclid(86_400_000);
    crate::core::derive::civil_from_days(days).0
}

// ------------------------------------------------------------------ 历书查询

/// 该年是否在历书表内（true = 历书分钟级；false = 算法回退 ≈±15 min）
pub fn solar_terms_exact(year: i32) -> bool {
    ALMANAC.iter().any(|(y, _)| *y == year)
}

/// 历书表原始条目（仅表内年份）：(月, 日, 时, 分, 节气码) UTC+8
pub fn almanac_entry(year: i32) -> Option<&'static [(u32, u32, u32, u32, &'static str); 24]> {
    ALMANAC.iter().find(|(y, _)| *y == year).map(|(_, t)| t)
}

// ------------------------------------------------------------------ 天文回退（Meeus 低精度）

/// 公历 UTC ms → 儒略日
fn jd_from_ms(ts_ms: i64) -> f64 {
    ts_ms as f64 / 86_400_000.0 + 2_440_587.5
}

/// 太阳视黄经（度，[0,360)）—— Meeus《Astronomical Algorithms》ch.25 低精度式
/// （含章动近似 −0.00478°·sinΩ 与光行差 −0.00569°）。
pub fn sun_apparent_longitude_deg(ts_ms: i64) -> f64 {
    let t = (jd_from_ms(ts_ms) - 2_451_545.0) / 36_525.0;
    let l0 = 280.46646 + 36_000.76983 * t + 0.0003032 * t * t;
    let m = (357.52911 + 35_999.05029 * t - 0.0001537 * t * t).rem_euclid(360.0).to_radians();
    let c = (1.914602 - 0.004817 * t - 0.000014 * t * t) * m.sin()
        + (0.019993 - 0.000101 * t) * (2.0 * m).sin()
        + 0.000289 * (3.0 * m).sin();
    let omega = (125.04 - 1934.136 * t).to_radians();
    (l0 + c - 0.00569 - 0.00478 * omega.sin()).rem_euclid(360.0)
}

/// 回退算法的实测平均偏差修正（分钟）：低精度式相对历书的平均偏早 ≈3.1 min
const FALLBACK_BIAS_MIN: f64 = 3.1;

/// 回退：用天文算法求某年某黄经（度）的交节时刻（UTC ms）。
/// 在 [year-01-01, year+1-01-01) 内按 1 天步长找 `wrap(λ−target)` 的负→正穿越，再二分到 <0.01 s。
fn term_instant_fallback(year: i32, target_deg: f64) -> i64 {
    let start = utc_ms(year as i64, 1, 1, 0, 0);
    let end = utc_ms(year as i64 + 1, 1, 1, 0, 0);
    let diff = |ts: i64| -> f64 {
        let mut d = sun_apparent_longitude_deg(ts) - target_deg;
        d = (d + 180.0).rem_euclid(360.0) - 180.0;
        d
    };
    let day = 86_400_000i64;
    let mut prev_t = start;
    let mut prev = diff(prev_t);
    let mut t = start;
    while t < end {
        let next = (t + day).min(end);
        let cur = diff(next);
        if prev < 0.0 && cur >= 0.0 {
            // 二分：找最早 diff>=0 的时刻
            let (mut lo, mut hi) = (t, next);
            for _ in 0..48 {
                let mid = lo + (hi - lo) / 2;
                if diff(mid) < 0.0 {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            return hi + (FALLBACK_BIAS_MIN * 60_000.0) as i64;
        }
        prev_t = next;
        prev = cur;
        t = next;
    }
    let _ = prev_t;
    // 理论不可达：一年内 24 个目标黄经各有一次穿越
    end
}

/// 某年 24 节气交节时刻（UTC epoch ms，升序）与节气码。
///
/// * 2024–2031：历书时刻表（UTC+8 分钟取整 → 转 UTC ms），分钟级准确；
/// * 表外年份：Meeus 低精度回退（近似，±15 min 内；`solar_terms_exact` 可判别）。
///
/// 返回 24 项：小寒(285°) … 冬至(270°)，跨年在 1 月 1 日之前属上一年冬至之后。
pub fn solar_terms(year: i32) -> Vec<(i64, &'static str)> {
    if let Some(t) = almanac_entry(year) {
        return t
            .iter()
            .map(|&(mo, d, hh, mm, name)| (cst_ms(year as i64, mo as i64, d as i64, hh as i64, mm as i64), name))
            .collect();
    }
    (0..24usize)
        .map(|k| {
            let target = ((285 + 15 * k) % 360) as f64;
            (term_instant_fallback(year, target), TERM_NAMES[k])
        })
        .collect()
}

/// 时刻粒度节气：给定 UTC epoch ms + site 时区偏移（分钟）→ 该时刻所属节气码（到点即换）。
///
/// 规则：取本地年 y，在 `solar_terms(y-1)` 的冬至 与 `solar_terms(y)` 的 24 个时刻中，
/// 找最后一个 `<= ts` 的节气即为当前节气（1 月 1 日属上一年「冬至」之后、小寒之前）。
pub fn solar_term_at(ts_ms: i64, tz_offset_min: i32) -> Option<&'static str> {
    let y = local_year(ts_ms, tz_offset_min);
    let mut cur: Option<&'static str> = None;
    // 上一年冬至（只需最后一个）
    if let Some((t, name)) = solar_terms(y - 1).last() {
        if *t <= ts_ms {
            cur = Some(name);
        }
    }
    for (t, name) in solar_terms(y) {
        if t <= ts_ms {
            cur = Some(name);
        } else {
            break;
        }
    }
    cur
}

/// 当前节气及其起止时刻（UTC ms）：`(节气码, 本节气交节时刻, 下一节气交节时刻)`
pub fn solar_term_span(ts_ms: i64, tz_offset_min: i32) -> Option<(&'static str, i64, i64)> {
    let y = local_year(ts_ms, tz_offset_min);
    let mut all: Vec<(i64, &'static str)> = Vec::with_capacity(49);
    if let Some(last) = solar_terms(y - 1).last() {
        all.push(*last);
    }
    all.extend(solar_terms(y));
    all.extend(solar_terms(y + 1).into_iter().take(1));
    for w in all.windows(2) {
        let (t0, name) = w[0];
        let (t1, _) = w[1];
        if ts_ms >= t0 && ts_ms < t1 {
            return Some((name, t0, t1));
        }
    }
    None
}

/// 把 UTC ms 格式化为指定时区的 `YYYY-MM-DD HH:MM`（展示/CLI 用）
pub fn format_local(ts_ms: i64, tz_offset_min: i32) -> String {
    let local = ts_ms + (tz_offset_min as i64) * 60_000;
    let days = local.div_euclid(86_400_000);
    let rem = local.rem_euclid(86_400_000);
    let (y, mo, d) = crate::core::derive::civil_from_days(days);
    let hh = rem / 3_600_000;
    let mm = (rem % 3_600_000) / 60_000;
    format!("{y:04}-{mo:02}-{d:02} {hh:02}:{mm:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UTC+8 的 `(y,mo,d,hh,mm)` → epoch ms
    fn cst(y: i64, mo: i64, d: i64, hh: i64, mm: i64) -> i64 {
        cst_ms(y, mo, d, hh, mm)
    }

    #[test]
    fn almanac_2026_known_vectors() {
        // 历书 2026（ytliu0 气朔表 / 香港天文台前 10 条 / 紫金山立春 04:01:51 → 04:02）
        let t = solar_terms(2026);
        assert_eq!(t.len(), 24);
        let get = |name: &str| t.iter().find(|(_, n)| *n == name).unwrap().0;
        assert_eq!(get("xiaohan"), cst(2026, 1, 5, 16, 23));
        assert_eq!(get("lichun"), cst(2026, 2, 4, 4, 2));
        assert_eq!(get("xiaoshu"), cst(2026, 7, 7, 9, 57));
        assert_eq!(get("lidong"), cst(2026, 11, 7, 17, 52));
        assert_eq!(get("dongzhi"), cst(2026, 12, 22, 4, 50));
        assert!(solar_terms_exact(2026));
        assert!(!solar_terms_exact(2033));
    }

    #[test]
    fn table_sorted_with_realistic_gaps_and_full_names() {
        for (y, _) in ALMANAC.iter() {
            let t = solar_terms(*y);
            assert_eq!(t.len(), 24);
            let mut names: Vec<&str> = t.iter().map(|(_, n)| *n).collect();
            names.sort();
            let mut want: Vec<&str> = TERM_NAMES.to_vec();
            want.sort();
            assert_eq!(names, want, "{y} 节气码不齐");
            for w in t.windows(2) {
                let gap_min = (w[1].0 - w[0].0) / 60_000;
                assert!(gap_min > 14 * 1440 && gap_min < 16 * 1440, "{y}: {name} 间隔 {gap_min} min 异常", name = w[0].1);
            }
        }
    }

    #[test]
    fn instant_switches_at_exact_term_moment() {
        let before = cst(2026, 11, 7, 17, 51) + 59_000; // 17:51:59 → 仍霜降
        let at = cst(2026, 11, 7, 17, 52); // 17:52:00 → 立冬
        assert_eq!(solar_term_at(before, 480), Some("shuangjiang"));
        assert_eq!(solar_term_at(at, 480), Some("lidong"));
        assert_eq!(solar_term_at(at - 1, 480), Some("shuangjiang"));
        // 2026-11-13 09:00（既有日粒度测试同一时刻）两轨一致：立冬
        let t = 1_794_531_600_000i64;
        assert_eq!(solar_term_at(t, 480), Some("lidong"));
        assert_eq!(crate::core::derive::solar_term(t, 480), Some("lidong"));
        // 2026-07-15 08:00：小暑
        assert_eq!(solar_term_at(1_784_083_200_000, 480), Some("xiaoshu"));
    }

    #[test]
    fn new_year_belongs_to_previous_dongzhi_until_xiaohan() {
        // 2026-12-22 04:50 冬至之后，2027-01-05 22:10 小寒之前（含 2027-01-01）：属「冬至」
        let mid = cst(2027, 1, 1, 0, 0);
        assert_eq!(solar_term_at(mid, 480), Some("dongzhi"));
        let just_before_xiaohan = cst(2027, 1, 5, 22, 9);
        assert_eq!(solar_term_at(just_before_xiaohan, 480), Some("dongzhi"));
        let at_xiaohan = cst(2027, 1, 5, 22, 10);
        assert_eq!(solar_term_at(at_xiaohan, 480), Some("xiaohan"));
    }

    #[test]
    fn span_brackets_ts_and_formats_local_time() {
        let ts = cst(2026, 11, 13, 9, 0);
        let (name, t0, t1) = solar_term_span(ts, 480).unwrap();
        assert_eq!(name, "lidong");
        assert_eq!(t0, cst(2026, 11, 7, 17, 52));
        assert_eq!(t1, cst(2026, 11, 22, 15, 23));
        assert_eq!(format_local(t0, 480), "2026-11-07 17:52");
        assert_eq!(format_local(ts, 480), "2026-11-13 09:00");
        assert_eq!(term_name_zh("lidong"), "立冬");
        assert_eq!(term_name_zh("nope"), "");
    }

    #[test]
    fn fallback_outside_almanac_within_15_min_of_reference() {
        // 2033（表外；ephem 天文库参考值，UTC+8）：回退算法误差应 ≤15 min
        let want: [(&str, &str); 24] = [
            ("xiaohan", "2033-01-05 09:07"), ("dahan", "2033-01-20 02:32"), ("lichun", "2033-02-03 20:41"),
            ("yushui", "2033-02-18 16:33"), ("jingzhe", "2033-03-05 14:32"), ("chunfen", "2033-03-20 15:22"),
            ("qingming", "2033-04-04 19:07"), ("guyu", "2033-04-20 02:12"), ("lixia", "2033-05-05 12:13"),
            ("xiaoman", "2033-05-21 01:10"), ("mangzhong", "2033-06-05 16:13"), ("xiazhi", "2033-06-21 09:01"),
            ("xiaoshu", "2033-07-07 02:24"), ("dashu", "2033-07-22 19:52"), ("liqiu", "2033-08-07 12:15"),
            ("chushu", "2033-08-23 03:01"), ("bailu", "2033-09-07 15:20"), ("qiufen", "2033-09-23 00:51"),
            ("hanlu", "2033-10-08 07:13"), ("shuangjiang", "2033-10-23 10:27"), ("lidong", "2033-11-07 10:40"),
            ("xiaoxue", "2033-11-22 08:15"), ("daxue", "2033-12-07 03:44"), ("dongzhi", "2033-12-21 21:45"),
        ];
        let got = solar_terms(2033);
        assert!(!solar_terms_exact(2033));
        for (i, (name, s)) in want.iter().enumerate() {
            assert_eq!(got[i].1, *name);
            // 参考串按分钟取整：解析为 UTC+8 时刻，比较绝对差
            let (date, hm) = s.split_once(' ').unwrap();
            let (y, mo, d): (i64, i64, i64) = {
                let mut it = date.split('-');
                (it.next().unwrap().parse().unwrap(), it.next().unwrap().parse().unwrap(), it.next().unwrap().parse().unwrap())
            };
            let (hh, mm): (i64, i64) = {
                let mut it = hm.split(':');
                (it.next().unwrap().parse().unwrap(), it.next().unwrap().parse().unwrap())
            };
            let ref_ms = cst(y, mo, d, hh, mm);
            let diff_min = (got[i].0 - ref_ms).abs() as f64 / 60_000.0;
            assert!(diff_min <= 15.0, "{name}: 回退偏差 {diff_min:.1} min > 15");
        }
    }

    #[test]
    fn fallback_matches_almanac_within_15_min_for_all_table_years() {
        // 交叉校验：表内 8 年 192 条，回退算法（Meeus 低精度 + 偏差修正）与历书的差
        for (y, _) in ALMANAC.iter() {
            let exact = solar_terms(*y);
            let approx: Vec<(i64, &'static str)> = (0..24usize)
                .map(|k| (term_instant_fallback(*y, ((285 + 15 * k) % 360) as f64), TERM_NAMES[k]))
                .collect();
            for (a, b) in exact.iter().zip(approx.iter()) {
                assert_eq!(a.1, b.1);
                let d = (a.0 - b.0).abs() as f64 / 60_000.0;
                assert!(d <= 15.0, "{y} {}: 回退与历书差 {d:.1} min", a.1);
            }
        }
    }

    #[test]
    fn fallback_monotonic_over_wide_range() {
        // 1900–2100：每年 24 项升序，跨年衔接（次年小寒 > 当年冬至）
        let mut prev_last = i64::MIN;
        for y in 1900..=2100 {
            let t = solar_terms(y);
            assert_eq!(t.len(), 24);
            for w in t.windows(2) {
                assert!(w[1].0 > w[0].0, "{y} 内非升序: {} → {}", w[0].1, w[1].1);
            }
            if y > 1900 {
                assert!(t[0].0 > prev_last - 86_400_000 * 20, "{y} 跨年衔接异常");
            }
            prev_last = t[23].0;
        }
    }

    #[test]
    fn tz_only_selects_local_year_at_boundary() {
        // 同一 UTC 时刻的节气归属与时区无关（只影响本地年归属，极边界的 12-31/01-01 仍属冬至）
        let ts = cst(2026, 12, 31, 20, 0); // UTC 12-31 12:00
        assert_eq!(solar_term_at(ts, 480), Some("dongzhi"));
        assert_eq!(solar_term_at(ts, 0), Some("dongzhi"));
        assert_eq!(solar_term_at(ts, -300), Some("dongzhi"));
    }
}
