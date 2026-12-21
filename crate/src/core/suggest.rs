//! 措施生成与结构化建议（§7.5 D.6 / §8.1）
//!
//! 已实现：
//!   * 副作用约束过滤（QM03 高湿禁加湿、QM14/QM15 仅水介质）、设备故障过滤
//!   * 算法 selector 查表、suggest JSON 结构（§8.1 字段齐全）
//!   * `plan_measures`：D.6 贪心选措施——按「单位成本降低的正 r」贪心，耦合重算 r（效应系数
//!     来自 `contract/qy_effects.json`，**演示先验 ◇D，未本地标定**），副作用检查，满足 D.7.2
//!     （各位置 r≤0）即停，无可行解则开 HANDOVER_VET；`expected` 写措施后各象 r 预测 + 依据
//!   * 简化（诚实声明）：位置权重 n_x 用均匀权重（契约无逐点位 n_animals）；效应为加性演示系数

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::contract::{self, Case, IssueRule, ObjSpec, PointSpec};
use crate::core::decide::{self, r_of, Computed};
use crate::core::num::r4;
use crate::core::theory as T;

/// 现场上下文（决定副作用约束是否触发）
#[derive(Debug, Clone, Default)]
pub struct MeasureContext {
    pub medium: String,
    pub rh: Option<f64>,
    pub t_c: Option<f64>,
    pub winter: bool,
    /// 当前 `Fault` 的设备 id / 所挂点位（骨架：与 QM 的依赖映射待契约补）
    pub fault_devices: Vec<String>,
    pub data_freshness: Option<String>,
    /// D.6 预算上限（相对单位成本之和）；None = 不设上限（仍满足 D.7.2 即停）
    pub budget: Option<f64>,
    /// expected 的依据说明；None → 默认「◇ 演示先验 qy_effects.json（未本地标定）」
    /// （导入经飞轮标定的配置版本时由 pipeline 传入对应说明）
    pub effects_basis: Option<String>,
}

impl MeasureContext {
    pub fn air() -> Self {
        MeasureContext { medium: "air".to_string(), data_freshness: Some("fresh".to_string()), ..Default::default() }
    }
}

/// 副作用 / 适用性过滤：返回 `None` 表示允许，`Some(reason)` 表示被拦下
pub fn measure_block_reason(code: &str, ctx: &MeasureContext) -> Option<&'static str> {
    match code {
        "QM03" => match (ctx.rh, ctx.t_c) {
            (Some(rh), Some(t)) if rh > 80.0 && t > 25.0 => Some("RH>80%且T>25°C禁用蒸发冷却"),
            _ => None,
        },
        "QM14" | "QM15" => {
            if ctx.medium == "water" {
                None
            } else {
                Some("仅适用水介质")
            }
        }
        _ => None,
    }
}

pub fn measure_allowed(code: &str, ctx: &MeasureContext) -> bool {
    measure_block_reason(code, ctx).is_none()
}

/// 算法空间 selector（§7.4，骨架）：medium × cluster → (algorithm_id, version)
/// 正式版按契约配置表驱动；此处给两个演示分支。
pub fn selector(medium: &str, _cluster: &str) -> (&'static str, &'static str) {
    match medium {
        "water" => ("water.do_band", "1.0.0"),
        _ => ("air.mhsi", "1.0.0"),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExpectedEffect {
    pub code: String,
    pub r_after: f64,
    pub basis: String,
    pub grade: String,
}

/// D.6 措施生成结果
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MeasurePlan {
    /// 贪心选出的 QM 措施（按选中顺序；无解时末尾追加 HANDOVER_VET）
    pub measures: Vec<String>,
    pub expected: Vec<ExpectedEffect>,
    pub side_check: Vec<String>,
    /// 无可行解：开 HANDOVER_VET（不自行下诊断，转交兽医/Φ₁）
    pub handover: bool,
    /// 已用相对单位成本
    pub budget_used: f64,
}

/// 物理量非负/范围截断（效应叠加后不出现负风速、RH>100% 等非物理值）
fn clamp_x(code: &str, x: f64) -> f64 {
    match code {
        "wind" | "RL" | "NH3" | "NH3N" | "dust" | "DO" | "flow" | "Tw" => x.max(0.0),
        "RH" => x.clamp(0.0, 100.0),
        "pH" => x.clamp(0.0, 14.0),
        _ => x,
    }
}

struct WorkObj {
    code: String,
    spec: ObjSpec,
    x: f64,
    r: f64,
}

impl WorkObj {
    fn recompute(&mut self) {
        let mut spec = self.spec.clone();
        spec.x = self.x;
        self.r = r_of(&spec);
    }
}

/// 正 r 之和：> 0 表示尚有位置 level ≥ 2（未达 D.7.2 达标线）
fn need(objs: &[WorkObj]) -> f64 {
    objs.iter().map(|o| o.r.max(0.0)).sum()
}

/// 应用一个措施的效应（就地更新 x 与 r），返回 (降低的正 r 总量, 受影响的对象数)
fn apply_effect(objs: &mut [WorkObj], eff: &contract::EffectDef) -> (f64, usize) {
    let mut gain = 0.0;
    let mut touched = 0usize;
    for o in objs.iter_mut() {
        if let Some(&delta) = eff.targets.get(&o.code) {
            let before = o.r.max(0.0);
            o.x = clamp_x(&o.code, o.x + delta);
            o.recompute();
            gain += before - o.r.max(0.0);
            touched += 1;
        }
    }
    (gain, touched)
}

/// 只模拟不落地：返回若施加该措施能降低的正 r 总量
fn simulate_effect(objs: &[WorkObj], eff: &contract::EffectDef) -> f64 {
    let mut gain = 0.0;
    for o in objs {
        if let Some(&delta) = eff.targets.get(&o.code) {
            let mut spec = o.spec.clone();
            spec.x = clamp_x(&o.code, o.x + delta);
            let r_after = r_of(&spec);
            gain += o.r.max(0.0) - r_after.max(0.0);
        }
    }
    gain
}

/// 设备故障过滤：风机类故障时排除通风类措施（QM02 / QM05）
fn fault_blocked(code: &str, ctx: &MeasureContext) -> bool {
    matches!(code, "QM02" | "QM05") && ctx.fault_devices.iter().any(|d| d == "fan")
}

/// D.6 方案生成（贪心）：
/// 1. 取全部位置对象当前 r（`points` 带 x/tau/dc，纯函数重算）；
/// 2. 候选 = 措施库中过副作用/设备闸门者；按「单位成本降低的正 r」贪心选；
/// 3. 每次施加效应后耦合重算 r（加性演示系数，物理量截断）；
/// 4. 正 r 之和为 0（各位置 r≤0，即 D.7.2 达标）即停；预算耗尽或无正收益候选即止；
/// 5. 仍不达标 → 无可行解，追加 HANDOVER_VET（不自行下诊断）。
/// 位置权重用均匀权重（契约无逐点位 n_animals；见模块头简化声明）。
pub fn plan_measures(points: &[PointSpec], ctx: &MeasureContext) -> MeasurePlan {
    plan_measures_with_effects(points, ctx, contract::effects())
}

/// 同 `plan_measures`，但效应表由调用方显式传入（pipeline 用库内当前生效版本覆盖契约默认表）
pub fn plan_measures_with_effects(
    points: &[PointSpec],
    ctx: &MeasureContext,
    effects: &IndexMap<String, contract::EffectDef>,
) -> MeasurePlan {
    let mut objs: Vec<WorkObj> = Vec::new();
    let mut before_worst: IndexMap<String, f64> = IndexMap::new();
    for pt in points {
        for (code, spec) in &pt.objects {
            let r = r_of(spec);
            let w = WorkObj { code: code.clone(), spec: spec.clone(), x: spec.x, r };
            before_worst
                .entry(code.clone())
                .and_modify(|v| {
                    if r > *v {
                        *v = r;
                    }
                })
                .or_insert(r);
            objs.push(w);
        }
    }

    let mut side_check: Vec<String> = Vec::new();
    let mut chosen: Vec<String> = Vec::new();
    let mut budget_used = 0.0;
    let budget = ctx.budget.unwrap_or(f64::INFINITY);

    // 候选：效应表里的全部 QM 措施，先过副作用/设备闸门
    let mut candidates: Vec<String> = Vec::new();
    for (code, eff) in effects {
        if let Some(reason) = measure_block_reason(code, ctx) {
            // 只记「本来有正收益」却被拦下的措施，避免噪音
            if simulate_effect(&objs, eff) > 1e-12 {
                side_check.push(format!("{code} 已拦截：{reason}"));
            }
            continue;
        }
        if fault_blocked(code, ctx) {
            continue;
        }
        candidates.push(code.clone());
    }
    if ctx.fault_devices.iter().any(|d| d == "fan") {
        side_check.push("设备故障：通风类措施已排除，改推报修 + 应急措施".to_string());
    }

    // 贪心主循环
    loop {
        if need(&objs) <= 1e-12 {
            break;
        }
        let mut best: Option<(usize, f64)> = None; // (候选下标, score=gain/cost)
        for (i, code) in candidates.iter().enumerate() {
            if chosen.contains(code) {
                continue;
            }
            let eff = effects.get(code).expect("候选必在效应表");
            if budget_used + eff.cost > budget + 1e-12 {
                continue;
            }
            let gain = simulate_effect(&objs, eff);
            if gain <= 1e-12 {
                continue;
            }
            let score = gain / eff.cost;
            // 并列时取先出现者（效应表顺序稳定，保证确定性）
            if best.map_or(true, |(_, bs)| score > bs + 1e-12) {
                best = Some((i, score));
            }
        }
        let Some((i, _)) = best else { break };
        let code = candidates[i].clone();
        let eff = effects.get(&code).expect("候选必在效应表");
        let _ = apply_effect(&mut objs, eff);
        budget_used += eff.cost;
        chosen.push(code);
    }

    if ctx.winter && chosen.iter().any(|c| c == "QM02") {
        side_check.push("QM02 冬季防贼风".to_string());
    }

    // 无可行解：仍存在 r>0（某位置 level ≥2）→ 转交兽医/Φ₁，不自行下诊断
    let handover = need(&objs) > 1e-12;
    let mut measures = chosen;
    if handover {
        measures.push("HANDOVER_VET".to_string());
        side_check.push("无可行解：按 D.6 第 5 步开 HANDOVER_VET 转交兽医（不自行下诊断）".to_string());
    }

    // expected：各对象 code 的最差 r 措施后预测（只列有变化的 code）
    let mut after_worst: IndexMap<String, f64> = IndexMap::new();
    for o in &objs {
        after_worst
            .entry(o.code.clone())
            .and_modify(|v| {
                if o.r > *v {
                    *v = o.r;
                }
            })
            .or_insert(o.r);
    }
    let mut expected: Vec<ExpectedEffect> = Vec::new();
    for (code, r_before) in &before_worst {
        if let Some(&r_after) = after_worst.get(code) {
            if (r_after - r_before).abs() > 1e-9 {
                expected.push(ExpectedEffect {
                    code: code.clone(),
                    r_after: r4(r_after),
                    basis: ctx
                        .effects_basis
                        .clone()
                        .unwrap_or_else(|| "◇ 演示先验 qy_effects.json（未本地标定）".to_string()),
                    grade: "D".to_string(),
                });
            }
        }
    }

    MeasurePlan { measures, expected, side_check, handover, budget_used }
}

/// 结构化决策建议（§8.1）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Suggest {
    pub qyd_id: String,
    pub decision_id: String,
    pub ts: i64,
    pub site_id: String,
    pub state: String,
    /// single / env_downgrade_followup
    pub track: String,
    pub parent_id: Option<String>,
    pub algorithm_id: String,
    pub algorithm_version: String,
    pub config_version: String,
    pub grade: Option<String>,
    pub manual_review_required: bool,
    pub level_calc: u8,
    pub level_group_issued: u8,
    pub issue_rules: Vec<IssueRule>,
    #[serde(rename = "S_QY")]
    pub s_qy: f64,
    #[serde(rename = "G")]
    pub g: IndexMap<String, f64>,
    pub triggers: Vec<String>,
    pub measures: Vec<String>,
    pub expected: Vec<ExpectedEffect>,
    pub side_check: Vec<String>,
    pub data_freshness: String,
    pub boundary: String,
}

pub const BOUNDARY: &str = "环境建议，不作用于动物；非诊断非处方";

/// 由判级结果组装 suggest（原口径：措施沿用判级结果并过副作用/设备闸门；expected 为空）
pub fn build_suggest(
    computed: &Computed,
    case: &Case,
    ctx: &MeasureContext,
    decision_id: &str,
    ts: i64,
    state: &str,
    track: &str,
    parent_id: Option<&str>,
) -> Suggest {
    assemble_suggest(computed, case, ctx, None, decision_id, ts, state, track, parent_id)
}

/// 带 D.6 措施计划的 suggest：measures / expected / side_check 来自 `plan_measures`
pub fn build_suggest_planned(
    computed: &Computed,
    case: &Case,
    ctx: &MeasureContext,
    decision_id: &str,
    ts: i64,
    state: &str,
    track: &str,
    parent_id: Option<&str>,
) -> (Suggest, MeasurePlan) {
    build_suggest_planned_with_effects(computed, case, ctx, contract::effects(), decision_id, ts, state, track, parent_id)
}

/// 同 `build_suggest_planned`，效应表显式传入（生效配置版本覆盖时用）
#[allow(clippy::too_many_arguments)]
pub fn build_suggest_planned_with_effects(
    computed: &Computed,
    case: &Case,
    ctx: &MeasureContext,
    effects: &IndexMap<String, contract::EffectDef>,
    decision_id: &str,
    ts: i64,
    state: &str,
    track: &str,
    parent_id: Option<&str>,
) -> (Suggest, MeasurePlan) {
    let plan = match (computed, case.points.as_ref()) {
        (Computed::Simple(_), Some(pts)) => plan_measures_with_effects(pts, ctx, effects),
        _ => {
            // 轮次型（EX-07）：无位置对象，沿用判级措施，不伪造 expected
            let measures = computed
                .measure_codes()
                .into_iter()
                .filter(|c| measure_allowed(c, ctx))
                .collect();
            MeasurePlan { measures, expected: Vec::new(), side_check: Vec::new(), handover: false, budget_used: 0.0 }
        }
    };
    let sg = assemble_suggest(computed, case, ctx, Some(&plan), decision_id, ts, state, track, parent_id);
    (sg, plan)
}

fn assemble_suggest(
    computed: &Computed,
    case: &Case,
    ctx: &MeasureContext,
    plan: Option<&MeasurePlan>,
    decision_id: &str,
    ts: i64,
    state: &str,
    track: &str,
    parent_id: Option<&str>,
) -> Suggest {
    let meta = computed.meta();
    let (algo_id, algo_ver) = selector(&meta.medium, &meta.cluster);
    let level_calc = computed.level_group_calc();
    let level_issued = computed.level_group_issued();

    // G：按象归组取 g_component（骨架映射，正式版按算法空间输出）
    let mut groups: IndexMap<&str, Vec<f64>> = IndexMap::new();
    for k in ["heat", "wind", "rad", "humid"] {
        groups.insert(k, Vec::new());
    }
    let mut triggers: Vec<String> = Vec::new();
    if let Computed::Simple(p) = computed {
        for pt in &p.points {
            for (code, o) in &pt.objects {
                let quad = match code.as_str() {
                    "M_HSI" | "grad" | "Tw" | "cold" => "heat",
                    "wind" | "flow" => "wind",
                    "RL" => "rad",
                    _ => "humid",
                };
                groups.get_mut(quad).unwrap().push(o.r);
                if o.r > 0.0 {
                    triggers.push(format!("{code} r={:+.2}", o.r));
                }
            }
        }
    }
    let mut g: IndexMap<String, f64> = IndexMap::new();
    for (k, rs) in &groups {
        let v = if rs.is_empty() { 0.0 } else { T::g_component(rs) };
        g.insert(k.to_string(), r4(v));
    }

    // 措施：有计划用计划（D.6 贪心 + expected）；否则沿用判级结果并过副作用/设备闸门
    let (measures, expected, side_check) = match plan {
        Some(p) => (p.measures.clone(), p.expected.clone(), p.side_check.clone()),
        None => {
            let mut measures = Vec::new();
            let mut side_check = Vec::new();
            for code in computed.measure_codes() {
                if let Some(reason) = measure_block_reason(&code, ctx) {
                    side_check.push(format!("{code} 已拦截：{reason}"));
                    continue;
                }
                measures.push(code);
            }
            if ctx.winter && measures.iter().any(|c| c == "QM02") {
                side_check.push("QM02 冬季防贼风".to_string());
            }
            if ctx.fault_devices.iter().any(|d| d == "fan")
                && measures.iter().any(|c| c == "QM02" || c == "QM05")
            {
                measures.retain(|c| c != "QM02" && c != "QM05");
                side_check.push("设备故障：通风类措施已排除，改推报修 + 应急措施".to_string());
            }
            (measures, Vec::new(), side_check)
        }
    };

    Suggest {
        qyd_id: meta.id.clone(),
        decision_id: decision_id.to_string(),
        ts,
        site_id: meta.site.split('/').next().unwrap_or(&meta.site).to_string(),
        state: state.to_string(),
        track: track.to_string(),
        parent_id: parent_id.map(|s| s.to_string()),
        algorithm_id: algo_id.to_string(),
        algorithm_version: algo_ver.to_string(),
        config_version: meta.pc_ver.clone().unwrap_or_else(|| "QY-PC-1.0".to_string()),
        grade: decide::grade_of(case).map(|s| s.to_string()),
        manual_review_required: decide::manual_review_required(case, level_issued),
        level_calc,
        level_group_issued: level_issued,
        issue_rules: computed.issue_rules().to_vec(),
        s_qy: computed.s_qy(),
        g,
        triggers,
        measures,
        expected,
        side_check,
        data_freshness: ctx.data_freshness.clone().unwrap_or_else(|| "fresh".to_string()),
        boundary: BOUNDARY.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract;

    #[test]
    fn side_effect_filters() {
        let dry = MeasureContext { rh: Some(60.0), t_c: Some(28.0), ..MeasureContext::air() };
        assert!(measure_allowed("QM03", &dry));
        let humid = MeasureContext { rh: Some(85.0), t_c: Some(28.0), ..MeasureContext::air() };
        assert!(!measure_allowed("QM03", &humid));
        assert_eq!(measure_block_reason("QM03", &humid), Some("RH>80%且T>25°C禁用蒸发冷却"));
        // QM14/QM15 仅水介质
        assert!(!measure_allowed("QM14", &dry));
        assert!(measure_allowed("QM14", &MeasureContext { medium: "water".into(), ..Default::default() }));
        assert!(measure_allowed("QM01", &dry));
    }

    #[test]
    fn suggest_shape_for_ex01() {
        let case = contract::cases().get("EX-01").unwrap();
        let comp = decide::compute(case);
        let sg = build_suggest(&comp, case, &MeasureContext::air(), "QYDEC-test", 0, "APPROVED", "single", None);
        assert_eq!(sg.qyd_id, "QYD-A-DF01-20260715-1330-001-v1");
        assert_eq!(sg.site_id, "DF01");
        assert_eq!(sg.algorithm_id, "air.mhsi");
        assert_eq!(sg.level_calc, 3);
        assert_eq!(sg.level_group_issued, 3);
        assert_eq!(sg.s_qy, 0.99);
        assert_eq!(sg.measures, vec!["QM01", "QM02", "QM09"]);
        assert!(!sg.manual_review_required);
        assert!(sg.triggers.iter().any(|t| t.contains("M_HSI")));
        assert_eq!(sg.g.len(), 4);
        assert_eq!(sg.g["heat"], 1.0); // g_component 封顶 1
        assert_eq!(sg.boundary, BOUNDARY);
        // 序列化后含 §8.1 规定的键名
        let v = serde_json::to_value(&sg).unwrap();
        for k in ["qyd_id", "decision_id", "algorithm_id", "manual_review_required", "level_group_issued", "S_QY", "G", "triggers", "measures", "expected", "side_check", "data_freshness", "boundary"] {
            assert!(v.get(k).is_some(), "missing key {k}");
        }
    }

    #[test]
    fn fault_device_blocks_ventilation_measures() {
        let case = contract::cases().get("EX-01").unwrap();
        let comp = decide::compute(case);
        let ctx = MeasureContext { fault_devices: vec!["fan".into()], ..MeasureContext::air() };
        let sg = build_suggest(&comp, case, &ctx, "d", 0, "APPROVED", "single", None);
        assert!(!sg.measures.contains(&"QM02".to_string()));
        assert!(sg.measures.contains(&"QM01".to_string()));
        assert!(sg.side_check.iter().any(|s| s.contains("设备故障")));
    }

    #[test]
    fn plan_measures_greedy_on_ex01() {
        let case = contract::cases().get("EX-01").unwrap();
        let pts = case.points.as_ref().unwrap();
        let ctx = MeasureContext { rh: Some(60.0), t_c: Some(28.0), ..MeasureContext::air() };
        let plan = plan_measures(pts, &ctx);
        assert!(!plan.handover);
        assert!(!plan.measures.is_empty());
        assert!(plan.budget_used > 0.0);
        // 每个选中的措施都在效应表里，且不重复
        let mut seen = std::collections::BTreeSet::new();
        for m in &plan.measures {
            assert!(contract::effect(m).is_some(), "{m} 不在效应表");
            assert!(seen.insert(m.clone()), "{m} 重复选中");
        }
        // expected：有预测、r_after 下降、带依据与 grade
        assert!(!plan.expected.is_empty());
        for e in &plan.expected {
            assert!(e.r_after.is_finite());
            assert!(e.basis.contains("演示先验"));
            assert_eq!(e.grade, "D");
        }
        let mhsi = plan.expected.iter().find(|e| e.code == "M_HSI").unwrap();
        assert!(mhsi.r_after < 1.42, "措施后 M-HSI r 应下降: {}", mhsi.r_after);
    }

    #[test]
    fn plan_measures_side_effect_filters_and_water() {
        // 高湿+热 → QM03 拦截并留痕（本来有正收益才记）
        let case = contract::cases().get("EX-01").unwrap();
        let pts = case.points.as_ref().unwrap();
        let humid = MeasureContext { rh: Some(85.0), t_c: Some(28.0), ..MeasureContext::air() };
        let plan = plan_measures(pts, &humid);
        assert!(plan.side_check.iter().any(|s| s.contains("QM03 已拦截")));
        assert!(!plan.measures.contains(&"QM03".to_string()));
        // 空气介质：QM14/QM15 仅水介质，不进措施
        assert!(!plan.measures.contains(&"QM14".to_string()));
        assert!(!plan.measures.contains(&"QM15".to_string()));
        // 水介质（EX-05）：QM14/QM15 可选
        let c5 = contract::cases().get("EX-05").unwrap();
        let water = MeasureContext { medium: "water".into(), ..MeasureContext::air() };
        let p5 = plan_measures(c5.points.as_ref().unwrap(), &water);
        assert!(p5.measures.iter().any(|m| m == "QM14" || m == "QM15"), "water plan: {:?}", p5.measures);
        assert!(p5.side_check.iter().all(|s| !s.contains("仅适用水介质")));
    }

    #[test]
    fn plan_measures_no_need_and_infeasible_handover() {
        // EX-02 全部 r ≤ 0 → 不出措施
        let c2 = contract::cases().get("EX-02").unwrap();
        let p2 = plan_measures(c2.points.as_ref().unwrap(), &MeasureContext::air());
        assert!(p2.measures.is_empty(), "EX-02 无需措施: {:?}", p2.measures);
        assert!(p2.expected.is_empty());
        assert!(!p2.handover);

        // 构造极端超标 → 所有措施用尽仍不达标 → HANDOVER_VET
        let mut pt = c2.points.as_ref().unwrap()[0].clone();
        let mut m = pt.objects.get("M_HSI").unwrap().clone();
        m.x = 400.0; // r = 32.8，任何演示效应都拉不回来
        pt.objects.insert("M_HSI".into(), m);
        let plan = plan_measures(&[pt], &MeasureContext::air());
        assert!(plan.handover);
        assert_eq!(plan.measures.last().map(|s| s.as_str()), Some("HANDOVER_VET"));
        assert!(plan.side_check.iter().any(|s| s.contains("无可行解")));
    }

    #[test]
    fn planned_suggest_carries_expected() {
        let case = contract::cases().get("EX-01").unwrap();
        let comp = decide::compute(case);
        let ctx = MeasureContext { rh: Some(60.0), t_c: Some(28.0), ..MeasureContext::air() };
        let (sg, plan) = build_suggest_planned(&comp, case, &ctx, "d-plan", 0, "APPROVED", "single", None);
        assert_eq!(sg.measures, plan.measures);
        assert_eq!(sg.expected.len(), plan.expected.len());
        assert!(!sg.expected.is_empty());
        let v = serde_json::to_value(&sg).unwrap();
        assert!(v["expected"][0].get("r_after").is_some());
    }
}
