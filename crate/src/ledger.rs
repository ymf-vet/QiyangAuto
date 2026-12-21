//! ledger：低频现实锚点（§13.1 ②③ / v0.2）
//!
//! 两类人定期录入的低频群体数据（不作用于动物、非个体诊断）：
//!   * 生产台账（②）：采食量、死亡数、出栏均重、用药记录
//!   * 人工巡检（③）：均匀度、异常（结构化）
//!
//! 存储复用 `readings` 表（append-only、幂等、随 --export 一起导出）：
//!   - `site_id` = 站点 ID（取 site 的 '/' 前段）
//!   - `point_id` = `"LEDGER"`（生产台账）或 `"INSPECT"`（人工巡检）
//!   - `medium` = `"ledger"` / `"inspect"`（pipeline 派生只处理 air/water 档案对象，不会被误用）
//!   - `source` = `"manual"`；`code` = 指标码（`LG.FEED` / `LG.DEATH` / `LG.WEIGHT` / `LG.MED` / `IN.UNIFORM` / `IN.ABNORMAL`）
//!   - `unit`、`purpose` 等可选字段记录单位/备注
//!
//! 这些锚点不进判据层，只作为「现实结果」参考：看板 `/api/ledger` 与飞轮视角（观测环境变化对照）使用。

use serde::{Deserialize, Serialize};

use crate::ingest::Reading;
use crate::store;

pub const POINT_LEDGER: &str = "LEDGER";
pub const POINT_INSPECT: &str = "INSPECT";
pub const CODE_FEED: &str = "LG.FEED";
pub const CODE_DEATH: &str = "LG.DEATH";
pub const CODE_WEIGHT: &str = "LG.WEIGHT";
pub const CODE_MED: &str = "LG.MED";
pub const CODE_UNIFORM: &str = "IN.UNIFORM";
pub const CODE_ABNORMAL: &str = "IN.ABNORMAL";

/// 指标码 → (中文名, 单位, 默认 point, 默认 medium)
pub fn code_info(code: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    match code {
        CODE_FEED => Some(("采食量", "kg/日", POINT_LEDGER, "ledger")),
        CODE_DEATH => Some(("死亡数", "头/羽", POINT_LEDGER, "ledger")),
        CODE_WEIGHT => Some(("出栏均重", "kg", POINT_LEDGER, "ledger")),
        CODE_MED => Some(("用药记录", "次", POINT_LEDGER, "ledger")),
        CODE_UNIFORM => Some(("均匀度", "%", POINT_INSPECT, "inspect")),
        CODE_ABNORMAL => Some(("异常条目数", "条", POINT_INSPECT, "inspect")),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LedgerInput {
    pub site_id: String,
    pub code: String,
    pub value: f64,
    /// 本地日 `YYYY-MM-DD` 或 epoch ms（字符串数字）
    pub day: String,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub epoch: u32,
    /// 显式时间戳（ms）；None → 由 day 解析（`YYYY-MM-DD` → 当日 00:00 UTC）
    #[serde(default)]
    pub ts: Option<i64>,
}

/// 把 `YYYY-MM-DD` 解析为 UTC 当日 00:00 的 epoch ms；也接受纯数字字符串（epoch ms）
pub fn day_to_ts(day: &str) -> Option<i64> {
    let d = day.trim();
    if let Ok(ms) = d.parse::<i64>() {
        return Some(ms);
    }
    let mut it = d.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let dayn: i64 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&dayn) {
        return None;
    }
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + dayn - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400_000)
}

/// 输入 → Reading（幂等键 `site|LEDGER|LG.FEED|ts|epoch`）
pub fn to_reading(input: &LedgerInput) -> Result<Reading, String> {
    let (name, def_unit, point, medium) = code_info(&input.code)
        .ok_or_else(|| format!("未知台账/巡检指标码: {}（可用: LG.FEED/LG.DEATH/LG.WEIGHT/LG.MED/IN.UNIFORM/IN.ABNORMAL）", input.code))?;
    if !input.value.is_finite() {
        return Err(format!("{name} 的 value 非有限数"));
    }
    let ts = match input.ts {
        Some(t) => t,
        None => day_to_ts(&input.day).ok_or_else(|| format!("day/time 无法解析: {:?}（YYYY-MM-DD 或 epoch ms）", input.day))?,
    };
    let mut r = Reading::sample(&input.site_id, point, &input.code, ts, input.value, input.epoch);
    r.medium = medium.to_string();
    r.source = "manual".to_string();
    r.unit = Some(input.unit.clone().unwrap_or_else(|| def_unit.to_string()));
    r.purpose = input.note.clone();
    r.point_id = point.to_string();
    Ok(r)
}

/// 写入台账/巡检记录；返回是否新入（幂等）
pub fn add(conn: &rusqlite::Connection, input: &LedgerInput) -> Result<bool, String> {
    let r = to_reading(input)?;
    store::insert_reading(conn, &r).map_err(|e| format!("落库失败: {e}"))
}

/// 列出某站点台账与巡检记录（按 ts 升序）
pub fn list(conn: &rusqlite::Connection, site_id: &str) -> Result<Vec<Reading>, String> {
    let all = store::list_readings(conn).map_err(|e| e.to_string())?;
    Ok(all
        .into_iter()
        .filter(|r| r.site_id == site_id && (r.medium == "ledger" || r.medium == "inspect"))
        .collect())
}

/// 台账摘要：按指标码汇总 (code, 条数, 最近值, 最近 ts)
pub fn summary(conn: &rusqlite::Connection, site_id: &str) -> Result<Vec<(String, usize, f64, i64)>, String> {
    let rows = list(conn, site_id)?;
    let mut out: Vec<(String, usize, f64, i64)> = Vec::new();
    for r in rows {
        match out.iter_mut().find(|x| x.0 == r.code) {
            Some(slot) => {
                slot.1 += 1;
                if r.ts >= slot.3 {
                    slot.2 = r.value;
                    slot.3 = r.ts;
                }
            }
            None => out.push((r.code.clone(), 1, r.value, r.ts)),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_add_is_idempotent_and_listed_by_site() {
        let conn = store::open_in_memory().unwrap();
        let inp = LedgerInput {
            site_id: "DF01".into(),
            code: CODE_FEED.into(),
            value: 42.5,
            day: "2026-07-15".into(),
            unit: None,
            note: Some("早班录入".into()),
            epoch: 0,
            ts: None,
        };
        assert!(add(&conn, &inp).unwrap());
        assert!(!add(&conn, &inp).unwrap(), "同输入幂等");
        let r = &list(&conn, "DF01").unwrap()[0];
        assert_eq!((r.point_id.as_str(), r.medium.as_str(), r.source.as_str()), (POINT_LEDGER, "ledger", "manual"));
        assert_eq!(r.unit.as_deref(), Some("kg/日"));
        assert_eq!(r.purpose.as_deref(), Some("早班录入"));
        assert_eq!(r.ts, day_to_ts("2026-07-15").unwrap());
        // 另一站点不混
        let inp2 = LedgerInput { site_id: "DF02".into(), code: CODE_UNIFORM.into(), value: 88.0, day: "2026-07-15".into(), unit: None, note: None, epoch: 0, ts: Some(1_784_093_400_000) };
        assert!(add(&conn, &inp2).unwrap());
        assert_eq!(list(&conn, "DF01").unwrap().len(), 1);
        assert_eq!(list(&conn, "DF02").unwrap().len(), 1);
        assert_eq!(list(&conn, "DF02").unwrap()[0].medium, "inspect");
        // 未知码拒绝
        let bad = LedgerInput { code: "LG.UNKNOWN".into(), ..inp };
        assert!(add(&conn, &bad).is_err());
        let s = summary(&conn, "DF01").unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].1, s[0].2), (1, 42.5));
    }

    #[test]
    fn day_to_ts_parses_dates_and_epoch() {
        assert_eq!(day_to_ts("1970-01-01"), Some(0));
        assert_eq!(day_to_ts("2026-07-15").unwrap(), 1_784_073_600_000);
        assert_eq!(day_to_ts("1784093400000"), Some(1_784_093_400_000));
        assert!(day_to_ts("2026-13-40").is_none());
        assert!(day_to_ts("abc").is_none());
    }
}
