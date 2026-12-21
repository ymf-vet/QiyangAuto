//! residence_io：阳宅输入装配（S4 项 A）——把库内读数 / 静态台账 / 命令行参数
//! 映射成 `core::residence::ResidenceInput`（纯数据装配；ANRI 计算仍在 `core::residence`）。
//!
//! 静态项入口（设计稿 §1.4）：`ledger add` 写 `medium=residence` 的读数（`RSB.SP.01` 等码，
//! point_id = "RS"），或命令行 `--param CODE=VALUE`；动态项（`RED.TH.01` 温度 / `RED.HU.01` RH /
//! `RED.AQ.01` NH3 / `RAF.FL.01` 风速）由现场读数 `QR.RA.01 / QR.RA.02 / QR.RD.01 / QW.WC.01` 映射。

use indexmap::IndexMap;

use crate::core::derive::codes;
use crate::core::residence::ResidenceInput;
use crate::ingest::Reading;

/// 阳宅静态读数点位（ledger 写入时用）
pub const POINT_RES: &str = "RS";
/// 阳宅静态读数 medium
pub const MEDIUM_RES: &str = "residence";

/// 动态参数 → 读数码（设计稿 §1.2：温 / 湿 / NH3 / 风速可复用现有读数）
pub const DYN_MAP: [(&str, &str); 4] = [
    ("RED.TH.01", codes::DRY_BULB),
    ("RED.HU.01", codes::RH),
    ("RED.AQ.01", codes::GAS_NH3),
    ("RAF.FL.01", codes::WIND_SPEED),
];

/// 装配选项
#[derive(Debug, Clone, Default)]
pub struct ResidenceSource {
    /// 季节（"spring"/"summer"/"autumn"/"winter"）；None = 不加季节修正
    pub season: Option<String>,
}

/// 装配结果
#[derive(Debug, Clone)]
pub struct BuiltInput {
    pub input: ResidenceInput,
    /// 静态项来源（读自库内阳宅码的条数）
    pub n_static: usize,
    /// 动态项来源（读自现场读数的条数）
    pub n_dynamic: usize,
}

/// 由读数构造输入：静态项取 `medium=residence`（或 point=RS 且 code 含 '.'）的最近一条；
/// 动态项按 `DYN_MAP` 取 `eval_ts` 之前最近的现场读数（point 在 `points` 内）。
pub fn build_input_from_readings(
    conn: &rusqlite::Connection,
    site_id: &str,
    points: &[String],
    eval_ts: i64,
    src: ResidenceSource,
) -> BuiltInput {
    let mut values: IndexMap<String, Option<f64>> = IndexMap::new();
    let mut n_static = 0usize;
    let mut n_dynamic = 0usize;
    // 读库：窗口 30 天内、该站点的全部读数
    let from = eval_ts - 30 * 86_400_000;
    let readings = crate::store::list_readings_window(conn, site_id, from, eval_ts).unwrap_or_default();
    // 静态：medium=residence 的 RS.* 码，取最近（ts 最大）
    for r in readings.iter().filter(|r| r.medium == MEDIUM_RES) {
        let cur = values.get(&r.code).copied().flatten();
        let _ = cur;
        values.insert(r.code.clone(), Some(r.value));
        n_static += 1;
    }
    // 动态：每个映射码取该点位最近一条
    for (param, rc) in DYN_MAP {
        let mut best: Option<&Reading> = None;
        for r in readings.iter() {
            if r.code == rc && points.iter().any(|p| p == &r.point_id) {
                match best {
                    None => best = Some(r),
                    Some(b) if r.ts >= b.ts => best = Some(r),
                    _ => {}
                }
            }
        }
        if let Some(b) = best {
            values.insert(param.to_string(), Some(b.value));
            n_dynamic += 1;
        }
    }
    BuiltInput {
        input: ResidenceInput { values, veto: false, season: src.season },
        n_static,
        n_dynamic,
    }
}

/// 从命令行 `--param CODE=VALUE`（可多个）构造静态参数表（覆盖库内同名项）
pub fn parse_params(args: &[String]) -> Result<IndexMap<String, Option<f64>>, String> {
    let mut out: IndexMap<String, Option<f64>> = IndexMap::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--param" {
            let Some(kv) = args.get(i + 1) else {
                return Err("--param 需要 CODE=VALUE".into());
            };
            let Some((k, v)) = kv.split_once('=') else {
                return Err(format!("--param 需要 CODE=VALUE，得到 {kv:?}"));
            };
            let val: f64 = v.parse().map_err(|_| format!("--param {k} 的值非法: {v}"))?;
            out.insert(k.trim().to_string(), Some(val));
            i += 2;
        } else {
            i += 1;
        }
    }
    Ok(out)
}

/// 把命令行静态参数并入输入（覆盖同名）
pub fn merge_params(input: &mut ResidenceInput, params: &IndexMap<String, Option<f64>>) {
    for (k, v) in params {
        input.values.insert(k.clone(), *v);
    }
}

/// 写一个阳宅静态参数读数（`ledger add` 的阳宅版；medium=residence、point=RS、source=manual）
pub fn static_reading(site_id: &str, code: &str, value: f64, ts: i64) -> Reading {
    let mut r = Reading::sample(site_id, POINT_RES, code, ts, value, 0);
    r.medium = MEDIUM_RES.to_string();
    r.source = "manual".to_string();
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;

    #[test]
    fn build_input_reads_static_and_dynamic() {
        let conn = store::open_in_memory().unwrap();
        let t0 = 1_784_093_400_000i64;
        // 静态：RSB.SP.01 = 9.0（m²/匹）、RMF.SB.01 = 0.7
        for (code, v) in [("RSB.SP.01", 9.0), ("RMF.SB.01", 0.7)] {
            let r = static_reading("DF01", code, v, t0 - 86_400_000);
            store::insert_reading(&conn, &r).unwrap();
        }
        // 动态：温度 13.8 / RH 66 / 风速 0.7 / NH3 6.0
        for (c, v) in [(codes::DRY_BULB, 13.8), (codes::RH, 66.0), (codes::WIND_SPEED, 0.7), (codes::GAS_NH3, 6.0)] {
            store::insert_reading(&conn, &Reading::sample("DF01", "P1", c, t0 - 60_000, v, 0)).unwrap();
        }
        let pts = vec!["P1".to_string()];
        let b = build_input_from_readings(&conn, "DF01", &pts, t0, ResidenceSource { season: None });
        assert_eq!(b.n_static, 2);
        assert_eq!(b.n_dynamic, 4);
        assert_eq!(b.input.values.get("RSB.SP.01").copied().flatten(), Some(9.0));
        assert_eq!(b.input.values.get("RED.TH.01").copied().flatten(), Some(13.8));
        assert_eq!(b.input.values.get("RED.AQ.01").copied().flatten(), Some(6.0));
    }

    #[test]
    fn parse_params_and_merge() {
        let args: Vec<String> = ["--param", "RSB.SP.01=12", "--x", "1", "--param", "RMF.SB.08=3"].iter().map(|s| s.to_string()).collect();
        let p = parse_params(&args).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p["RSB.SP.01"], Some(12.0));
        let mut inp = ResidenceInput::default();
        merge_params(&mut inp, &p);
        assert_eq!(inp.values["RSB.SP.01"], Some(12.0));
        // 非法
        let bad: Vec<String> = ["--param", "X"].iter().map(|s| s.to_string()).collect();
        assert!(parse_params(&bad).is_err());
    }
}
