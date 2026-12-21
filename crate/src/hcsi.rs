//! hcsi：HCSI 热对流应激指数旁路接线（S3 / 接入设计稿 项 E / 06-气阳 4.3.2 + E.4.1 + B.1）
//!
//! **只算不判**（12-20 拍板 E-4）：不进 `PointSpec.objects`、不改 `decisions.payload`、
//! 不改 7 单回归、不设 τ_s 阈值、不参与判级与措施；结果只写进 `CycleOutcome` 旁路字段
//! 与 `--hcsi` 输出；`eval` 配了状态目录（`--state-dir` 或 `[state] dir`）时把本轮旁路
//! 写到 `<dir>/hcsi.json`（[`write_state`]；只读旁路快照，不进判据、不进库）。
//!
//! 定值（12-20 拍板 E-1..E-3，全部标来源）：
//!   * `Φ_T^micro` 代理 = **`T_db`**（干球温度，与 T_TN 同量纲；E-1）；
//!   * `T_TN,s` = **E.4.1 适宜温度区间上界 UCT**（奶牛 25 / 马 24 / 蛋鸡 22；E-2）；
//!   * `w_s^雷象` = **1.0 占位**（原文无数值，不杜撰；`grade=D` `grade_src=④`，待 ① 标定；E-3）。
//!
//! 定义式（原文 4.3.2）：`HCSI(x,t) = max(0, Φ_T^micro(x,t) − T_TN,s) · w_s^雷象`（`core::derive::derive_hcsi`）。

use serde::{Deserialize, Serialize};

use crate::contract::{self, ProfileDef};
use crate::core::derive::{self, codes};
use crate::ingest::Reading;

/// 单点 HCSI 旁路结果（一根读数时刻）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HcsiPoint {
    pub point_id: String,
    /// 代理量 Φ_T^micro（本次 = T_db，°C）
    pub phi_t: f64,
    /// 代理量名称（"T_db"）
    pub proxy: String,
    /// 物种热中性温度上界 UCT（°C；来源 E.4.1）
    pub t_tn: f64,
    /// 敏感性系数（1.0 占位，grade D/④）
    pub w_s: f64,
    /// HCSI = max(0, phi_t − t_tn) × w_s（°C 当量）
    pub hcsi: f64,
    /// 读数时刻（UTC ms）
    pub ts: i64,
    pub grade: String,
    pub grade_src: String,
    pub note: String,
}

/// 一轮管线（eval_ts）的 HCSI 旁路汇总
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HcsiBypass {
    /// 档案键（如 air:Z1.2）
    pub profile: String,
    pub cluster: String,
    pub species: Option<String>,
    /// 各点结果（仅主判据新鲜可评且读到 T_db 的点）
    pub points: Vec<HcsiPoint>,
    /// 旁路声明
    pub no_grade: bool,
    pub note: String,
}

/// 由档案取 HCSI 参数；档案无 `hcsi_defaults`（如 water:Z6.1）返回 None（不计算、不编造）
pub fn params_of(profile: &ProfileDef) -> Option<&contract::HcsiDefaults> {
    profile.hcsi_defaults.as_ref()
}

/// 纯函数：对给定点位列表 + 窗口读数，算每个点在 `eval_ts` 的 HCSI（旁路，不进判级）。
///
/// 取点前最近一条 `QR.RA.01`（干球温度）读数（nearest-previous，不插值）；缺读数 → 该点跳过
/// （不编造）。`eval_ts` 显式传入（B1）。
pub fn compute_bypass(
    readings: &[Reading],
    profile: &ProfileDef,
    points: &[String],
    eval_ts: i64,
) -> Option<HcsiBypass> {
    let p = params_of(profile)?;
    if p.proxy != "T_db" {
        // 目前只支持 T_db 代理（拍板 E-1）；其它代理量未标定 → 不猜值
        return Some(HcsiBypass {
            profile: contract::profile_key(&profile.medium, &profile.cluster),
            cluster: profile.cluster.clone(),
            species: profile.species.clone(),
            points: Vec::new(),
            no_grade: true,
            note: format!("HCSI 旁路未计算：档案 proxy={} 非 T_db（当前只支持拍板的 T_db 代理）", p.proxy),
        });
    }
    let mut out = Vec::new();
    for pid in points {
        // 最近一条干球温度（不设窗口，由调用方给窗口内读数；这里仍只取 eval_ts 之前最近的）
        let Some(al) = derive::align_nearest_previous(readings, pid, codes::DRY_BULB, eval_ts, i64::MAX) else {
            continue; // 缺 T_db：该点跳过（不编造）
        };
        let hcsi = derive::derive_hcsi(al.value, p.t_tn, p.w_s);
        out.push(HcsiPoint {
            point_id: pid.clone(),
            phi_t: crate::core::num::r4(al.value),
            proxy: p.proxy.clone(),
            t_tn: p.t_tn,
            w_s: p.w_s,
            hcsi: crate::core::num::r4(hcsi),
            ts: al.ts,
            grade: p.grade.clone(),
            grade_src: p.grade_src.clone(),
            note: p.note.clone().unwrap_or_default(),
        });
    }
    Some(HcsiBypass {
        profile: contract::profile_key(&profile.medium, &profile.cluster),
        cluster: profile.cluster.clone(),
        species: profile.species.clone(),
        points: out,
        no_grade: true,
        note: format!(
            "HCSI 旁路（只算不判）：Φ_T^micro 代理={}；T_TN=UCT {}°C（E.4.1）；w_s={} 占位（grade {} / {}，待①标定）；不进判据链、不改 payload",
            p.proxy, p.t_tn, p.w_s, p.grade, p.grade_src
        ),
    })
}

/// 把一轮 HCSI 旁路快照写到 `<state_dir>/hcsi.json`（`eval --state-dir` / `[state] dir` 用）。
/// 内容 = `{format, written_ts?, hcsi}`；`written_ts` 由调用方显式传入（纯函数不读时钟）。
pub fn write_state(state_dir: &str, bypass: &HcsiBypass, written_ts: i64) -> Result<String, String> {
    if state_dir.trim().is_empty() {
        return Err("状态目录为空".to_string());
    }
    std::fs::create_dir_all(state_dir).map_err(|e| format!("建状态目录失败 {state_dir}: {e}"))?;
    let path = std::path::Path::new(state_dir).join("hcsi.json");
    let body = serde_json::json!({
        "format": "auto_env.hcsi_state/v1",
        "written_ts": written_ts,
        "note": "HCSI 旁路快照（只算不判、不进判据链、不改 payload）",
        "hcsi": bypass,
    });
    let txt = serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?;
    std::fs::write(&path, &txt).map_err(|e| format!("写 {} 失败: {e}", path.display()))?;
    Ok(path.to_string_lossy().to_string())
}

/// 对一批读数按天统计 HCSI 分布（`--hcsi --from-export` 用；只作统计，不进判级）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HcsiStats {
    pub n: usize,
    pub n_positive: usize,
    pub positive_pct: f64,
    pub max: f64,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub t_min: f64,
    pub t_max: f64,
}

/// 纯函数：给一组 T_db 值 + 参数 → 分布统计
pub fn stats_of(t_values: &[f64], t_tn: f64, w_s: f64) -> HcsiStats {
    if t_values.is_empty() {
        return HcsiStats { n: 0, n_positive: 0, positive_pct: 0.0, max: 0.0, mean: 0.0, p50: 0.0, p95: 0.0, t_min: 0.0, t_max: 0.0 };
    }
    let mut hs: Vec<f64> = t_values.iter().map(|&t| derive::derive_hcsi(t, t_tn, w_s)).collect();
    let n = hs.len();
    let n_positive = hs.iter().filter(|&&h| h > 0.0).count();
    let max = hs.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let mean = hs.iter().sum::<f64>() / n as f64;
    hs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round() as usize;
        hs[idx.min(n - 1)]
    };
    let t_min = t_values.iter().cloned().fold(f64::INFINITY, f64::min);
    let t_max = t_values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    HcsiStats {
        n,
        n_positive,
        positive_pct: crate::core::num::r3(n_positive as f64 / n as f64 * 100.0),
        max: crate::core::num::r4(max),
        mean: crate::core::num::r4(mean),
        p50: crate::core::num::r4(pct(0.50)),
        p95: crate::core::num::r4(pct(0.95)),
        t_min: crate::core::num::r4(t_min),
        t_max: crate::core::num::r4(t_max),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::Reading;

    fn rd(point: &str, code: &str, ts: i64, v: f64) -> Reading {
        Reading::sample("DF01", point, code, ts, v, 0)
    }

    #[test]
    fn dairy_uct_case_from_acceptance() {
        // 验收用例（设计稿 §5.3）：奶牛 UCT=25、w_s=1.0 → T=30 → 5.0；T=20 → 0；T=25 → 0（边界）
        let p = contract::profile("air:Z1.2").unwrap();
        let h = params_of(p).unwrap();
        assert_eq!(h.t_tn, 25.0);
        assert_eq!(h.w_s, 1.0);
        assert_eq!(h.proxy, "T_db");
        assert_eq!(h.grade, "D");
        assert_eq!(h.grade_src, "④");
        let ts = 1_784_093_400_000i64;
        for (t, want) in [(30.0, 5.0), (20.0, 0.0), (25.0, 0.0)] {
            let rs = vec![rd("P1", codes::DRY_BULB, ts - 1000, t)];
            let b = compute_bypass(&rs, p, &["P1".to_string()], ts).unwrap();
            assert_eq!(b.points.len(), 1);
            assert!((b.points[0].hcsi - want).abs() < 1e-9, "T={t} hcsi={}", b.points[0].hcsi);
            assert!(b.no_grade);
        }
    }

    #[test]
    fn other_profiles_have_own_uct() {
        let t = 1_784_093_400_000i64;
        let rs = vec![rd("P1", codes::DRY_BULB, t - 1000, 30.0)];
        // 马 UCT=24 → 6.0；蛋鸡 UCT=22 → 8.0
        let horse = contract::profile("air:Z1.1").unwrap();
        let b = compute_bypass(&rs, horse, &["P1".to_string()], t).unwrap();
        assert_eq!(b.points[0].t_tn, 24.0);
        assert!((b.points[0].hcsi - 6.0).abs() < 1e-9);
        let layer = contract::profile("air:Z2.1").unwrap();
        let b2 = compute_bypass(&rs, layer, &["P1".to_string()], t).unwrap();
        assert_eq!(b2.points[0].t_tn, 22.0);
        assert!((b2.points[0].hcsi - 8.0).abs() < 1e-9);
        // 水介质无 hcsi_defaults → None（不算、不编造）
        assert!(params_of(contract::profile("water:Z6.1").unwrap()).is_none());
        assert!(compute_bypass(&rs, contract::profile("water:Z6.1").unwrap(), &["P1".to_string()], t).is_none());
    }

    #[test]
    fn missing_t_db_skips_point_without_fabrication() {
        let p = contract::profile("air:Z1.2").unwrap();
        let t = 1_784_093_400_000i64;
        // 只有 RH，无 T_db → points 空（不编造）
        let rs = vec![rd("P1", codes::RH, t - 1000, 60.0)];
        let b = compute_bypass(&rs, p, &["P1".to_string()], t).unwrap();
        assert!(b.points.is_empty());
        // eval_ts 之后的新读数不取（B1：只用 eval_ts 之前最近的）
        let rs2 = vec![rd("P1", codes::DRY_BULB, t - 1000, 26.0), rd("P1", codes::DRY_BULB, t + 1000, 35.0)];
        let b2 = compute_bypass(&rs2, p, &["P1".to_string()], t).unwrap();
        assert!((b2.points[0].hcsi - 1.0).abs() < 1e-9, "{:?}", b2.points[0]);
    }

    #[test]
    fn write_state_writes_hcsi_json_snapshot() {
        // S3 收口：`<state_dir>/hcsi.json`——只读旁路快照，内容含 format/written_ts/hcsi
        let p = contract::profile("air:Z1.2").unwrap();
        let ts = 1_784_093_400_000i64;
        let rs = vec![rd("P1", codes::DRY_BULB, ts - 1000, 30.0)];
        let b = compute_bypass(&rs, p, &["P1".to_string()], ts).unwrap();
        let dir = std::env::temp_dir().join(format!("auto_env_hcsi_state_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = write_state(&dir.to_string_lossy(), &b, ts).unwrap();
        assert!(path.ends_with("hcsi.json"), "{path}");
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["format"], "auto_env.hcsi_state/v1");
        assert_eq!(v["written_ts"], ts);
        assert_eq!(v["hcsi"]["profile"], "air:Z1.2");
        assert_eq!(v["hcsi"]["no_grade"], true);
        assert!((v["hcsi"]["points"][0]["hcsi"].as_f64().unwrap() - 5.0).abs() < 1e-9);
        // 空目录拒绝写（不编造路径）
        assert!(write_state("   ", &b, ts).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn winter_72h_snapshot_hcsi_almost_all_zero() {
        // 设计稿 §5.3：用 12-18 南京 72h 导出件 + 奶牛 UCT=25 跑统计（冬季应几乎全 0）
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../p4_snapshot/export_nj_72h_20261218.json");
        let Ok(text) = std::fs::read_to_string(&path) else { return; }; // 无快照时跳过
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let t_vals: Vec<f64> = v["readings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["code"] == "QR.RA.01" && r["point_id"] == "P1")
            .filter_map(|r| r["value"].as_f64())
            .collect();
        assert!(!t_vals.is_empty(), "快照里应有 QR.RA.01 读数");
        let s = stats_of(&t_vals, 25.0, 1.0);
        // 南京 12 月冬季：T 远低于 25 → 应为 0 或极少正值
        assert!(s.positive_pct < 5.0, "冬季 HCSI 正值占比异常: {:?}", s);
        assert!(s.t_max < 30.0, "冬季 T_max 异常: {:?}", s);
        assert_eq!(s.n, t_vals.len());
    }

    #[test]
    fn stats_of_empty_and_basic() {
        let e = stats_of(&[], 25.0, 1.0);
        assert_eq!(e.n, 0);
        let s = stats_of(&[20.0, 25.0, 27.0, 30.0], 25.0, 1.0);
        assert_eq!((s.n, s.n_positive), (4, 2));
        assert!((s.positive_pct - 50.0).abs() < 1e-9);
        assert_eq!(s.max, 5.0);
        assert_eq!(s.t_min, 20.0);
        assert_eq!(s.t_max, 30.0);
    }
}
