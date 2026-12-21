//! decide 层（纯函数）：判据对象 → r → 计算级/危急 → S_QY → 群体级 → 发布级 → 措施展开
//!
//! 1:1 移植 `参考实现/engine.py`，并按差异清单拍板的口径修正：
//!   * D1 主判据 = `PointSpec.primary` 显式指定（缺省回退首键）；位置级/危急只看主判据。
//!   * D2 判定一律用**原始 r**；输出层才 `r4()` / `r3()`（Python 版简单型判 raw、轮次型判舍入值，已统一）。
//!   * D5 payload 不输出 `_expect` / `_verdict`（`verdict()` 单独提供）。
//!   * D6 `critical=true` 时 `level_symbol` 仍为 `■3`（与回归基准 payload 一致；md 票面另由 render 覆盖为 ★3*）。
//!   * 新增：`validation_from_after`（把 `theory::validation_outcome` 接到 case.after）、`manual_review_required`。

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::contract::{self, Case, Dc, IssueRule, ObjKind, ObjSpec, PointSpec, Tau};
use crate::core::num::{r3, r4};
use crate::core::theory::{self as T, Side};

// ------------------------------------------------------------------ 输出结构

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub medium: String,
    pub cluster: String,
    pub site: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n_animals: Option<u32>,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grade: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pc_ver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p_exp: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ObjOut {
    pub r: f64,
    pub level_calc: u8,
    pub critical: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PointOut {
    pub id: String,
    pub objects: IndexMap<String, ObjOut>,
    /// 全对象最大 r（舍入 4 位）
    pub r: f64,
    /// 主判据 r（舍入 4 位）
    pub r_primary: f64,
    /// 主判据计算级（0–3）
    pub level_calc: u8,
    /// 主判据危急标记
    pub critical: bool,
    /// 计算级符号（0–3；critical 不并入，见 D6）
    pub level_symbol: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MeasureOut {
    pub name: String,
    pub quadrant: String,
    pub note: String,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SimpleComposite {
    #[serde(rename = "S_QY")]
    pub s_qy: f64,
    /// 简单型：中文级名（正常/关注/警戒/处置/危急）——历史口径，见差异清单 P9
    pub status: String,
    pub level_group_calc: u8,
    pub level_group_issued: u8,
    pub level_group_symbol: String,
    pub issue_rules: Vec<IssueRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupOut {
    pub level_calc: u8,
    pub level_issued: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p_exp: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SimplePayload {
    pub meta: Meta,
    pub composite: SimpleComposite,
    pub points: Vec<PointOut>,
    pub group: GroupOut,
    pub measures: Vec<MeasureOut>,
    #[serde(skip)]
    pub verdict: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoundOut {
    pub tag: String,
    /// 对象列表：[point_id, code, r]（与基准 payload 的数组形态一致）
    pub objects: Vec<(String, String, f64)>,
    pub r_worst: f64,
    pub level_calc: u8,
    pub critical: bool,
    #[serde(rename = "S_QY")]
    pub s_qy: f64,
    pub outcome: Option<String>,
    pub rolled_back: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoundsComposite {
    /// 轮次型：单据状态词（ESCALATED / IN_PROGRESS）
    pub status: String,
    pub consecutive_fails: u32,
    #[serde(rename = "S_QY")]
    pub s_qy: f64,
    pub rounds: Vec<RoundOut>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoundsPayload {
    pub meta: Meta,
    pub composite: RoundsComposite,
    pub points: Vec<PointOut>,
    pub group: GroupOut,
    pub measures: Vec<MeasureOut>,
    #[serde(skip)]
    pub verdict: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Computed {
    Simple(SimplePayload),
    Rounds(RoundsPayload),
}

impl Computed {
    pub fn verdict(&self) -> &str {
        match self {
            Computed::Simple(p) => &p.verdict,
            Computed::Rounds(p) => &p.verdict,
        }
    }

    pub fn meta(&self) -> &Meta {
        match self {
            Computed::Simple(p) => &p.meta,
            Computed::Rounds(p) => &p.meta,
        }
    }

    pub fn level_group_issued(&self) -> u8 {
        match self {
            Computed::Simple(p) => p.composite.level_group_issued,
            Computed::Rounds(p) => p.group.level_issued,
        }
    }

    pub fn level_group_calc(&self) -> u8 {
        match self {
            Computed::Simple(p) => p.composite.level_group_calc,
            Computed::Rounds(p) => p.group.level_calc,
        }
    }

    pub fn s_qy(&self) -> f64 {
        match self {
            Computed::Simple(p) => p.composite.s_qy,
            Computed::Rounds(p) => p.composite.s_qy,
        }
    }

    pub fn issue_rules(&self) -> &[IssueRule] {
        match self {
            Computed::Simple(p) => &p.composite.issue_rules,
            Computed::Rounds(_) => &[],
        }
    }

    pub fn measure_codes(&self) -> Vec<String> {
        match self {
            Computed::Simple(p) => p.measures.iter().map(|m| m.code.clone()).collect(),
            Computed::Rounds(p) => p.measures.iter().map(|m| m.code.clone()).collect(),
        }
    }
}

// ------------------------------------------------------------------ 判据 → r

/// 按判据型计算归一化偏离度 r（原始 f64，不舍入）
pub fn r_of(obj: &ObjSpec) -> f64 {
    match obj.kind {
        ObjKind::Down => T::ratio(
            obj.x,
            obj.tau.as_one().expect("down 判据 tau 应为单值"),
            obj.dc.as_one().expect("down 判据 dc 应为单值"),
            Side::Upper,
        ),
        ObjKind::Up | ObjKind::DownLow => T::ratio(
            obj.x,
            obj.tau.as_one().expect("up/down_low 判据 tau 应为单值"),
            obj.dc.as_one().expect("up/down_low 判据 dc 应为单值"),
            Side::Lower,
        ),
        ObjKind::Band => {
            let t = obj.tau.as_two().expect("band 判据 tau 应为 [lo,hi]");
            let d = obj.dc.as_two().expect("band 判据 dc 应为 [dc_lo,dc_hi]");
            T::band_r(obj.x, t[0], t[1], d[0], d[1])
        }
    }
}

/// 单点评估：各判据对象 r/级/危急；位置级与危急只看显式主判据（`primary`，
/// 缺省回退首键）；`r` 取全对象最大 r（原始值比较）。
pub fn assess_point(point: &PointSpec) -> PointOut {
    let mut objects: IndexMap<String, ObjOut> = IndexMap::new();
    let mut raws: IndexMap<String, f64> = IndexMap::new();
    let mut worst = f64::NEG_INFINITY;
    for (code, obj) in &point.objects {
        let raw = r_of(obj);
        let lc = T::level(raw);
        let crit = T::is_critical(raw);
        if raw > worst {
            worst = raw;
        }
        raws.insert(code.clone(), raw);
        objects.insert(
            code.clone(),
            ObjOut { r: r4(raw), level_calc: lc, critical: crit },
        );
    }
    let pcode = point.primary_code().expect("点位至少需要一个判据对象");
    let praw = *raws.get(pcode).expect("主判据必须存在于 objects");
    let (plc, pcrit) = (T::level(praw), T::is_critical(praw));
    PointOut {
        id: point.id.clone(),
        objects,
        r: r4(worst),
        r_primary: r4(praw),
        level_calc: plc,
        critical: pcrit,
        level_symbol: T::level_symbol(plc).to_string(),
    }
}

fn measure_list(codes: &[String]) -> Vec<MeasureOut> {
    let mut out = Vec::new();
    for c in codes {
        if let Some(m) = contract::measure(c) {
            out.push(MeasureOut {
                name: m.name.clone(),
                quadrant: m.quadrant.clone(),
                note: m.note.clone(),
                code: c.clone(),
            });
        }
    }
    out
}

/// meta 组装：轮次型（`with_p_exp=false`）只带 id/type/medium/cluster/site/subject/grade
/// （与基准 payload 一致：轮次型 meta 不含 n_animals / pc_ver / p_exp）
fn meta_of(case: &Case, with_p_exp: bool) -> Meta {
    Meta {
        id: case.id.clone(),
        kind: case.kind.clone(),
        medium: case.medium.clone(),
        cluster: case.cluster.clone(),
        site: case.site.clone(),
        n_animals: if with_p_exp { case.n_animals } else { None },
        subject: case.subject.clone(),
        grade: case.grade.clone(),
        pc_ver: if with_p_exp { case.pc_ver.clone() } else { None },
        p_exp: if with_p_exp { case.p_exp } else { None },
    }
}

// ------------------------------------------------------------------ 入口

/// 判级入口：简单型 / 轮次型分派（对应 `engine.compute`）
pub fn compute(case: &Case) -> Computed {
    if case.rounds.is_some() {
        Computed::Rounds(compute_rounds(case))
    } else {
        Computed::Simple(compute_simple(case))
    }
}

fn compute_simple(case: &Case) -> SimplePayload {
    let points = case.points.as_ref().expect("简单型案例必须有 points");
    let pts: Vec<PointOut> = points.iter().map(assess_point).collect();

    // S_QY 取全部判据对象的原始 r（D2：判定用 raw，输出 round3）
    let mut all_raw: Vec<f64> = Vec::new();
    for p in points {
        for obj in p.objects.values() {
            all_raw.push(r_of(obj));
        }
    }
    let sqy = r3(T::s_qy(&all_raw));

    let levels: Vec<u8> = pts.iter().map(|p| p.level_calc).collect();
    let g_calc = T::group_level(&levels, case.p_exp);

    // 发布级（A3）：输入 issue_rules + 趋势预升（骨架：沿用输入布尔 flag，真实外推见 core::trend）
    let mut rules: Vec<IssueRule> = case.issue_rules.clone().unwrap_or_default();
    if case.trend_uplift == Some(true) {
        rules.push(IssueRule {
            rule_id: "D.4.2-trend-uplift".to_string(),
            reason: "1h外推越级".to_string(),
            evidence: "forecast".to_string(),
            delta: 1,
        });
    }
    let g_issued = if rules.is_empty() { g_calc } else { T::issue_level(g_calc, &rules) };

    let codes: Vec<String> = case.measures.clone().unwrap_or_default();
    let measures = measure_list(&codes);

    let verdict = format!("{} / S_QY={:.3} / {}措施", T::level_symbol(g_issued), sqy, measures.len());

    SimplePayload {
        meta: meta_of(case, true),
        composite: SimpleComposite {
            s_qy: sqy,
            status: T::level_name(g_issued).to_string(),
            level_group_calc: g_calc,
            level_group_issued: g_issued,
            level_group_symbol: T::level_symbol(g_issued).to_string(),
            issue_rules: rules,
        },
        points: pts,
        group: GroupOut { level_calc: g_calc, level_issued: g_issued, p_exp: case.p_exp },
        measures,
        verdict,
    }
}

/// 轮次型（连续升级链，EX-07）单个对象的判据装配（D3 归一）：
/// 把 Python 版 `key_map` + 顶层 `tau`/`dc` 的打包写法**翻译**成与简单型同构的
/// `ObjSpec { kind, x, tau, dc }`，r 的统一计算交给共享的 [`r_of`]（不再另抄一份
/// `band_r` / `ratio` 调用）。
///
/// 口径（差异清单 P7，必须原样保持）：
///   * 键名映射 `M_HSI→mhsi`、`NH3→nh3`、`RH→rh`、`wind→wind`，其余原样；
///   * `tau` 为 `[lo,hi]` → `ObjKind::Band`，`dc` 取 `dc[k_lo]`/`dc[k_hi]`（缺省 1.0）；
///   * `tau` 单值 → `mhsi`/`nh3` 取上界型（`Down`，超上限为坏），其余取下界型（`Up`，低于下限为坏）；
///   * `dc` 为单值时 `dc[k]`；为 `[lo,hi]` 时取 `lo` 段（`p[0]`，照抄参考实现）。
pub fn round_obj_spec(
    code: &str,
    x: f64,
    tau: &indexmap::IndexMap<String, Tau>,
    dc: &indexmap::IndexMap<String, Dc>,
) -> ObjSpec {
    let k = match code {
        "M_HSI" => "mhsi",
        "NH3" => "nh3",
        "RH" => "rh",
        "wind" => "wind",
        other => other,
    };
    let t = tau.get(k).unwrap_or_else(|| panic!("tau 缺少键 {k}"));
    match t {
        Tau::Two(pair) => {
            let dl = dc.get(&format!("{k}_lo")).and_then(|d| d.as_one()).unwrap_or(1.0);
            let dh = dc.get(&format!("{k}_hi")).and_then(|d| d.as_one()).unwrap_or(1.0);
            ObjSpec { kind: ObjKind::Band, x, tau: Tau::Two(*pair), dc: Dc::Two([dl, dh]) }
        }
        Tau::One(tv) => {
            let d = match dc.get(k) {
                Some(Dc::One(v)) => *v,
                Some(Dc::Two(p)) => p[0],
                None => panic!("dc 缺少键 {k}"),
            };
            let kind = if k == "mhsi" || k == "nh3" { ObjKind::Down } else { ObjKind::Up };
            ObjSpec { kind, x, tau: Tau::One(*tv), dc: Dc::One(d) }
        }
    }
}

/// 轮次型（连续升级链，EX-07）：保留与 Python 版一致的独立输出结构（差异清单 P7），
/// 但每个对象的 r 与简单型走**同一条** `r_of` 路径（D3 归一，2026-12-20）。
fn compute_rounds(case: &Case) -> RoundsPayload {
    let tau = case.tau.as_ref().expect("轮次型案例必须有 tau");
    let dc = case.dc.as_ref().expect("轮次型案例必须有 dc");
    let rounds_in = case.rounds.as_ref().expect("rounds");

    let mut rounds: Vec<RoundOut> = Vec::new();
    for rd in rounds_in {
        let mut objs: Vec<(String, String, f64)> = Vec::new();
        let mut worst = f64::NEG_INFINITY;
        for (pid, vals) in &rd.points {
            for (code, &x) in vals {
                let r = r_of(&round_obj_spec(code, x, tau, dc));
                if r > worst {
                    worst = r;
                }
                objs.push((pid.clone(), code.clone(), r4(r)));
            }
        }
        rounds.push(RoundOut {
            tag: rd.tag.clone(),
            objects: objs,
            r_worst: r4(worst),
            level_calc: T::level(worst),
            critical: T::is_critical(worst),
            s_qy: rd.s_qy, // 轮次型 S_QY 为输入回显（基准如此；差异清单 P7）
            outcome: rd.outcome.clone(),
            rolled_back: rd.rolled_back,
        });
    }

    let fails = rounds.iter().filter(|r| r.outcome.as_deref() == Some("fail")).count() as u32;
    let threshold = contract::config().validation.consecutive_fails_to_handover;
    let status = if fails >= threshold { "ESCALATED" } else { "IN_PROGRESS" }.to_string();

    let last_sqy = rounds.last().map(|r| r.s_qy).unwrap_or(0.0);
    let lmax = rounds.iter().map(|r| r.level_calc).max().unwrap_or(0);

    // 轮次型措施：参考实现硬编码（差异清单 P7）
    let codes: Vec<String> = ["QM02", "QM05", "HANDOVER_VET", "HANDOVER_PHI3"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let measures = measure_list(&codes);

    let verdict = format!("{status} · 连续{fails}次未达标");

    RoundsPayload {
        meta: meta_of(case, false),
        composite: RoundsComposite { status, consecutive_fails: fails, s_qy: last_sqy, rounds },
        points: Vec::new(),
        group: GroupOut { level_calc: lmax, level_issued: lmax, p_exp: None },
        measures,
        verdict,
    }
}

// ------------------------------------------------------------------ 置信 / 人工复核 / 验证接线

/// 人工复核闸（原文 D.3.1 / D.10；设计稿 §7.2 / §12）：两路触发——
/// ① D 级参数参与 ≥2 级决策（本函数按 case.grade 推导）；
/// ② 缺测象恰为限制象（pipeline 侧检出 D.10-missing-uplift 后置 case 显式标记，走下条分支）。
/// 骨架：契约尚无逐参数 grade，先由案例标记 + 案例 grade 推导；契约补 grade 后改为按对象聚合最低级。
pub fn manual_review_required(case: &Case, level_issued: u8) -> bool {
    if case.manual_review_required == Some(true) {
        return true;
    }
    case.grade.as_deref() == Some("D") && level_issued >= 2
}

/// 参数综合置信：取所用参数最低级（D.3.1）。
/// 双轨说明：契约 qy_profiles.json 已为每个对象补 grade/grade_src（v0.3 契约升版），
/// 档案聚合级由 contract::profile_grade(key) 提供；但 payload 的 meta.grade 仍是
/// 「单据自报级/回归基准金标准」（7 份基准均 C），故本函数暂回显 case.grade 不改输出。
/// 12-20 本场标定后：air:Z1.2 五个对象升 C/①，但 NH3 无读数仍 D/② → 档案聚合级仍 D
/// （D.3.1 取最低级）；若此刻切换为「聚合级与 case.grade 较低者」，所有 air:Z1.2 单的
/// payload.grade 会变 D 并破坏 7 份回归基准。故仍保留双轨，待 NH3 也标定（聚合升 C）
/// 或决定同步更新基准时再切。
pub fn grade_of(case: &Case) -> Option<&str> {
    case.grade.as_deref()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValidationReport {
    pub outcome: &'static str,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
    pub after_group_max: u8,
}

/// 把 `theory::validation_outcome` 接到 `case.after`（差异清单 D4）。
///
/// 语义：`after` 列出的位置 = 被评位置；每个位置以主判据对象重算 r/级。
/// * EX-01：P1 3→2，max 2 → partial
/// * EX-04：L1/L2/L3/barn 3,3,2,3 → 1,1,2,1 → partial（顶层 L3 仍 ▲2）
/// * EX-05：W1/W2/W3 3,0,3 → 1,0,1 → pass
/// * EX-06：E1 3→1 → pass（更换垫料后粉尘达标）
/// 主判据取 `primary` 显式声明（差异清单 P1），不再依赖 objects 键序。
pub fn validation_from_after(case: &Case) -> Option<ValidationReport> {
    let after = case.after.as_ref()?;
    let points = case.points.as_ref()?;
    if after.is_empty() {
        return None;
    }
    let mut before = Vec::new();
    let mut after_levels = Vec::new();
    for (pid, overrides) in after {
        let pt = points.iter().find(|p| &p.id == pid)?;
        let pcode = pt.primary_code()?;
        let pobj = pt.objects.get(pcode)?;
        let x_after = overrides.get(pcode).copied().unwrap_or(pobj.x);
        let mut obj2 = pobj.clone();
        obj2.x = x_after;
        before.push(T::level(r_of(pobj)));
        after_levels.push(T::level(r_of(&obj2)));
    }
    let after_group_max = *after_levels.iter().max()?;
    let outcome = T::validation_outcome(&before, &after_levels, after_group_max, false);
    Some(ValidationReport { outcome, before, after: after_levels, after_group_max })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract;

    fn c(key: &str) -> &'static Case {
        contract::cases().get(key).unwrap()
    }

    #[test]
    fn ex01_simple_path() {
        let p = compute(c("EX-01"));
        let Computed::Simple(p) = p else { panic!() };
        assert_eq!(p.composite.s_qy, 0.99);
        assert_eq!(p.composite.level_group_calc, 3);
        assert_eq!(p.composite.level_group_issued, 3);
        assert_eq!(p.composite.status, "处置");
        assert_eq!(p.points[0].r, 1.42);
        assert!(p.points[0].critical);
        assert_eq!(p.points[0].level_symbol, "■3"); // D6：critical 不并入 level_symbol
        assert_eq!(p.points[2].level_calc, 2);
        assert_eq!(p.verdict, "■3 / S_QY=0.990 / 3措施");
    }

    #[test]
    fn ex06_missing_uplift_keeps_point_level() {
        let p = compute(c("EX-06"));
        let Computed::Simple(p) = p else { panic!() };
        assert_eq!(p.composite.level_group_calc, 3);
        assert_eq!(p.composite.level_group_issued, 4);
        assert_eq!(p.composite.level_group_symbol, "★3*");
        assert_eq!(p.points[0].level_calc, 3); // 主判据 dust，不是 M_HSI
        assert_eq!(p.points[0].objects["NH3"].level_calc, 2); // r=0.6 边界 → ▲2
        assert_eq!(p.composite.issue_rules.len(), 1);
        assert_eq!(p.composite.issue_rules[0].rule_id, "D.10-missing-uplift");
        // manual_review：案例手写标记为 true
        assert!(manual_review_required(c("EX-06"), 4));
    }

    #[test]
    fn ex04_primary_object_is_first_key() {
        let p = compute(c("EX-04"));
        let Computed::Simple(p) = p else { panic!() };
        let l1 = &p.points[0];
        assert_eq!(l1.level_calc, 3); // cold 0.8182 → ■3（若按字母序取 M_HSI 会错成 ○0）
        assert_eq!(l1.r, 0.8182);
        assert_eq!(l1.r_primary, 0.8182);
        assert_eq!(p.points[1].level_calc, 3); // NH3 0.85
        assert_eq!(p.points[2].level_calc, 2); // M_HSI 0.58
        assert_eq!(p.points[3].level_calc, 3); // barn grad 0.90
        assert_eq!(p.composite.s_qy, 0.845);
    }

    #[test]
    fn ex05_water_medium() {
        let p = compute(c("EX-05"));
        let Computed::Simple(p) = p else { panic!() };
        assert_eq!(p.points[0].objects["NH3N"].r, 0.125);
        assert_eq!(p.points[1].level_calc, 0); // W2 主判据 DO r=-0.4 边界 → ○0
        assert_eq!(p.points[2].objects["flow"].r, 0.0);
        assert_eq!(p.points[2].objects["flow"].level_calc, 1);
        assert_eq!(p.composite.s_qy, 0.98);
        assert_eq!(p.composite.level_group_issued, 3); // p_exp 0.3 ≥ 0.1
    }

    #[test]
    fn ex07_round_objects_use_shared_r_of_path() {
        // D3 归一：轮次型对象先翻译成 ObjSpec（kind/tau/dc），r 走与简单型相同的 r_of
        let c = c("EX-07");
        let tau = c.tau.as_ref().unwrap();
        let dc = c.dc.as_ref().unwrap();
        // M_HSI 单值 → Down（上界坏）；NH3 单值 → Down；RH/wind 带阈值 → Band
        let mhsi = round_obj_spec("M_HSI", 80.6, tau, dc);
        assert_eq!(mhsi.kind, ObjKind::Down);
        assert_eq!(mhsi.tau.as_one(), Some(69.5));
        assert_eq!(r_of(&mhsi), T::ratio(80.6, 69.5, 10.0, Side::Upper));
        let nh3 = round_obj_spec("NH3", 16.0, tau, dc);
        assert_eq!(nh3.kind, ObjKind::Down);
        assert_eq!(r_of(&nh3), T::ratio(16.0, 10.0, 10.0, Side::Upper));
        let rh = round_obj_spec("RH", 70.0, tau, dc);
        assert_eq!(rh.kind, ObjKind::Band);
        assert_eq!(rh.dc.as_two(), Some([20.0, 15.0]));
        assert_eq!(r_of(&rh), T::band_r(70.0, 50.0, 70.0, 20.0, 15.0));
        // v2 轮 RH=82 高出上界 12 → 12/15 = 0.8（同一 r_of 路径）
        let rh_v2 = round_obj_spec("RH", 82.0, tau, dc);
        assert_eq!(r4(r_of(&rh_v2)), 0.8);
        let wind = round_obj_spec("wind", 0.6, tau, dc);
        assert_eq!(wind.kind, ObjKind::Band);
        assert_eq!(wind.dc.as_two(), Some([0.8, 1.0]));
        assert_eq!(r_of(&wind), T::band_r(0.6, 1.0, 3.0, 0.8, 1.0));
        // 与基准 t0 四个 r 一致（1.11 / 0.6 / 0.0 / 0.5）
        assert_eq!(r4(r_of(&mhsi)), 1.11);
        assert_eq!(r4(r_of(&nh3)), 0.6);
        assert_eq!(r4(r_of(&rh)), 0.0);
        assert_eq!(r4(r_of(&wind)), 0.5);
        // 单值非 mhsi/nh3 → Up（下界坏，如 cold 类）
        let mut tau2 = IndexMap::new();
        tau2.insert("cold".to_string(), Tau::One(6.5));
        let mut dc2 = IndexMap::new();
        dc2.insert("cold".to_string(), Dc::One(6.0));
        let cold = round_obj_spec("cold", 3.0, &tau2, &dc2);
        assert_eq!(cold.kind, ObjKind::Up);
        assert_eq!(r_of(&cold), T::ratio(3.0, 6.5, 6.0, Side::Lower));
    }

    #[test]
    fn ex07_rounds_escalated() {
        let p = compute(c("EX-07"));
        let Computed::Rounds(p) = p else { panic!() };
        assert_eq!(p.composite.status, "ESCALATED");
        assert_eq!(p.composite.consecutive_fails, 2);
        assert_eq!(p.composite.rounds.len(), 3);
        assert_eq!(p.composite.rounds[0].level_calc, 3);
        assert!(p.composite.rounds[0].critical);
        assert!(!p.composite.rounds[2].critical);
        assert_eq!(p.composite.rounds[2].level_calc, 3);
        assert_eq!(p.composite.s_qy, 0.8);
        assert_eq!(p.verdict, "ESCALATED · 连续2次未达标");
        assert_eq!(p.measures.len(), 4);
    }

    #[test]
    fn validation_wiring() {
        let r1 = validation_from_after(c("EX-01")).unwrap();
        assert_eq!(r1.outcome, "partial");
        assert_eq!(r1.before, vec![3]);
        assert_eq!(r1.after, vec![2]);
        let r5 = validation_from_after(c("EX-05")).unwrap();
        assert_eq!(r5.outcome, "pass");
        assert_eq!(r5.before, vec![3, 0, 3]);
        assert_eq!(r5.after, vec![1, 0, 1]);
        let r4 = validation_from_after(c("EX-04")).unwrap();
        assert_eq!(r4.outcome, "partial");
        assert_eq!(r4.before, vec![3, 3, 2, 3]);
        assert_eq!(r4.after, vec![1, 1, 2, 1]);
        let r6 = validation_from_after(c("EX-06")).unwrap();
        assert_eq!(r6.outcome, "pass");
        assert_eq!(r6.before, vec![3]);
        assert_eq!(r6.after, vec![1]);
    }

    #[test]
    fn explicit_primary_overrides_key_order() {
        // 显式 primary 真正决定位置级；r 仍取全对象最大，不受影响
        let mut pt = c("EX-04").points.as_ref().unwrap()[0].clone();
        assert_eq!(pt.primary.as_deref(), Some("cold")); // cold r=0.8182 → ■3
        pt.primary = Some("wind".into()); // wind r=0.40 → ▲2
        let out = assess_point(&pt);
        assert_eq!(out.r_primary, 0.4);
        assert_eq!(out.level_calc, 2);
        assert!(!out.critical);
        assert_eq!(out.r, 0.8182);
    }

    #[test]
    fn manual_review_d_grade_rule() {
        let mut case = c("EX-01").clone();
        case.grade = Some("D".into());
        case.manual_review_required = None;
        assert!(manual_review_required(&case, 2));
        assert!(!manual_review_required(&case, 1));
        case.grade = Some("C".into());
        assert!(!manual_review_required(&case, 3));
    }
}
