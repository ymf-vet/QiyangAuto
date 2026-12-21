//! 数据契约（编译期内嵌，配合 T9 单二进制）
//!
//! 与仓库 `原材料/数据契约/` 同源；本 crate 内 `contract/` 是副本。
//! 注意：主判据由 `PointSpec.primary` 显式指定（差异清单 P1：键序依赖是致命陷阱）；
//! `primary` 缺省或指向不存在对象时才回退 `objects` 首键。所有 map 仍用 `IndexMap`
//! （serde_json 开 `preserve_order`），以保证回退路径与历史输出稳定。

use std::sync::OnceLock;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

pub const CONFIG_JSON: &str = include_str!("../contract/qy_config.json");
pub const CASES_JSON: &str = include_str!("../contract/qy_cases.json");
pub const PROFILES_JSON: &str = include_str!("../contract/qy_profiles.json");
pub const EFFECTS_JSON: &str = include_str!("../contract/qy_effects.json");
pub const ACTUATORS_JSON: &str = include_str!("../contract/qy_actuators.json");
/// S1（项 D）：节气阈值修正（E.5.2 参考值，演示 ◇D）。独立契约文件，不动现有 5 份。
pub const SOLAR_JSON: &str = include_str!("../contract/qy_solar.json");
/// S4（项 A）：阳宅 ERI/ANRI 契约（Z1.1 马 + Z1.2 牛两簇最小可用集；旁路不进 QYD payload）。
pub const RESIDENCE_JSON: &str = include_str!("../contract/qy_residence.json");
/// S5（项 B，B1）：光相 GPI 契约（UGC v1.2 子集；B1 只建模型、不进判级）。
pub const LIGHT_JSON: &str = include_str!("../contract/qy_light.json");

// ------------------------------------------------------------------ 常量层

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub struct Config {
    pub a_mag: f64,
    pub b_mag: f64,
    pub eps: f64,
    pub levels: Vec<LevelDef>,
    pub group: GroupCfg,
    pub validation: ValidationCfg,
    pub measures: IndexMap<String, MeasureDef>,
    pub kappa_s: IndexMap<String, f64>,
    #[serde(default)]
    pub grade_rules: IndexMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LevelDef {
    pub level: u8,
    pub symbol: String,
    pub name: String,
    pub r_lo: Option<f64>,
    pub r_hi: Option<f64>,
    pub response: String,
    pub approval: String,
    pub recheck_min: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GroupCfg {
    pub p_exp_threshold: f64,
    pub downgrade_min: u8,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ValidationCfg {
    pub persist_hours_default: u32,
    pub consecutive_fails_to_handover: u32,
    pub close_observation_cycles: u32,
    #[serde(default)]
    pub outcome_rules: IndexMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MeasureDef {
    pub name: String,
    pub quadrant: String,
    pub note: String,
}

// ------------------------------------------------------------------ 案例层

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjKind {
    Down,
    Up,
    DownLow,
    Band,
}

/// τ：单值阈值或 [lo, hi] 带阈值
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Tau {
    One(f64),
    Two([f64; 2]),
}

impl Tau {
    pub fn as_one(&self) -> Option<f64> {
        match self {
            Tau::One(v) => Some(*v),
            Tau::Two(_) => None,
        }
    }
    pub fn as_two(&self) -> Option<[f64; 2]> {
        match self {
            Tau::Two(v) => Some(*v),
            Tau::One(_) => None,
        }
    }
}

/// d_c：临界距离或 [dc_lo, dc_hi]
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Dc {
    One(f64),
    Two([f64; 2]),
}

impl Dc {
    pub fn as_one(&self) -> Option<f64> {
        match self {
            Dc::One(v) => Some(*v),
            Dc::Two(_) => None,
        }
    }
    pub fn as_two(&self) -> Option<[f64; 2]> {
        match self {
            Dc::Two(v) => Some(*v),
            Dc::One(_) => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ObjSpec {
    #[serde(rename = "type")]
    pub kind: ObjKind,
    pub x: f64,
    pub tau: Tau,
    pub dc: Dc,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PointSpec {
    pub id: String,
    /// 主判据 code（位置级/危急只看它）。契约升版后显式声明，
    /// 不再依赖 JSON 键插入顺序（差异清单 P1）。缺省回退首键以兼容旧契约。
    #[serde(default)]
    pub primary: Option<String>,
    pub objects: IndexMap<String, ObjSpec>,
}

impl PointSpec {
    /// 主判据 code：显式 primary 优先；缺省或指向不存在对象时回退首键。
    /// 回退仅为兼容旧契约，7 单回归的 primary 均已显式声明且与首键一致。
    pub fn primary_code(&self) -> Option<&str> {
        self.primary
            .as_deref()
            .filter(|k| self.objects.contains_key(*k))
            .or_else(|| self.objects.keys().next().map(String::as_str))
    }
}

/// 发布级调整规则（输入 issue_rules 与输出共用；输出字段序：rule_id, reason, evidence, delta）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IssueRule {
    pub rule_id: String,
    pub reason: String,
    pub evidence: String,
    #[serde(default)]
    pub delta: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RoundSpec {
    pub tag: String,
    /// point_id -> { code -> x }
    pub points: IndexMap<String, IndexMap<String, f64>>,
    #[serde(rename = "S_QY")]
    pub s_qy: f64,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub rolled_back: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Case {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub medium: String,
    pub cluster: String,
    pub site: String,
    #[serde(default)]
    pub n_animals: Option<u32>,
    pub subject: String,
    #[serde(default)]
    pub grade: Option<String>,
    #[serde(default)]
    pub pc_ver: Option<String>,
    #[serde(default)]
    pub p_exp: Option<f64>,
    #[serde(default)]
    pub manual_review_required: Option<bool>,

    // —— 简单型
    #[serde(default)]
    pub points: Option<Vec<PointSpec>>,
    #[serde(default)]
    pub issue_rules: Option<Vec<IssueRule>>,
    #[serde(default)]
    pub trend_uplift: Option<bool>,
    #[serde(default)]
    pub measures: Option<Vec<String>>,
    /// 复测覆盖：point_id -> { code -> x }（仅被评位置）
    #[serde(default)]
    pub after: Option<IndexMap<String, IndexMap<String, f64>>>,
    /// 宏观参考 / 趋势外推输入（骨架期不参与计算，见差异清单 §3-7）
    #[serde(default)]
    pub forecast: Option<serde_json::Value>,
    #[serde(default)]
    pub missing: Option<serde_json::Value>,

    // —— 轮次型（EX-07）
    #[serde(default)]
    pub rounds: Option<Vec<RoundSpec>>,
    #[serde(default)]
    pub tau: Option<IndexMap<String, Tau>>,
    #[serde(default)]
    pub dc: Option<IndexMap<String, Dc>>,

    // —— 回归基准（仅测试/--check 使用，运行时不读）
    #[serde(default)]
    pub expect: Option<serde_json::Value>,
}

impl Case {
    pub fn is_rounds(&self) -> bool {
        self.rounds.is_some()
    }
}

// ------------------------------------------------------------------ 判据档案（演示值 ◇）

/// 档案里的单个判据对象定义（不含 x；x 由 derive 从读数算出）
#[derive(Debug, Clone, Deserialize)]
pub struct ProfileObject {
    pub code: String,
    #[serde(rename = "type")]
    pub kind: ObjKind,
    pub tau: Tau,
    pub dc: Dc,
    /// 是否为限制象（缺测上调先验，D.10；v0.1 用同型场地先验 ◇D）
    #[serde(default)]
    pub limiting: bool,
    /// 该对象从原始读数派生所需的观测量映射（派生入参名 → 读数 code，如 M_HSI 的 {"T_db":"QR.RA.01"}）
    #[serde(default)]
    pub source: Option<IndexMap<String, String>>,
    /// 置信级 A–D（J.10.1）：演示未本地标定一律 D。用于按对象聚合综合置信。
    #[serde(default)]
    pub grade: Option<String>,
    /// A7 来源号：①本场实测 ②正文/J 临界 ③E.1.1 缺省 ④E.7 生成先验。与 source（派生入参映射）语义不同。
    #[serde(default)]
    pub grade_src: Option<String>,
    /// 本场标定溯源（12-20，QY-PC-1.1）：仅被 ① 标定的对象带此字段——`{n, method, note}`
    /// （样本数 / 分位法 / 边界提醒）。未标定对象为 None（仍是演示值 ◇D）。
    #[serde(default)]
    pub cal: Option<serde_json::Value>,
}

impl ProfileObject {
    pub fn to_spec(&self, x: f64) -> ObjSpec {
        ObjSpec { kind: self.kind, x, tau: self.tau.clone(), dc: self.dc.clone() }
    }
}

/// 判据档案：medium × cluster → 对象清单（顺序即主判据优先序）
#[derive(Debug, Clone, Deserialize)]
pub struct ProfileDef {
    pub medium: String,
    pub cluster: String,
    #[serde(default)]
    pub species: Option<String>,
    pub objects: Vec<ProfileObject>,
    /// S3（项 E）HCSI 旁路接线参数（profile 级，不进 objects）；缺省 None → 不计算
    #[serde(default)]
    pub hcsi_defaults: Option<HcsiDefaults>,
    /// 本场标定记录（profile 级）：`{ref, source, window, span_hours, frames, readings, sensor,
    /// method, applied, pc_ver, note}`。缺省 None = 该档案仍为演示先验 ◇D（未标定）。
    #[serde(default)]
    pub calibration: Option<serde_json::Value>,
}

/// S3（项 E / 12-20 拍板）：HCSI 三参定值（`qy_profiles.json` profile 级 `hcsi_defaults`）
///
/// * `t_tn`：`T_TN,s` 取 E.4.1 适宜温区上界 UCT（奶牛 25 / 马 24 / 蛋鸡 22）；
/// * `w_s`：`w_s^雷象` 原文无数值 → 首版 1.0 占位（`grade=D`、`grade_src=④`，待 ① 本场标定）；
/// * `proxy`：`Φ_T^micro` 代理量 → `"T_db"`（干球温度，拍板 E-1）。
/// **只算不判**：不进 `PointSpec.objects`、不改 payload、不改 7 单基准。
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct HcsiDefaults {
    pub t_tn: f64,
    pub w_s: f64,
    /// 代理量标识（当前只支持 "T_db"）
    pub proxy: String,
    pub grade: String,
    pub grade_src: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// D.6 措施效应（演示先验 ◇D）：cost 相对单位成本；targets 判据 code → x 的加性改变
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectDef {
    pub cost: f64,
    pub targets: IndexMap<String, f64>,
}

/// 措施 → 环境设备动作映射（v0.2 影子模式用；只记录不执行）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActuatorDef {
    pub device: String,
    pub action: String,
    #[serde(default)]
    pub duration_s: Option<u32>,
    #[serde(default)]
    pub note: Option<String>,
}

// ------------------------------------------------------------------ 节气阈值修正（S1 / 项 D）

/// 节气修正契约（`qy_solar.json`）：只给演示 ◇D 的 τ 偏移量，不改现有 5 份契约。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub struct SolarContract {
    pub terms: Vec<String>,
    pub delta: SolarDelta,
    pub grade: String,
    pub src: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SolarDelta {
    /// 冷预警温度阈值上调（正）→ 加到 `cold`（down_low）的 τ
    #[serde(default)]
    pub cold_tau_offset: IndexMap<String, f64>,
    /// 热阈下调（负）→ 加到 `M_HSI`（down）的 τ
    #[serde(default)]
    pub heat_tau_offset: IndexMap<String, f64>,
}

impl SolarDelta {
    /// 冷侧温度阈值上调量（°C；未列出/未知节气 → 取 default，缺省 0）
    pub fn cold_offset(&self, term: &str) -> f64 {
        self.cold_tau_offset.get(term).copied().unwrap_or_else(|| self.cold_tau_offset.get("default").copied().unwrap_or(0.0))
    }
    /// 热侧阈值下调量（单位与 M_HSI 同；负值）
    pub fn heat_offset(&self, term: &str) -> f64 {
        self.heat_tau_offset.get(term).copied().unwrap_or_else(|| self.heat_tau_offset.get("default").copied().unwrap_or(0.0))
    }
}

// ------------------------------------------------------------------ 加载

pub fn light() -> &'static crate::core::guangxiang::LightContract {
    static L: OnceLock<crate::core::guangxiang::LightContract> = OnceLock::new();
    L.get_or_init(|| serde_json::from_str(LIGHT_JSON).expect("qy_light.json 解析失败"))
}

pub fn residence() -> &'static crate::core::residence::ResidenceContract {
    static RES: OnceLock<crate::core::residence::ResidenceContract> = OnceLock::new();
    RES.get_or_init(|| serde_json::from_str(RESIDENCE_JSON).expect("qy_residence.json 解析失败"))
}

pub fn solar() -> &'static SolarContract {
    static SOLAR: OnceLock<SolarContract> = OnceLock::new();
    SOLAR.get_or_init(|| serde_json::from_str(SOLAR_JSON).expect("qy_solar.json 解析失败"))
}

pub fn config() -> &'static Config {
    static CFG: OnceLock<Config> = OnceLock::new();
    CFG.get_or_init(|| serde_json::from_str(CONFIG_JSON).expect("qy_config.json 解析失败"))
}

pub fn cases() -> &'static IndexMap<String, Case> {
    static CASES: OnceLock<IndexMap<String, Case>> = OnceLock::new();
    CASES.get_or_init(|| {
        let raw: serde_json::Value = serde_json::from_str(CASES_JSON).expect("qy_cases.json 解析失败");
        let obj = raw.as_object().expect("qy_cases.json 顶层应为对象");
        let mut out = IndexMap::new();
        for (k, v) in obj {
            if k.starts_with('_') {
                continue; // _note
            }
            let case: Case = serde_json::from_value(v.clone())
                .unwrap_or_else(|e| panic!("案例 {k} 解析失败: {e}"));
            out.insert(k.clone(), case);
        }
        out
    })
}

pub fn case_names() -> Vec<&'static str> {
    cases().keys().map(|s| s.as_str()).collect()
}

/// 按案例键（EX-01）或单号（QYD-…）查找
pub fn find_case(key_or_id: &str) -> Option<&'static Case> {
    let cs = cases();
    if let Some(c) = cs.get(key_or_id) {
        return Some(c);
    }
    cs.values().find(|c| c.id == key_or_id)
}

pub fn measure(code: &str) -> Option<&'static MeasureDef> {
    config().measures.get(code)
}

pub fn profiles() -> &'static IndexMap<String, ProfileDef> {
    static PROFILES: OnceLock<IndexMap<String, ProfileDef>> = OnceLock::new();
    PROFILES.get_or_init(|| {
        let raw: serde_json::Value = serde_json::from_str(PROFILES_JSON).expect("qy_profiles.json 解析失败");
        let map = raw
            .get("PROFILES")
            .and_then(|v| v.as_object())
            .expect("qy_profiles.json 缺少 PROFILES");
        let mut out = IndexMap::new();
        for (k, v) in map {
            let p: ProfileDef = serde_json::from_value(v.clone())
                .unwrap_or_else(|e| panic!("档案 {k} 解析失败: {e}"));
            out.insert(k.clone(), p);
        }
        out
    })
}

pub fn profile(key: &str) -> Option<&'static ProfileDef> {
    profiles().get(key)
}

/// 判据档案契约版本（`qy_profiles.json` 顶层 `pc_ver`）：阈值/档案内容每变一次升一版（A5）。
/// 新签发的单（pipeline / interface）用它作 `pc_ver`；7 份回归基准仍钉死 `QY-PC-1.0`（历史单不回填）。
pub fn profiles_version() -> &'static str {
    static V: OnceLock<String> = OnceLock::new();
    V.get_or_init(|| {
        let raw: serde_json::Value = serde_json::from_str(PROFILES_JSON).unwrap_or(serde_json::Value::Null);
        raw.get("pc_ver").and_then(|v| v.as_str()).unwrap_or("QY-PC-1.0").to_string()
    })
    .as_str()
}

/// 置信级序：A 最高(0) → D 最低(3)。未知级视为最低(D)，保守。
pub fn grade_rank(g: &str) -> u8 {
    match g { "A" => 0, "B" => 1, "C" => 2, "D" => 3, _ => 3 }
}

/// 档案综合置信级（D.3.1：取所用参数最低级）：遍历该 profile 全部对象的 grade，取 rank 最大者。
/// 档案缺 grade（旧契约）返回 None。用于 check 校验与人工复核参照，不改写 payload 的 meta.grade
/// （后者为单据自报级/回归基准金标准，见 decide::grade_of）。
pub fn profile_grade(key: &str) -> Option<&'static str> {
    let p = profile(key)?;
    let mut worst: Option<&str> = None;
    for o in &p.objects {
        if let Some(g) = o.grade.as_deref() {
            if worst.map_or(true, |w| grade_rank(g) > grade_rank(w)) {
                worst = Some(g);
            }
        }
    }
    worst
}

pub fn profile_key(medium: &str, cluster: &str) -> String {
    format!("{medium}:{cluster}")
}

pub fn effects() -> &'static IndexMap<String, EffectDef> {
    static EFFECTS: OnceLock<IndexMap<String, EffectDef>> = OnceLock::new();
    EFFECTS.get_or_init(|| {
        let raw: serde_json::Value = serde_json::from_str(EFFECTS_JSON).expect("qy_effects.json 解析失败");
        let map = raw
            .get("EFFECTS")
            .and_then(|v| v.as_object())
            .expect("qy_effects.json 缺少 EFFECTS");
        let mut out = IndexMap::new();
        for (k, v) in map {
            let e: EffectDef = serde_json::from_value(v.clone())
                .unwrap_or_else(|e| panic!("效应 {k} 解析失败: {e}"));
            out.insert(k.clone(), e);
        }
        out
    })
}

pub fn effect(code: &str) -> Option<&'static EffectDef> {
    effects().get(code)
}

pub fn actuators() -> &'static IndexMap<String, ActuatorDef> {
    static ACTUATORS: OnceLock<IndexMap<String, ActuatorDef>> = OnceLock::new();
    ACTUATORS.get_or_init(|| {
        let raw: serde_json::Value = serde_json::from_str(ACTUATORS_JSON).expect("qy_actuators.json 解析失败");
        let map = raw
            .get("ACTUATORS")
            .and_then(|v| v.as_object())
            .expect("qy_actuators.json 缺少 ACTUATORS");
        let mut out = IndexMap::new();
        for (k, v) in map {
            let a: ActuatorDef = serde_json::from_value(v.clone())
                .unwrap_or_else(|e| panic!("执行器 {k} 解析失败: {e}"));
            out.insert(k.clone(), a);
        }
        out
    })
}

pub fn actuator(code: &str) -> Option<&'static ActuatorDef> {
    actuators().get(code)
}

/// 契约一致性：所有案例的 pc_ver（若给出）一致，且引擎版本号形如 QY-PC-*
pub fn config_version_consistent() -> bool {
    let mut seen: Option<&str> = None;
    for c in cases().values() {
        if let Some(v) = c.pc_ver.as_deref() {
            match seen {
                None => seen = Some(v),
                Some(s) if s != v => return false,
                _ => {}
            }
        }
    }
    seen.map(|v| v.starts_with("QY-PC-")).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_loads() {
        let cfg = config();
        assert_eq!(cfg.a_mag, 17.62);
        assert_eq!(cfg.b_mag, 243.12);
        assert_eq!(cfg.measures.len(), 17);
        assert_eq!(cfg.kappa_s["奶牛"], 1.8);
        assert_eq!(cfg.validation.consecutive_fails_to_handover, 2);
        assert_eq!(case_names().len(), 7);
        assert!(config_version_consistent());
        assert!(find_case("QYD-A-DF01-20260715-1330-001-v1").is_some());
    }

    #[test]
    fn explicit_primary_is_declared_and_matches_first_key() {
        // P1 契约升版：每个简单型点位显式声明 primary，且指向存在的对象；
        // 同时锁定「与历史首键一致」，防止改主判据而不更新 7 单金标准。
        let mut n = 0usize;
        for (key, c) in cases() {
            if let Some(points) = &c.points {
                for pt in points {
                    let declared = pt.primary.as_deref()
                        .unwrap_or_else(|| panic!("{key}.{} 缺 primary", pt.id));
                    assert!(pt.objects.contains_key(declared), "{key}.{} primary={declared} 不在 objects", pt.id);
                    assert_eq!(pt.primary_code(), Some(declared));
                    assert_eq!(declared, pt.objects.keys().next().unwrap(), "{key}.{} 主判据变更会破坏回归基准", pt.id);
                    n += 1;
                }
            }
        }
        assert_eq!(n, 17); // EX-01..EX-06：3+3+3+4+3+1；EX-07 为轮次型
        // 曾因键序误判的两处，单列断言便于定位
        let ex04 = cases().get("EX-04").unwrap();
        assert_eq!(ex04.points.as_ref().unwrap()[0].primary.as_deref(), Some("cold"));
        let ex06 = cases().get("EX-06").unwrap();
        assert_eq!(ex06.points.as_ref().unwrap()[0].primary.as_deref(), Some("dust"));
    }

    #[test]
    fn primary_code_falls_back_to_first_key_when_absent_or_invalid() {
        let c = cases().get("EX-01").unwrap();
        let mut pt = c.points.as_ref().unwrap()[0].clone();
        pt.primary = None;
        assert_eq!(pt.primary_code(), Some("M_HSI"));
        pt.primary = Some("NOT_THERE".into());
        assert_eq!(pt.primary_code(), Some("M_HSI"));
    }

    #[test]
    fn profile_grade_picks_worst_grade() {
        // 级序：A 最高 → D 最低；未知级按最低(D)保守处理
        assert_eq!(grade_rank("A"), 0);
        assert_eq!(grade_rank("D"), 3);
        assert_eq!(grade_rank("?"), 3);
        // 演示契约全员 D → 聚合级 D；每个档案都可聚合
        for key in profiles().keys() {
            assert_eq!(profile_grade(key), Some("D"), "档案 {key} 演示期综合置信应为 D");
        }
        // 来源号分布：grad / flow 为 ④ 生成先验，其余 ②
        assert_eq!(profile("air:Z2.1").unwrap().objects.iter().find(|o| o.code == "grad").unwrap().grade_src.as_deref(), Some("④"));
        assert_eq!(profile("water:Z6.1").unwrap().objects.iter().find(|o| o.code == "flow").unwrap().grade_src.as_deref(), Some("④"));
    }

    #[test]
    fn profiles_and_effects_load() {
        let ps = profiles();
        assert_eq!(ps.len(), 4);
        for (k, p) in ps {
            assert_eq!(k, &format!("{}:{}", p.medium, p.cluster));
            assert!(!p.objects.is_empty());
            // 首个对象 = 主判据
            let first = &p.objects[0];
            assert!(!first.code.is_empty());
        }
        let z12 = profile("air:Z1.2").unwrap();
        assert_eq!(z12.objects[0].code, "M_HSI");
        // 12-20 本场标定（①/C，QY-PC-1.1）：M_HSI τ 72→39.4、dc 10→3.0（NJ01 134.25h 分位法）
        assert_eq!(z12.objects[0].tau.as_one(), Some(39.4));
        assert_eq!(z12.objects[0].dc.as_one(), Some(3.0));
        assert_eq!(z12.species.as_deref(), Some("奶牛"));
        assert!(z12.objects[0].limiting);

        // 契约升版：逐对象 grade/grade_src 已注入，且可与派生入参 source 并存不混用
        let z12 = profile("air:Z1.2").unwrap();
        for o in &z12.objects {
            assert!(matches!(o.grade.as_deref(), Some("A" | "B" | "C" | "D")), "{} grade 非法", o.code);
            assert!(matches!(o.grade_src.as_deref(), Some("①" | "②" | "③" | "④")), "{} grade_src 非法", o.code);
            assert!(o.source.is_some(), "{} 派生入参 source 应保留", o.code);
        }

        let es = effects();
        assert_eq!(es.len(), 15);
        for (code, e) in es {
            assert!(measure(code).is_some(), "效应表里的 {code} 不在措施库");
            assert!(e.cost > 0.0, "{code} cost 必须为正（贪心按单位成本排序）");
            assert!(!e.targets.is_empty());
        }
        // HANDOVER_* 不计入措施向量 u，不进效应表
        assert!(effect("HANDOVER_VET").is_none());
        assert!(effect("HANDOVER_PHI3").is_none());
    }

    #[test]
    fn solar_contract_loads_and_offsets_follow_e52() {
        // S1 项 D：独立契约 qy_solar.json，不动现有 5 份；E.5.2 演示中值
        let sc = solar();
        assert_eq!(sc.terms.len(), 24);
        assert_eq!(sc.grade, "C");
        assert_eq!(sc.src, "②");
        // 冷侧：小寒/大寒 2.5；立冬~冬至 1.5；立春~惊蛰 1.0；其余 0
        assert_eq!(sc.delta.cold_offset("xiaohan"), 2.5);
        assert_eq!(sc.delta.cold_offset("lidong"), 1.5);
        assert_eq!(sc.delta.cold_offset("lichun"), 1.0);
        assert_eq!(sc.delta.cold_offset("chunfen"), 0.0);
        assert_eq!(sc.delta.cold_offset("unknown_term"), 0.0);
        // 热侧：小满~夏至 −0.75；小暑/大暑 −1.5；立秋/处暑 −0.75；其余 0
        assert_eq!(sc.delta.heat_offset("xiaoshu"), -1.5);
        assert_eq!(sc.delta.heat_offset("xiaoman"), -0.75);
        assert_eq!(sc.delta.heat_offset("lidong"), 0.0);
        // 现有 5 份契约的数值未被节气扩展改动（抽检；12-20 标定后 M_HSI τ=39.4）
        assert_eq!(profile("air:Z1.2").unwrap().objects[0].tau.as_one(), Some(39.4));
        assert_eq!(effects().len(), 15);
    }

    #[test]
    fn onsite_calibration_provenance_is_recorded_and_scoped() {
        // 12-20 契约内容标定：只有 air:Z1.2 的 5 个判据对象升为 ①/C 并带溯源；NH3（无读数）与其余三档仍 ◇D
        assert_eq!(profiles_version(), "QY-PC-1.1");
        let z12 = profile("air:Z1.2").unwrap();
        let cal = z12.calibration.as_ref().expect("air:Z1.2 应有 calibration 记录");
        assert_eq!(cal["ref"], "onsite:NJ01:20261220");
        assert_eq!(cal["pc_ver"], "QY-PC-1.1");
        assert_eq!(cal["frames"], 395);
        let by = |code: &str| z12.objects.iter().find(|o| o.code == code).unwrap();
        for code in ["M_HSI", "cold", "RH", "wind", "RL"] {
            let o = by(code);
            assert_eq!(o.grade.as_deref(), Some("C"), "{code} 标定后应为 C");
            assert_eq!(o.grade_src.as_deref(), Some("①"), "{code} 来源号应为 ①");
            let c = o.cal.as_ref().unwrap_or_else(|| panic!("{code} 缺 cal 溯源"));
            assert!(c["n"].as_u64().unwrap_or(0) >= 100, "{code} cal.n 异常: {c}");
            assert!(c["method"].as_str().unwrap_or("").contains("P"), "{code} cal.method: {c}");
        }
        // NH3：窗口内无读数，保留演示 D/②、无 cal
        let nh3 = by("NH3");
        assert_eq!((nh3.grade.as_deref(), nh3.grade_src.as_deref(), nh3.cal.is_some()), (Some("D"), Some("②"), false));
        // 其余三档仍为演示 D、无 calibration
        for key in ["air:Z2.1", "air:Z1.1", "water:Z6.1"] {
            let p = profile(key).unwrap();
            assert!(p.calibration.is_none(), "{key} 不应带 calibration");
            assert!(p.objects.iter().all(|o| o.grade.as_deref() == Some("D") && o.cal.is_none()), "{key} 仍应全 D");
        }
        // 档案聚合级仍 D（D.3.1 取最低级：NH3 未标定 → 档案整体仍 D，保守）
        assert_eq!(profile_grade("air:Z1.2"), Some("D"));
        // 标定后的具体数值（与 datasets/onsite_calibration_report.md 一致）
        assert_eq!(by("cold").tau.as_one(), Some(-1.3));
        assert_eq!(by("cold").dc.as_one(), Some(1.1));
        assert_eq!(by("RH").tau.as_two(), Some([62.0, 86.0]));
        assert_eq!(by("RH").dc.as_two(), Some([15.1, 10.0]));
        assert_eq!(by("wind").tau.as_two(), Some([1.2, 2.8]));
        assert_eq!(by("wind").dc.as_two(), Some([0.5, 0.5]));
        assert_eq!((by("RL").tau.as_one(), by("RL").dc.as_one()), (Some(314.0), Some(232.0)));
        assert_eq!(by("RL").cal.as_ref().unwrap()["n"], 161);
    }

    #[test]
    fn contract_copies_match_originals_when_present() {
        // contract/ 是 原材料/数据契约/ 的副本；本地有原件时校验同源（无原件则跳过）
        let orig_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../原材料/数据契约");
        for (name, embedded) in [
            ("qy_config.json", CONFIG_JSON),
            ("qy_cases.json", CASES_JSON),
            ("qy_profiles.json", PROFILES_JSON),
            ("qy_effects.json", EFFECTS_JSON),
            ("qy_actuators.json", ACTUATORS_JSON),
            ("qy_solar.json", SOLAR_JSON),
            ("qy_residence.json", RESIDENCE_JSON),
            ("qy_light.json", LIGHT_JSON),
        ] {
            let p = orig_dir.join(name);
            if let Ok(orig) = std::fs::read_to_string(&p) {
                assert_eq!(embedded.trim_end(), orig.trim_end(), "{name} 副本与原材料不一致，请同步 contract/");
            }
        }
    }
}
