//! 指令-效果核验（设计稿 §7.6 / 第 8.3 节）：影子指令的「预测」对「后续实测」。
//!
//! 口径（先读设计稿 §7.6 的四条输出通路）：
//!   * 预测来自 `Suggest.expected[]`（D.6 措施效应，整组措施跨点位取 worst 后的
//!     `r_after`），**不是单条 QM 的预测**——一条决策可能有多条影子指令，但
//!     expected 只有一组。故核验粒度 = 决策 × 判据 code，不硬拆到单条指令。
//!   * 实测用 `t1 = eval_ts + horizon` 时刻对同一档案重新 derive，按 code 取
//!     跨点位 worst r（与 expected 的 worst 口径对齐）。基线 `r_before` 取 t0。
//!   * 影子模式 `executed=false`，指令**没有真发**，因此「没生效」只能判为
//!     「预测与实测不符」，**不得推断「风机没转」**——那是设备自报/真控阶段
//!     （v0.4）才有证据的归因（设计稿 §8.3 防狼来了）。
//!   * 不可判（缺 t1 读数 / code 不在档案 / 无措施）进 `reason`，不静默通过。
//!
//! 纯函数 `verdict` 与 I/O 收集 `collect` 分离：前者零依赖可单测，后者复用
//! `flywheel::collect_samples` 的取数路径（同一 horizon、同一 derive 口径）。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::core::decide;
use crate::core::num::r4;
use crate::core::suggest::Suggest;
use crate::store;

/// 容差：r 的舍入到 4 位后再比，容 1e-4（与 T1 r 容差同量级，避免浮点噪声误判）
pub const R_TOL: f64 = 1e-4;

/// 核验结论
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectVerdict {
    /// 实测 r ≤ 预测 r：效应达到或超过预测
    Achieved,
    /// 实测 r 下降但未达预测（0 < 实际降幅 < 预测降幅）
    Partial,
    /// 实测 r 未降或反升：预测与实测不符（**不推断设备故障**）
    NotAchieved,
    /// 证据不足（缺 t1 读数 / 无措施 / code 不在档案），不可判
    Insufficient,
}

impl EffectVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            EffectVerdict::Achieved => "achieved",
            EffectVerdict::Partial => "partial",
            EffectVerdict::NotAchieved => "not_achieved",
            EffectVerdict::Insufficient => "insufficient",
        }
    }
}

/// 单条（决策 × 判据 code）核验记录
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EffectCheck {
    pub decision_id: String,
    pub qyd_id: String,
    pub code: String,
    /// 决策时刻 measured r（t0，跨点 worst）
    pub r_before: f64,
    /// 建议预测 r_after（D.6）
    pub r_pred: f64,
    /// 复测时刻 measured r（t1，跨点 worst）
    pub r_actual: f64,
    pub verdict: EffectVerdict,
    /// 不可判原因（verdict=Insufficient 时必填）
    pub reason: Option<String>,
    /// 证据来源：两条 derive 的时刻
    pub t0: i64,
    pub t1: i64,
}

/// 纯判定：比较 `r_before → r_pred`（预测降幅）与 `r_before → r_actual`（实际降幅）。
///
/// * 预测本身没下降（`r_pred ≥ r_before − R_TOL`）→ 不是有效措施预测，判 `Insufficient`
/// * `r_actual ≤ r_pred + R_TOL` → `Achieved`
/// * `r_actual < r_before − R_TOL` → `Partial`（确实降了但没到预测）
/// * 其余 → `NotAchieved`
pub fn verdict(r_before: f64, r_pred: f64, r_actual: f64) -> EffectVerdict {
    if !r_before.is_finite() || !r_pred.is_finite() || !r_actual.is_finite() {
        return EffectVerdict::Insufficient;
    }
    if r_pred >= r_before - R_TOL {
        return EffectVerdict::Insufficient;
    }
    if r_actual <= r_pred + R_TOL {
        EffectVerdict::Achieved
    } else if r_actual < r_before - R_TOL {
        EffectVerdict::Partial
    } else {
        EffectVerdict::NotAchieved
    }
}

/// 映射核验结论到 D.7.2 outcome，供已有 `state::apply_validation` 接线：
/// achieved → pass / partial → partial / not_achieved → fail / insufficient → None（不推进状态）。
///
/// 注意：这只是**旁证路径**，不替代 `validation_from_after(case)` 的单据复测判据；
/// 后者才是 7 单金标准使用的口径。设计稿 §7.6 第 4 条所说的「进 D.7.2」即此处。
pub fn validation_hint(v: EffectVerdict) -> Option<&'static str> {
    match v {
        EffectVerdict::Achieved => Some("pass"),
        EffectVerdict::Partial => Some("partial"),
        EffectVerdict::NotAchieved => Some("fail"),
        EffectVerdict::Insufficient => None,
    }
}

/// 从库里收集核验记录：对每个含 expected 的决策，取 t0/t1 两次 derive 的跨点 worst r。
///
/// 只读、确定性：horizon 显式传入，不读系统时钟。缺 t1 数据时不伪造，产出
/// `Insufficient` 记录并写明原因（不静默丢弃，对应「不可计算项显式列出」）。
pub fn collect(
    conn: &rusqlite::Connection,
    ctx: &crate::pipeline::SiteContext,
    horizon_ms: i64,
) -> Result<Vec<EffectCheck>, String> {
    let mut decisions = store::list_decisions(conn, 100_000).map_err(|e| format!("读决策失败: {e}"))?;
    decisions.sort_by(|a, b| a.eval_ts.cmp(&b.eval_ts).then(a.decision_id.cmp(&b.decision_id)));
    let site_id = ctx.site_id();
    let mut out = Vec::new();

    for d in &decisions {
        let Ok(sg) = serde_json::from_str::<Suggest>(&d.payload) else { continue };
        if sg.site_id != site_id || sg.expected.is_empty() {
            continue;
        }
        let t0 = d.eval_ts;
        let t1 = t0 + horizon_ms;
        let w0 = worst_r_at(conn, ctx, t0)?;
        let w1 = worst_r_at(conn, ctx, t1)?;
        for exp in &sg.expected {
            let (r_before, r_actual, reason) = match (&w0, &w1) {
                (Some(a), Some(b)) => match (a.get(&exp.code), b.get(&exp.code)) {
                    (Some(&rb), Some(&ra)) => (rb, ra, None),
                    _ => (0.0, 0.0, Some(format!("判据 {} 不在档案派生结果中", exp.code))),
                },
                (None, _) => (0.0, 0.0, Some(format!("t0={t0} 无可评读数"))),
                (_, None) => (0.0, 0.0, Some(format!("t1={t1} 无可评读数（horizon={horizon_ms}ms）"))),
            };
            let v = if reason.is_some() {
                EffectVerdict::Insufficient
            } else {
                verdict(r_before, exp.r_after, r_actual)
            };
            let reason = if v == EffectVerdict::Insufficient && reason.is_none() {
                Some(format!("预测未下降（r_pred={} ≥ r_before={}），非有效措施预测", exp.r_after, r_before))
            } else {
                reason
            };
            out.push(EffectCheck {
                decision_id: d.decision_id.clone(),
                qyd_id: d.qyd_id.clone(),
                code: exp.code.clone(),
                r_before: r4(r_before),
                r_pred: r4(exp.r_after),
                r_actual: r4(r_actual),
                verdict: v,
                reason,
                t0,
                t1,
            });
        }
    }
    Ok(out)
}

/// 取某时刻全部点位的判据 code → worst r（与 suggest 的 before_worst/after_worst 同口径）
fn worst_r_at(
    conn: &rusqlite::Connection,
    ctx: &crate::pipeline::SiteContext,
    t: i64,
) -> Result<Option<indexmap::IndexMap<String, f64>>, String> {
    let readings = store::list_readings_window(conn, ctx.site_id(), t - crate::pipeline::LOOKBACK_MS, t)
        .map_err(|e| format!("读库失败: {e}"))?;
    if readings.is_empty() {
        return Ok(None);
    }
    let (_profile, points, _opt) = crate::pipeline::derive_all(&readings, ctx, t)?;
    let mut worst: indexmap::IndexMap<String, f64> = indexmap::IndexMap::new();
    let mut any_fresh = false;
    for dp in &points {
        if !dp.primary_ok() || dp.objects.is_empty() {
            continue;
        }
        any_fresh = true;
        for (code, spec) in &dp.objects {
            let r = decide::r_of(spec);
            worst.entry(code.clone())
                .and_modify(|v| { if r > *v { *v = r; } })
                .or_insert(r);
        }
    }
    if any_fresh { Ok(Some(worst)) } else { Ok(None) }
}

/// 核验报告：决策级汇总 + 逐 code 明细
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EffectReport {
    pub decisions: usize,
    pub achieved: usize,
    pub partial: usize,
    pub not_achieved: usize,
    pub insufficient: usize,
    pub checks: Vec<EffectCheck>,
}

pub fn summarize(checks: Vec<EffectCheck>) -> EffectReport {
    let mut rep = EffectReport {
        decisions: 0, achieved: 0, partial: 0, not_achieved: 0, insufficient: 0, checks: Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    for c in &checks {
        seen.insert(c.decision_id.clone());
        match c.verdict {
            EffectVerdict::Achieved => rep.achieved += 1,
            EffectVerdict::Partial => rep.partial += 1,
            EffectVerdict::NotAchieved => rep.not_achieved += 1,
            EffectVerdict::Insufficient => rep.insufficient += 1,
        }
    }
    rep.decisions = seen.len();
    rep.checks = checks;
    rep
}

/// 核验记录落 `device_events`（status=`effect_check`，rule_id=`D.7.6-effect-check`）。
/// 由 CLI/调用方显式触发，不在 pipeline 内自动写——t1 在未来，核验必然是事后动作。
pub fn record(conn: &rusqlite::Connection, checks: &[EffectCheck]) -> Result<usize, String> {
    // 幂等：同一次（决策 × code × t0 × t1）核验只留一条证据。重复执行 --record
    // 不应把同一份旁证堆进 append-only 的 device_events（B2）。
    let existing: HashSet<(String, String, i64, i64)> = store::list_device_events(conn)
        .map_err(|e| format!("读核验留痕失败: {e}"))?
        .into_iter()
        .filter(|(_, _, _, status, _, _)| status == "effect_check")
        .filter_map(|(_, _, _, _, _, evidence)| {
            let c: EffectCheck = serde_json::from_str(&evidence?).ok()?;
            Some((c.decision_id, c.code, c.t0, c.t1))
        })
        .collect();
    let mut n = 0;
    for c in checks {
        let key = (c.decision_id.clone(), c.code.clone(), c.t0, c.t1);
        if existing.contains(&key) {
            continue;
        }
        let device = format!("effect_check:{}", c.code);
        let ev = serde_json::to_string(c).map_err(|e| e.to_string())?;
        store::insert_device_event(conn, &device, c.t1, "effect_check",
            Some("D.7.6-effect-check"), &ev).map_err(|e| format!("写核验留痕失败: {e}"))?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_three_outcomes_and_insufficient() {
        // 预测 1.42 → 0.28（降 1.14）
        assert_eq!(verdict(1.42, 0.28, 0.20), EffectVerdict::Achieved); // 实测优于预测
        assert_eq!(verdict(1.42, 0.28, 0.28), EffectVerdict::Achieved); // 恰达预测（含容差）
        assert_eq!(verdict(1.42, 0.28, 0.90), EffectVerdict::Partial);  // 降了但没到预测
        assert_eq!(verdict(1.42, 0.28, 1.42), EffectVerdict::NotAchieved); // 没降
        assert_eq!(verdict(1.42, 0.28, 1.60), EffectVerdict::NotAchieved); // 反升
        // 预测本身没降 → 不是有效措施预测，不可判
        assert_eq!(verdict(1.42, 1.42, 0.20), EffectVerdict::Insufficient);
        assert_eq!(verdict(1.42, 1.60, 0.20), EffectVerdict::Insufficient);
        assert_eq!(verdict(f64::NAN, 0.28, 0.20), EffectVerdict::Insufficient);
    }

    #[test]
    fn validation_hint_maps_to_d72_outcomes() {
        assert_eq!(validation_hint(EffectVerdict::Achieved), Some("pass"));
        assert_eq!(validation_hint(EffectVerdict::Partial), Some("partial"));
        assert_eq!(validation_hint(EffectVerdict::NotAchieved), Some("fail"));
        assert_eq!(validation_hint(EffectVerdict::Insufficient), None);
        // 旁证可直接喂给已有状态机
        let (st, f) = crate::state::apply_validation(
            crate::state::TicketState::InProgress,
            validation_hint(EffectVerdict::Achieved).unwrap(), 0, 2);
        assert_eq!(st, crate::state::TicketState::Verified);
        assert_eq!(f, 0);
    }

    #[test]
    fn collect_from_db_and_record_evidence() {
        use crate::core::derive::codes;
        use crate::ingest::Reading;
        use crate::pipeline::{self, SiteContext};
        use crate::store;

        const T0: i64 = 1_784_093_400_000;
        const STEP: i64 = 30 * 60 * 1000;
        let conn = store::open_in_memory().unwrap();
        // 5 个时刻，干球每 30 min 降 1℃ → 实际降温小于先验预测
        for k in 0..5i64 {
            let ts = T0 + k * STEP;
            for r in [
                Reading::sample("DF01", "P1", codes::DRY_BULB, ts, 30.0 - k as f64, 0),
                Reading::sample("DF01", "P1", codes::RH, ts, 80.0, 0),
                Reading::sample("DF01", "P1", codes::WIND_SPEED, ts, 0.2, 0),
                Reading::sample("DF01", "P1", codes::SOLAR_RAD, ts, 300.0, 0),
                Reading::sample("DF01", "P1", codes::GAS_NH3, ts, 8.0, 0),
            ] {
                store::insert_reading(&conn, &r).unwrap();
            }
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        for k in 0..4 {
            assert!(pipeline::run_cycle(&conn, &ctx, T0 + k * STEP).unwrap().suggest.is_some());
        }
        let checks = collect(&conn, &ctx, STEP).unwrap();
        assert!(!checks.is_empty(), "应有核验记录");
        assert!(checks.iter().all(|c| c.t1 == c.t0 + STEP));
        // 不可判项必须写明 reason
        for c in checks.iter().filter(|c| c.verdict == EffectVerdict::Insufficient) {
            assert!(c.reason.is_some(), "{} 缺 reason", c.code);
        }
        let before = store::list_device_events(&conn).unwrap().len();
        let n = record(&conn, &checks).unwrap();
        assert_eq!(n, checks.len());
        let evs = store::list_device_events(&conn).unwrap();
        assert_eq!(evs.len(), before + n);
        assert!(evs.iter().any(|e| e.3 == "effect_check" && e.4.as_deref() == Some("D.7.6-effect-check")));
        // 同参数重复 --record 只留一份证据（B2 幂等）
        assert_eq!(record(&conn, &checks).unwrap(), 0);
        assert_eq!(store::list_device_events(&conn).unwrap().len(), before + n);
    }

    #[test]
    fn summarize_counts_decisions_not_checks() {
        let mk = |id: &str, v: EffectVerdict| EffectCheck {
            decision_id: id.into(), qyd_id: "Q".into(), code: "M_HSI".into(),
            r_before: 1.0, r_pred: 0.2, r_actual: 0.1, verdict: v, reason: None, t0: 0, t1: 1,
        };
        let rep = summarize(vec![
            mk("D1", EffectVerdict::Achieved), mk("D1", EffectVerdict::Partial),
            mk("D2", EffectVerdict::NotAchieved), mk("D3", EffectVerdict::Insufficient),
        ]);
        assert_eq!(rep.decisions, 3);
        assert_eq!((rep.achieved, rep.partial, rep.not_achieved, rep.insufficient), (1, 1, 1, 1));
    }
}
