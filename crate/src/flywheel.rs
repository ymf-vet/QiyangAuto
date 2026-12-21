//! flywheel：反馈飞轮（§13 / T8）—— 导出偏差样本 → 候选配置 → 回放对比 → 人工导入
//!
//! 系统不自学习、改进权留人（B5）：
//!   1. 从库里 `decisions` + `readings` 收集「措施 → 实测环境变化」偏差样本
//!      （每条决策的 `eval_ts` 与 `eval_ts + horizon` 两次 derive 的 x 之差）；
//!   2. 按 QM 措施做比例归因的过原点最小二乘，估计效应缩放系数 `scale`（截断 [0.25, 2.5]），
//!      样本不足（< `MIN_SAMPLES`）或变化 <2% 的措施不动；
//!   3. 产出候选配置 `auto_env.candidate/v1`（含完整效应表 + 变更清单 + 证据）；
//!   4. `replay_candidate` 用同一批历史样本对比旧/新配置预测误差（MAE），新 < 旧才算过回放关；
//!   5. `apply_candidate` 只在回放通过后 append 新版本 `config_log` 并置为生效版本
//!      （`meta.active_config_version`），旧版本永久保留、可按版本回放。
//!
//! 确定性：全部输入显式（库 + SiteContext + horizon），无随机、无时钟依赖（`imported_at` 由调用方传入）。

use indexmap::IndexMap;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::contract::{self, EffectDef};
use crate::core::num::r4;
use crate::core::suggest::Suggest;
use crate::pipeline::{self, SiteContext, LOOKBACK_MS};
use crate::store;

pub const CANDIDATE_FORMAT: &str = "auto_env.candidate/v1";
/// 每个 QM 措施参与拟合的最少样本数
pub const MIN_SAMPLES: usize = 3;
/// 默认观测窗：措施后 30 min 复测
pub const DEFAULT_HORIZON_MS: i64 = 30 * 60 * 1000;
/// 缩放系数截断区间（防止小样本把先验拉爆）
pub const SCALE_MIN: f64 = 0.25;
pub const SCALE_MAX: f64 = 2.5;
/// 变化小于该阈值视为无变化，不写入候选配置
pub const MIN_CHANGE: f64 = 0.02;

/// 一条偏差样本：某决策时刻某点位某判据对象的 x0 → x1 观测
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sample {
    pub decision_id: String,
    pub t0: i64,
    pub t1: i64,
    pub point: String,
    pub code: String,
    pub x0: f64,
    pub x1: f64,
    /// 当时建议里的措施（已剔除 HANDOVER_VET）
    pub measures: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FitStat {
    pub samples: usize,
    pub scale: f64,
    pub s_xx: f64,
    pub s_xy: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChangeEntry {
    pub qm: String,
    pub scale: f64,
    pub samples: usize,
    pub before: IndexMap<String, f64>,
    pub after: IndexMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CandidateSource {
    pub site: String,
    pub profile: String,
    pub points: Vec<String>,
    pub horizon_ms: i64,
    pub decisions_used: usize,
    pub samples: usize,
    /// 参与拟合的决策里最大的 eval_ts（确定性，不读时钟）
    pub data_until_ts: Option<i64>,
}

/// 候选配置（库外工具产物或本模块 `build_candidate` 产物）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Candidate {
    pub format: String,
    pub candidate_id: String,
    pub base_version: String,
    pub version: String,
    pub created_from: CandidateSource,
    /// 完整 D.6 效应表（基线表 + 本候选变更）
    pub effects: IndexMap<String, EffectDef>,
    pub changed: Vec<ChangeEntry>,
    pub evidence: IndexMap<String, FitStat>,
    pub note: String,
}

/// 回放对比报告：同一批历史样本上旧配置 vs 候选配置的预测误差
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReplayReport {
    pub candidate_id: String,
    pub version: String,
    pub base_version: String,
    pub horizon_ms: i64,
    pub samples: usize,
    /// 参与对比的 (样本, 判据对象) 观测数
    pub observations: usize,
    pub mae_old: f64,
    pub mae_new: f64,
    /// 误差下降百分比（>0 表示新配置更贴合）
    pub improvement_pct: f64,
    /// 回放关：候选有变更且新配置 MAE 严格小于旧配置
    pub pass: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyResult {
    pub version: String,
    pub base_version: String,
    pub candidate_id: String,
    pub rows: usize,
    pub active: bool,
}

// ------------------------------------------------------------------ 样本收集

/// 取某点位在某时刻各判据对象的 x（只取主判据新鲜、对象齐全的派生结果）
fn x_at(conn: &Connection, ctx: &SiteContext, point: &str, t: i64) -> Result<Option<IndexMap<String, f64>>, String> {
    let readings = store::list_readings_window(conn, ctx.site_id(), t - LOOKBACK_MS, t)
        .map_err(|e| format!("读库失败: {e}"))?;
    if readings.is_empty() {
        return Ok(None);
    }
    let (_profile, dps, _opt) = pipeline::derive_all(&readings, ctx, t)?;
    let Some(dp) = dps.iter().find(|d| d.id == point) else { return Ok(None) };
    if !dp.primary_ok() || dp.objects.is_empty() {
        return Ok(None);
    }
    let mut map = IndexMap::new();
    for (code, spec) in &dp.objects {
        map.insert(code.clone(), spec.x);
    }
    Ok(Some(map))
}

/// 收集偏差样本：按决策时刻升序遍历该站点全部决策，取 `t0 = eval_ts` 与 `t1 = t0 + horizon_ms`
pub fn collect_samples(conn: &Connection, ctx: &SiteContext, horizon_ms: i64) -> Result<Vec<Sample>, String> {
    let mut decisions = store::list_decisions(conn, 100_000).map_err(|e| format!("读决策失败: {e}"))?;
    decisions.sort_by(|a, b| a.eval_ts.cmp(&b.eval_ts).then(a.decision_id.cmp(&b.decision_id)));
    let site_id = ctx.site_id().to_string();
    let mut out: Vec<Sample> = Vec::new();
    for d in &decisions {
        let Ok(sg) = serde_json::from_str::<Suggest>(&d.payload) else { continue };
        if sg.site_id != site_id {
            continue;
        }
        let measures: Vec<String> =
            sg.measures.iter().filter(|m| m.as_str() != "HANDOVER_VET").cloned().collect();
        if measures.is_empty() {
            continue;
        }
        let t0 = d.eval_ts;
        let t1 = t0 + horizon_ms;
        for pid in &ctx.points {
            let Some(x0) = x_at(conn, ctx, pid, t0)? else { continue };
            let Some(x1) = x_at(conn, ctx, pid, t1)? else { continue };
            for (code, &v0) in &x0 {
                let Some(&v1) = x1.get(code) else { continue };
                out.push(Sample {
                    decision_id: d.decision_id.clone(),
                    t0,
                    t1,
                    point: pid.clone(),
                    code: code.clone(),
                    x0: v0,
                    x1: v1,
                    measures: measures.clone(),
                });
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ 拟合 → 候选配置

fn bump_version(base: &str) -> String {
    // "QY-PC-1.0" → "QY-PC-1.1"（末段数字 +1；非数字则追加 .1）
    match base.rsplit_once('.') {
        Some((head, tail)) => match tail.parse::<u32>() {
            Ok(n) => format!("{head}.{}", n + 1),
            Err(_) => format!("{base}.1"),
        },
        None => format!("{base}.1"),
    }
}

fn fnv_hex(bytes: &[u8]) -> String {
    format!("{:016x}", pipeline::fnv1a64(bytes))
}

/// 基线效应表：库内有生效版本则用生效版本，否则用契约默认表
pub fn base_effects(conn: &Connection) -> Result<(String, IndexMap<String, EffectDef>), String> {
    let active = store::active_config_version(conn).map_err(|e| e.to_string())?;
    match store::active_effects(conn).map_err(|e| e.to_string())? {
        Some(eff) => Ok((active.unwrap_or_else(|| contract::profiles_version().to_string()), eff)),
        None => Ok((contract::profiles_version().to_string(), contract::effects().clone())),
    }
}

/// 生成候选配置（不落库；由 `--out` / web 回放 / 人工确认导入决定去留）
pub fn build_candidate(conn: &Connection, ctx: &SiteContext, horizon_ms: i64) -> Result<Candidate, String> {
    let (base_version, base_eff) = base_effects(conn)?;
    let samples = collect_samples(conn, ctx, horizon_ms)?;

    // 过原点最小二乘：按预测贡献比例归因观测变化
    let mut s_xx: IndexMap<String, f64> = IndexMap::new();
    let mut s_xy: IndexMap<String, f64> = IndexMap::new();
    let mut n: IndexMap<String, usize> = IndexMap::new();
    for s in &samples {
        // 该样本里所有措施对 s.code 的预测增量
        let mut per_qm: Vec<(String, f64)> = Vec::new();
        let mut total = 0.0;
        for m in &s.measures {
            if let Some(e) = base_eff.get(m) {
                if let Some(&d) = e.targets.get(&s.code) {
                    if d.abs() > 1e-12 {
                        per_qm.push((m.clone(), d));
                        total += d;
                    }
                }
            }
        }
        if per_qm.is_empty() || total.abs() < 1e-12 {
            continue;
        }
        let obs = s.x1 - s.x0;
        for (qm, d) in per_qm {
            let obs_qm = obs * d / total;
            *s_xx.entry(qm.clone()).or_insert(0.0) += d * d;
            *s_xy.entry(qm.clone()).or_insert(0.0) += d * obs_qm;
            *n.entry(qm).or_insert(0) += 1;
        }
    }

    let mut effects = base_eff.clone();
    let mut changed: Vec<ChangeEntry> = Vec::new();
    let mut evidence: IndexMap<String, FitStat> = IndexMap::new();
    for (qm, stat_n) in &n {
        let xx = s_xx.get(qm).copied().unwrap_or(0.0);
        let xy = s_xy.get(qm).copied().unwrap_or(0.0);
        let raw_scale = if xx > 1e-12 { xy / xx } else { 1.0 };
        let scale = raw_scale.clamp(SCALE_MIN, SCALE_MAX);
        evidence.insert(
            qm.clone(),
            FitStat { samples: *stat_n, scale: r4(scale), s_xx: r4(xx), s_xy: r4(xy) },
        );
        if *stat_n < MIN_SAMPLES || (scale - 1.0).abs() < MIN_CHANGE {
            continue;
        }
        let Some(old) = base_eff.get(qm) else { continue };
        let mut before = IndexMap::new();
        let mut after = IndexMap::new();
        let mut new_targets = IndexMap::new();
        for (code, &v) in &old.targets {
            before.insert(code.clone(), r4(v));
            let nv = r4(v * scale);
            after.insert(code.clone(), nv);
            new_targets.insert(code.clone(), nv);
        }
        effects.insert(qm.clone(), EffectDef { cost: old.cost, targets: new_targets });
        changed.push(ChangeEntry { qm: qm.clone(), scale: r4(scale), samples: *stat_n, before, after });
    }

    let decisions_used: Vec<&Sample> = samples.iter().collect();
    let n_decisions = {
        let mut ids: Vec<&str> = samples.iter().map(|s| s.decision_id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.len()
    };
    let data_until_ts = decisions_used.iter().map(|s| s.t0).max();
    let _ = decisions_used;
    let version = bump_version(&base_version);
    let created_from = CandidateSource {
        site: ctx.site.clone(),
        profile: ctx.profile.clone(),
        points: ctx.points.clone(),
        horizon_ms,
        decisions_used: n_decisions,
        samples: samples.len(),
        data_until_ts,
    };
    let mut c = Candidate {
        format: CANDIDATE_FORMAT.to_string(),
        candidate_id: String::new(),
        base_version: base_version.clone(),
        version: version.clone(),
        created_from,
        effects,
        changed,
        evidence,
        note: "候选配置：由历史「措施→实测变化」偏差样本拟合效应缩放；须回放对比证明贴合度提升并经人工确认导入（B5）".to_string(),
    };
    let canon = serde_json::to_string(&(&c.base_version, &c.version, c.created_from.data_until_ts, &c.changed))
        .unwrap_or_default();
    c.candidate_id = format!("CAND-{}", &fnv_hex(canon.as_bytes())[..12]);
    Ok(c)
}

// ------------------------------------------------------------------ 回放对比

/// 用同一批历史样本对比旧配置（基线/生效版本）与候选配置的预测 MAE
pub fn replay_candidate(
    conn: &Connection,
    ctx: &SiteContext,
    cand: &Candidate,
    horizon_ms: i64,
) -> Result<ReplayReport, String> {
    if cand.format != CANDIDATE_FORMAT {
        return Err(format!("候选配置格式不符: {}（需要 {CANDIDATE_FORMAT}）", cand.format));
    }
    let (base_version, old_eff) = base_effects(conn)?;
    let samples = collect_samples(conn, ctx, horizon_ms)?;
    let mut old_ae = 0.0;
    let mut new_ae = 0.0;
    let mut obs_n = 0usize;
    for s in &samples {
        let mut old_pred = 0.0;
        let mut new_pred = 0.0;
        let mut touched = false;
        for m in &s.measures {
            if let Some(e) = old_eff.get(m) {
                if let Some(&d) = e.targets.get(&s.code) {
                    old_pred += d;
                    touched = true;
                }
            }
            if let Some(e) = cand.effects.get(m) {
                if let Some(&d) = e.targets.get(&s.code) {
                    new_pred += d;
                    touched = true;
                }
            }
        }
        if !touched {
            continue;
        }
        let obs = s.x1 - s.x0;
        old_ae += (old_pred - obs).abs();
        new_ae += (new_pred - obs).abs();
        obs_n += 1;
    }
    let mae_old = if obs_n > 0 { old_ae / obs_n as f64 } else { 0.0 };
    let mae_new = if obs_n > 0 { new_ae / obs_n as f64 } else { 0.0 };
    let improvement_pct = if mae_old > 1e-12 { (mae_old - mae_new) / mae_old * 100.0 } else { 0.0 };
    let pass = obs_n > 0 && !cand.changed.is_empty() && mae_new + 1e-12 < mae_old;
    Ok(ReplayReport {
        candidate_id: cand.candidate_id.clone(),
        version: cand.version.clone(),
        base_version: base_version.clone(),
        horizon_ms,
        samples: samples.len(),
        observations: obs_n,
        mae_old: r4(mae_old),
        mae_new: r4(mae_new),
        improvement_pct: r4(improvement_pct),
        pass,
    })
}

// ------------------------------------------------------------------ 人工导入（写 config_log 新版本）

/// 生效候选配置：要求回放通过、版本未存在、基线版本与当前生效一致；append 新版本并置为生效
pub fn apply_candidate(
    conn: &Connection,
    cand: &Candidate,
    replay: &ReplayReport,
    actor: &str,
    ts: i64,
) -> Result<ApplyResult, String> {
    if cand.format != CANDIDATE_FORMAT {
        return Err(format!("候选配置格式不符: {}（需要 {CANDIDATE_FORMAT}）", cand.format));
    }
    if cand.changed.is_empty() {
        return Err("候选配置没有任何变更，拒绝导入".to_string());
    }
    if !replay.pass {
        return Err(format!(
            "回放未通过（MAE 旧 {} → 新 {}，需严格下降），拒绝导入",
            replay.mae_old, replay.mae_new
        ));
    }
    if replay.candidate_id != cand.candidate_id || replay.version != cand.version {
        return Err("回放报告与候选配置不匹配（candidate_id/version 不一致）".to_string());
    }
    let existing = store::config_version_entries(conn, &cand.version).map_err(|e| e.to_string())?;
    if !existing.is_empty() {
        return Err(format!("配置版本 {} 已存在（append-only 不覆盖旧版本）", cand.version));
    }
    let active = store::active_config_version(conn).map_err(|e| e.to_string())?;
    let cur_base = active.clone().unwrap_or_else(|| contract::profiles_version().to_string());
    if cand.base_version != cur_base {
        return Err(format!(
            "候选配置基于 {}，当前生效 {}；请基于最新版本重新生成候选配置",
            cand.base_version, cur_base
        ));
    }
    let mut rows = 0usize;
    let effects_json = serde_json::to_string(&cand.effects).map_err(|e| e.to_string())?;
    let replay_json = serde_json::to_string(replay).map_err(|e| e.to_string())?;
    let changed_json = serde_json::to_string(&cand.changed).map_err(|e| e.to_string())?;
    for (key, value) in [
        ("effects", effects_json.as_str()),
        ("base_version", cand.base_version.as_str()),
        ("candidate_id", cand.candidate_id.as_str()),
        ("changed", changed_json.as_str()),
        ("replay", replay_json.as_str()),
        ("note", cand.note.as_str()),
    ] {
        if store::append_config(conn, &cand.version, key, value, ts, actor).map_err(|e| e.to_string())? {
            rows += 1;
        }
    }
    store::set_meta(conn, "active_config_version", &cand.version).map_err(|e| e.to_string())?;
    Ok(ApplyResult {
        version: cand.version.clone(),
        base_version: cand.base_version.clone(),
        candidate_id: cand.candidate_id.clone(),
        rows,
        active: true,
    })
}

/// 某配置版本是否可用于回放（v0.2 只保留历史版本快照；旧版本回放按版本读取 `config_log`）
pub fn version_effects(conn: &Connection, version: &str) -> Result<Option<IndexMap<String, EffectDef>>, String> {
    let entries = store::config_version_entries(conn, version).map_err(|e| e.to_string())?;
    for (k, v) in entries {
        if k == "effects" {
            return Ok(serde_json::from_str(&v).ok());
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::derive::codes;
    use crate::ingest::Reading;
    use crate::store;

    const T0: i64 = 1_784_093_400_000; // 2026-07-15 13:30 +08:00
    const STEP: i64 = 30 * 60 * 1000;

    fn hot_readings(ts: i64, dry_bulb: f64) -> Vec<Reading> {
        vec![
            Reading::sample("DF01", "P1", codes::DRY_BULB, ts, dry_bulb, 0),
            Reading::sample("DF01", "P1", codes::RH, ts, 80.0, 0),
            Reading::sample("DF01", "P1", codes::WIND_SPEED, ts, 0.2, 0),
            Reading::sample("DF01", "P1", codes::SOLAR_RAD, ts, 300.0, 0),
            Reading::sample("DF01", "P1", codes::GAS_NH3, ts, 8.0, 0),
        ]
    }

    fn setup_db() -> Connection {
        let conn = store::open_in_memory().unwrap();
        // 5 个时刻，每 30 min 干球降 1℃ → 观测变化小于先验预测
        for k in 0..5i64 {
            let ts = T0 + k * STEP;
            for r in hot_readings(ts, 30.0 - k as f64) {
                store::insert_reading(&conn, &r).unwrap();
            }
        }
        conn
    }

    fn ctx() -> SiteContext {
        SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"])
    }

    #[test]
    fn flywheel_fits_candidate_and_replay_passes() {
        let conn = setup_db();
        let c = ctx();
        for k in 0..4i64 {
            let out = pipeline::run_cycle(&conn, &c, T0 + k * STEP).unwrap();
            assert!(out.suggest.is_some(), "t={k}");
        }
        let samples = collect_samples(&conn, &c, STEP).unwrap();
        assert!(!samples.is_empty(), "应有偏差样本");
        let cand = build_candidate(&conn, &c, STEP).unwrap();
        assert_eq!(cand.format, CANDIDATE_FORMAT);
        assert_eq!(cand.base_version, "QY-PC-1.1"); // 12-20 标定后契约版本 QY-PC-1.1
        assert_eq!(cand.version, "QY-PC-1.2");
        assert!(!cand.changed.is_empty(), "应拟合出至少一个措施缩放: {:?}", cand.evidence);
        // 观测降温 1℃ < 先验预测 → 缩放 < 1
        for ch in &cand.changed {
            assert!(ch.scale < 1.0, "{} scale={}", ch.qm, ch.scale);
            assert!(ch.samples >= MIN_SAMPLES);
        }
        let rep = replay_candidate(&conn, &c, &cand, STEP).unwrap();
        assert!(rep.pass, "{rep:?}");
        assert!(rep.mae_new < rep.mae_old, "新配置应更贴合: {rep:?}");
        assert!(rep.improvement_pct > 0.0);
    }

    #[test]
    fn apply_requires_passing_replay_and_bumps_active_version() {
        let conn = setup_db();
        let c = ctx();
        for k in 0..4i64 {
            pipeline::run_cycle(&conn, &c, T0 + k * STEP).unwrap();
        }
        let cand = build_candidate(&conn, &c, STEP).unwrap();
        let rep = replay_candidate(&conn, &c, &cand, STEP).unwrap();
        // 未过回放关 → 拒绝
        let mut bad = rep.clone();
        bad.pass = false;
        assert!(apply_candidate(&conn, &cand, &bad, "tester", T0).is_err());
        // 通过 → 生效
        let res = apply_candidate(&conn, &cand, &rep, "tester", T0).unwrap();
        assert_eq!(res.version, "QY-PC-1.2");
        assert!(res.active && res.rows >= 5);
        assert_eq!(store::active_config_version(&conn).unwrap().as_deref(), Some("QY-PC-1.2"));
        // 重复导入同版本 → 拒绝（append-only）
        assert!(apply_candidate(&conn, &cand, &rep, "tester", T0).is_err());
        // 旧版本快照仍可读（回放旧版本）
        let old = version_effects(&conn, "QY-PC-1.2").unwrap().unwrap();
        assert_eq!(old["QM01"].targets["M_HSI"], cand.effects["QM01"].targets["M_HSI"]);
        // 新配置下跑管线：suggest.config_version 变为新版本、expected basis 说明来自飞轮标定
        let out = pipeline::run_cycle(&conn, &c, T0 + 4 * STEP).unwrap();
        let sg = out.suggest.unwrap();
        assert_eq!(sg.config_version, "QY-PC-1.2");
        assert!(sg.expected.iter().all(|e| e.basis.contains("飞轮标定配置")), "{:?}", sg.expected);
        let _ = rep;
    }
}
