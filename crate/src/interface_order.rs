//! interface_order：QYD-I 接口单（S2 / 接入设计稿 项 C / 06-气阳 D.2 · D.3.8 · D.21 · E.3.6）
//!
//! 定位：下游（宋术 / 指南 / Φ₁ / Φ₃ / Φ₄）**请求 → 一次性交付**的只读接口单。
//! 必备段 H S M I L；**不判等级、不出方案、不作诊断**（`no_grade = true` 恒真，不走状态机）；
//! 只做「命令行 / HTTP 计算返回」，**不落库**（12-20 拍板：不建 `interface_orders` 表，11 表不动）。
//!
//! 口径（逐条按原文）：
//!   * 单号 `QYD-I-{场地码}-{YYYYMMDD}-{HHMM}-001-v1`（`eval_ts` + 时区显式传入，B1 不读时钟）；
//!   * IA（E.3.6）：`QI.IA.01–05` = `clip(max_{j∈象x,判据层} r_j, 0, 1)`，**G 用 r**，只取判据层对象；
//!     `QI.IA.06` = `S_QY = 1 − min_j h_j`（**用 h，不得与 G 互填**）；`QI.IA.07` = `level_issued` +
//!     `level_calc` + `critical`；`QI.IA.08` = `p_exp`（group 单元记 `N/A`）；
//!   * 象归属（D.3.4 / 7.1 / E.2）：热应激←M_HSI/HCSI、冷应激←cold、辐射←RL（空气）/（水→水温 Tw）、
//!     湿度←RH（空气）/ NH3N、pH（水→雨象溶质，D.19 G_humidity（溶质））、通风←wind + NH3 + dust + grad
//!     （空气）/ flow + DO（水→风象水流 + 雨象溶氧，D.19：DO 归 G_vent=风象水流+溶氧）；
//!   * 宋术（D.21）：`QI.IB.01` 温度序列 + `ADD = ∫ max(T−T_base,0) dt`（T_base 由宋术给定，缺省 10 ◇）、
//!     `ADD_micro` vs `ADD_station` 与 `deficit_pct = (ADD_micro−ADD_station)/ADD_micro`；
//!     `QI.IB.02` RH/辐射日均；`QI.IB.03` 昆虫指数 **不实现模型**，只留字段 null + grade D + 注明由宋术给；
//!   * 指南：`QI.IB.04` 显著性调制因子（原文仅给调制函数概念、无公式 → 诚实输出 `missing`，不编造）；
//!   * Φ₃：`QI.IB.05` 触发标志位集 + P 段清单（D.6 措施的 QM 码；无措施则空）；
//!   * Φ₄：`QI.IB.06` 应激损失系数（原文无公式 → `missing`，不做经济评估）；
//!   * 全体：`QI.IB.07` σ_QY 下行不确定度（`sigma` 字段有则取中位，否则 null）；
//!   * 记录窗口内**没有复测/执行**的 D.21 场景（如法医时序复核），M 由原始读数算序列 + 日聚合；
//!     `T_micro` 取请求点位读数，`T_station` 取 `WX` 气象站参考读数（`WX.T2M`）。
//!
//! 纯函数：除 `build_from_db`（读库）外全部无 I/O（B1）。

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::contract::{self, ProfileDef};
use crate::core::decide::{self, Computed};
use crate::core::derive::{self, codes, DeriveOptions};
use crate::core::num::{r3, r4};
use crate::core::solar;
use crate::ingest::Reading;

/// 请求方（D.3.8 去向）
pub const REQUESTERS: [&str; 5] = ["宋术", "指南", "PHI1", "PHI3", "PHI4"];

/// 接口单请求（全部显式；B1 不读时钟）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterfaceRequest {
    /// 请求方："宋术" / "指南" / "PHI1" / "PHI3" / "PHI4"
    pub requester: String,
    /// 场地码（site_id，如 VH01）
    pub site_id: String,
    /// 管理单元（unit_id，如 balcony_box）
    pub unit_id: String,
    /// 请求点位（读数 point_id，如 B1）
    pub point_id: String,
    /// 窗口起（UTC ms，含）
    pub window_from_ms: i64,
    /// 窗口止（UTC ms，含）
    pub window_to_ms: i64,
    /// 生成时刻（UTC ms；单号用其本地时刻）
    pub eval_ts: i64,
    /// 判据档案键（如 air:Z1.6 / air:Z1.2 / water:Z6.1）
    pub profile: String,
    /// 时区偏移（分钟，默认 480）
    #[serde(default = "default_tz")]
    pub tz_offset_min: i32,
    /// 宋术 ADD 基温 T_base（°C；None → 10.0 ◇，D.21）
    #[serde(default)]
    pub t_base: Option<f64>,
    /// 站温读数点位（缺省 "WX"；T_station 取 WX.T2M）
    #[serde(default)]
    pub station_point: Option<String>,
    /// 管理单元："individual" / "group"（group 时 IA.08 记 N/A）
    #[serde(default = "default_mgmt")]
    pub management_unit: String,
    /// 簇（如 Z1.6 / Z1.2）；缺省取档案 cluster
    #[serde(default)]
    pub cluster: Option<String>,
    /// 等级（置信）
    #[serde(default)]
    pub grade: Option<String>,
    /// 群体头数
    #[serde(default)]
    pub n_animals: Option<u32>,
    /// 群体暴露比例 p_exp（None → 1.0；group → 记 N/A）
    #[serde(default)]
    pub p_exp: Option<f64>,
    /// 记录窗口内全部读数（由 CLI 从库读入或 JSON 传入）
    #[serde(default)]
    pub readings: Vec<Reading>,
}

fn default_tz() -> i32 {
    480
}
fn default_mgmt() -> String {
    "individual".to_string()
}

// ------------------------------------------------------------------ 输出结构

/// IA 驱动向量与应激度（E.3.6）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IaBlock {
    /// QI.IA.01 G_热应激（雷、雨）
    pub g_heat: f64,
    /// QI.IA.02 G_冷应激（雷、风）
    pub g_cold: f64,
    /// QI.IA.03 G_辐射（电）
    pub g_radiation: f64,
    /// QI.IA.04 G_湿度（雨）
    pub g_humidity: f64,
    /// QI.IA.05 G_通风（风、气体与颗粒物）
    pub g_vent: f64,
    /// QI.IA.06 S_QY（用 h，不得与 G 互填）
    #[serde(rename = "S_QY")]
    pub s_qy: f64,
    /// QI.IA.07 发布级（level_issued）
    pub level_issued: u8,
    /// QI.IA.07 另存计算级（level_calc）
    pub level_calc: u8,
    /// QI.IA.07 critical 标志
    pub critical: bool,
    /// QI.IA.08 p_exp（%；group → None 记 N/A）
    pub p_exp: Option<f64>,
    /// 各 G 分量来自哪些判据对象（可追溯）
    pub g_sources: IndexMap<String, Vec<String>>,
}

/// 日聚合（宋术 D.21 表）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyRow {
    /// 本地日 YYYY-MM-DD
    pub date: String,
    /// 当日小时数（按样本时间跨度/计数）
    pub hours: f64,
    /// 当日 T_micro 均值（请求点位 QT 干球）
    pub t_micro: Option<f64>,
    /// 当日 T_station 均值（WX.T2M）
    pub t_station: Option<f64>,
    /// 微−站（°C）
    pub diff: Option<f64>,
    /// 当日 ADD_micro = Σ max(T_micro−T_base,0)·h
    pub add_micro: Option<f64>,
    /// 当日 ADD_station
    pub add_station: Option<f64>,
}

/// 宋术 ADD 口径对比（QI.IB.01）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AddBlock {
    pub t_base: f64,
    pub add_micro: f64,
    pub add_station: f64,
    /// (ADD_micro − ADD_station) / ADD_micro × 100（%；ADD_micro=0 → None）
    pub deficit_pct: Option<f64>,
    /// 差额（ADD_micro − ADD_station）
    pub diff: f64,
    pub hours: f64,
    /// 站点数据来源（station_point / WX.T2M）
    pub station_source: String,
    pub daily: Vec<DailyRow>,
}

/// 昆虫环境指数（QI.IB.03）：本项目**不实现模型**，只留字段由宋术给
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InsectBlock {
    /// 原文归 ◇D，模型由宋术负责 → 本项目恒 null
    pub value: Option<f64>,
    pub grade: String,
    pub note: String,
}

/// 标注「缺公式/由下游给」的占位块（IB.04 / IB.06）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaceholderBlock {
    pub value: Option<f64>,
    pub status: String,
    pub grade: String,
    pub note: String,
}

/// I 段（接口输出，D.3.8）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterfaceI {
    /// QI.IA.01–08
    pub ia: IaBlock,
    /// QI.IB.01 温度序列 + ADD 对比
    pub ib01: AddBlock,
    /// QI.IB.02 微气候湿度与辐射日均（RH % / 辐射 W/m²）
    pub ib02: Ib02Block,
    /// QI.IB.03 昆虫环境指数（不实现）
    pub ib03: InsectBlock,
    /// QI.IB.04 指南显著性调制因子（原文无公式 → 说明）
    pub ib04: PlaceholderBlock,
    /// QI.IB.05 Φ₃ 触发标志位集 + P 段清单（措施 QM 码）
    pub ib05: Ib05Block,
    /// QI.IB.06 Φ₄ 应激损失系数（原文无公式 → 说明）
    pub ib06: PlaceholderBlock,
    /// QI.IB.07 σ_QY 下行不确定度
    pub ib07: Ib07Block,
    /// 交付时刻（= eval_ts）；签收（ack）由下游回执，不由本线伪造
    pub delivered_at: i64,
    pub ack_at: Option<i64>,
}

/// QI.IB.02：RH 与辐射（日均 + 区间）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Ib02Block {
    pub rh_daily: Vec<Option<f64>>,
    pub rad_daily: Vec<Option<f64>>,
    pub rh_range: Option<[f64; 2]>,
    pub rad_range: Option<[f64; 2]>,
    pub note: Option<String>,
}

/// QI.IB.05：Φ₃ 触发标志位集 + P 段清单
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Ib05Block {
    /// 触发标志位（如 "trigger:M_HSI"）；无触发为空
    pub flags: Vec<String>,
    /// P 段清单（D.6 选出的 QM 措施码）
    pub p_list: Vec<String>,
}

/// QI.IB.07：下行不确定度 σ_QY
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Ib07Block {
    /// 原样透传：键 → σ（来自读数 `sigma` 中位数；无 sigma 则空表）
    pub sigma: IndexMap<String, f64>,
    /// 单位/说明
    pub note: String,
}

/// M 段：微气候快照摘要（D.3.3 子集：只列接口单需要的量）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterfaceM {
    /// 各点位读数摘要：T_db / RH / wind / NH3 / rad
    pub snapshot: IndexMap<String, IndexMap<String, f64>>,
    /// 缺失读数项（诚实标注）
    pub missing: Vec<String>,
    /// 窗口内读数条数
    pub n_readings: usize,
}

/// 输出：接口单（QYD-I）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterfaceOrder {
    pub qyd_id: String,
    /// 恒 "I"
    #[serde(rename = "type")]
    pub kind: String,
    /// 恒 true（不判等级）
    pub no_grade: bool,
    pub requester: String,
    pub site_id: String,
    pub unit_id: String,
    pub point_id: String,
    pub cluster: String,
    pub medium: String,
    pub grade: Option<String>,
    pub management_unit: String,
    pub solar_term: String,
    pub solar_term_zh: String,
    pub issued_at: i64,
    pub window_from_ms: i64,
    pub window_to_ms: i64,
    pub window_hours: f64,
    pub valid_until: String,
    pub m: InterfaceM,
    pub i: InterfaceI,
    /// L 段：目的声明 / 不可变 / 一次性
    pub l: InterfaceL,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterfaceL {
    pub purpose_statement: String,
    pub immutable: bool,
    pub one_shot: bool,
    pub note: String,
    /// 按去向裁剪：本单包含哪些载荷（resent to requester）
    pub to_requester: Vec<String>,
}

// ------------------------------------------------------------------ 象归属（G 分量）

/// 判据对象 code → G 分量桶（air 介质；按 D.3.4 / 7.1 / 附录 B 归属）
pub fn g_bucket(medium: &str, code: &str) -> Option<&'static str> {
    match medium {
        "water" => match code {
            "DO" | "flow" => Some("vent"),   // D.19：DO 溶氧归 vent；flow 水流归 vent（风象）
            "NH3N" | "pH" => Some("humidity"), // 溶质（D.19 G_humidity（溶质））
            "Tw" => Some("radiation"),         // 水温 → 雷象/辐射类（D.19 水温映射）
            _ => None,
        },
        _ => match code {
            "M_HSI" | "HCSI" => Some("heat"),
            "cold" => Some("cold"),
            "RL" => Some("radiation"),
            "RH" => Some("humidity"),
            "wind" | "NH3" | "dust" | "grad" => Some("vent"),
            _ => None,
        },
    }
}

/// 从 `Computed` 提取 G 五分量：`clip(max_{j∈象x} r_j, 0, 1)`（只用判据层 r；不含 S_QY）
pub fn g_vectors(computed: &Computed, medium: &str) -> (IndexMap<String, f64>, IndexMap<String, Vec<String>>) {
    let mut acc: IndexMap<&str, f64> = IndexMap::new();
    for k in ["heat", "cold", "radiation", "humidity", "vent"] {
        acc.insert(k, 0.0);
    }
    let mut src: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut add = |code: &str, r_raw: f64| {
        if let Some(b) = g_bucket(medium, code) {
            let e = acc.entry(b).or_insert(0.0);
            if r_raw > *e {
                *e = r_raw;
            }
            src.entry(b.to_string()).or_default().push(code.to_string());
        }
    };
    match computed {
        Computed::Simple(p) => {
            for pt in &p.points {
                for (code, o) in &pt.objects {
                    // ObjOut.r 已是 r4 舍入值；用 theory 的 r 原始值口径与 decide 输出一致（比较用 r4 值，clip 后 r4）
                    add(code, o.r);
                }
            }
        }
        Computed::Rounds(p) => {
            for rd in &p.composite.rounds {
                for (_pid, code, r) in &rd.objects {
                    add(code, *r);
                }
            }
        }
    }
    let clipped: IndexMap<String, f64> =
        acc.iter().map(|(k, v)| (k.to_string(), r4(v.clamp(0.0, 1.0)))).collect();
    (clipped, src)
}

// ------------------------------------------------------------------ 主入口

/// 生成模块默认 T_base（D.21 ◇ 10 °C；实际由宋术给定）
pub const DEFAULT_T_BASE: f64 = 10.0;

/// 纯函数入口：给定请求与读数 → 接口单（不判等级、不落库）
///
/// `profile` 为空串（`""`）表示**无判据档案**：只交数据（IB 段 / M 段），IA 全 0 且不判级
/// （如 D.21 的 Z1.6 犬法医单——本项目契约只建了 air:Z1.2/Z2.1/Z1.1 与 water:Z6.1 四档档案）。
/// 非空且未知的档案键报错（不静默回退）。
pub fn build_interface(req: &InterfaceRequest) -> Result<InterfaceOrder, String> {
    if !(req.window_to_ms > req.window_from_ms) {
        return Err("窗口非法：window_to_ms 必须大于 window_from_ms".into());
    }
    let profile_opt: Option<&'static ProfileDef> = if req.profile.trim().is_empty() {
        None
    } else {
        Some(contract::profile(&req.profile).ok_or_else(|| {
            format!("未知判据档案: {}（可用: {:?}；空串=无档案只交数据）", req.profile, contract::profiles().keys().collect::<Vec<_>>())
        })?)
    };
    let tz = req.tz_offset_min;
    let medium = req
        .profile
        .split(':')
        .next()
        .filter(|m| *m == "water" || *m == "air")
        .map(|s| s.to_string())
        .or_else(|| profile_opt.map(|p| p.medium.clone()))
        .unwrap_or_else(|| "air".to_string());
    let cluster = req.cluster.clone().or_else(|| profile_opt.map(|p| p.cluster.clone())).unwrap_or_default();
    let t_base = req.t_base.unwrap_or(DEFAULT_T_BASE);
    let station_point = req.station_point.clone().unwrap_or_else(|| "WX".to_string());

    // 窗口内、该站点的读数（按 site_id；point 过滤在派生前做）
    let site_id = req.site_id.split('/').next().unwrap_or(&req.site_id).to_string();
    let window_readings: Vec<Reading> = req
        .readings
        .iter()
        .filter(|r| r.site_id == site_id && r.ts >= req.window_from_ms && r.ts <= req.window_to_ms)
        .cloned()
        .collect();

    // —— M 段：微气候快照（请求点位 + 站点）
    let snap_codes: [(&str, &str); 5] = [
        ("T_db", codes::DRY_BULB),
        ("RH", codes::RH),
        ("wind", codes::WIND_SPEED),
        ("NH3", codes::GAS_NH3),
        ("rad", codes::SOLAR_RAD),
    ];
    let mut snapshot: IndexMap<String, IndexMap<String, f64>> = IndexMap::new();
    let mut missing: Vec<String> = Vec::new();
    for (label, code) in snap_codes {
        let vals: Vec<f64> = window_readings
            .iter()
            .filter(|r| r.point_id == req.point_id && r.code == code)
            .map(|r| r.value)
            .collect();
        if vals.is_empty() {
            missing.push(format!("{}:{}", req.point_id, code));
            continue;
        }
        let mean = vals.iter().sum::<f64>() / vals.len() as f64;
        snapshot.entry(req.point_id.clone()).or_default().insert(label.to_string(), r4(mean));
    }
    // 水介质：Tw / DO / pH / NH3N
    if medium == "water" {
        for (label, code) in [("Tw", codes::T_WATER), ("DO", codes::DO), ("pH", codes::PH), ("NH3N", "QT.TD.03")] {
            let vals: Vec<f64> = window_readings
                .iter()
                .filter(|r| r.point_id == req.point_id && r.code == code)
                .map(|r| r.value)
                .collect();
            if vals.is_empty() {
                missing.push(format!("{}:{}", req.point_id, code));
                continue;
            }
            let mean = vals.iter().sum::<f64>() / vals.len() as f64;
            snapshot.entry(req.point_id.clone()).or_default().insert(label.to_string(), r4(mean));
        }
    }

    // —— 管线段：用窗口末读数时刻做一次 derive → decide（不落库、不走状态机）
    // 无判据档案（profile == ""）时跳过 derive/decide：IA 全 0，只交 IB/M 段数据
    let eval_ts = req.window_to_ms;
    let qyd_id = crate::pipeline::make_qyd_id("I", &site_id, req.eval_ts, tz);
    let issue_rules: Vec<contract::IssueRule> = Vec::new(); // I 单不做缺测上调/趋势预升（只交数据）
    let mut points: Vec<contract::PointSpec> = Vec::new();
    let mut computed: Option<Computed> = None;
    if let Some(profile) = profile_opt {
        let kappa = profile.species.as_deref().and_then(derive::kappa_of).unwrap_or(1.8);
        let opt = DeriveOptions { tz_offset_min: tz, kappa_s: kappa, ..DeriveOptions::default() };
        let dp = derive::derive_point_fb(&window_readings, &req.point_id, profile, eval_ts, &opt, None);
        if dp.primary_ok() && !dp.objects.is_empty() {
            points.push(dp.to_point_spec());
        }
    }
    let case = contract::Case {
        id: qyd_id.clone(),
        kind: "I".to_string(),
        medium: medium.clone(),
        cluster: cluster.clone(),
        site: format!("{}/{}", site_id, req.unit_id),
        n_animals: req.n_animals,
        subject: format!("{} 接口交付", req.requester),
        grade: req.grade.clone().or_else(|| Some("C".to_string())),
        pc_ver: Some(crate::contract::profiles_version().to_string()),
        p_exp: req.p_exp.or(Some(1.0)),
        manual_review_required: None,
        points: Some(points.clone()),
        issue_rules: Some(issue_rules),
        trend_uplift: None,
        measures: None,
        after: None,
        forecast: None,
        missing: None,
        rounds: None,
        tau: None,
        dc: None,
        expect: None,
    };
    if profile_opt.is_some() {
        computed = Some(decide::compute(&case));
    }

    // IA.01–05：仅当有可评点位才有 r；无档案/无点位 → 全 0（不编造）
    let (gmap, g_sources, s_qy, level_calc, level_issued, critical) = match &computed {
        Some(computed) => {
            let (g, src) = g_vectors(computed, &medium);
            let (s, lc, li, cr) = match computed {
                Computed::Simple(p) => (
                    p.composite.s_qy,
                    p.composite.level_group_calc,
                    p.composite.level_group_issued,
                    p.points.iter().any(|x| x.critical),
                ),
                Computed::Rounds(p) => (
                    p.composite.s_qy,
                    p.group.level_calc,
                    p.group.level_issued,
                    p.points.iter().any(|x| x.critical),
                ),
            };
            (g, src, s, lc, li, cr)
        }
        None => {
            let mut g = IndexMap::new();
            for k in ["heat", "cold", "radiation", "humidity", "vent"] {
                g.insert(k.to_string(), 0.0);
            }
            (g, IndexMap::new(), 0.0, 0, 0, false)
        }
    };
    let is_group = req.management_unit.eq_ignore_ascii_case("group");
    let p_exp_ia = if is_group { None } else { req.p_exp.or(Some(1.0)) };
    let ia = IaBlock {
        g_heat: *gmap.get("heat").unwrap_or(&0.0),
        g_cold: *gmap.get("cold").unwrap_or(&0.0),
        g_radiation: *gmap.get("radiation").unwrap_or(&0.0),
        g_humidity: *gmap.get("humidity").unwrap_or(&0.0),
        g_vent: *gmap.get("vent").unwrap_or(&0.0),
        s_qy,
        level_issued,
        level_calc,
        critical,
        p_exp: p_exp_ia,
        g_sources,
    };

    // —— IB.01：温度序列 + ADD（按本地日聚合）
    let ib01 = build_add_block(&window_readings, &req.point_id, &station_point, t_base, tz, req.window_from_ms, req.window_to_ms);

    // —— IB.02：RH 与辐射（日均 + 区间）
    let ib02 = build_ib02(&window_readings, &req.point_id, &ib01.daily, tz);

    // —— IB.03：不实现
    let ib03 = InsectBlock {
        value: None,
        grade: "D".to_string(),
        note: "QI.IB.03 昆虫活动环境指数原文归 ◇D 且模型由宋术负责 → 本线不实现、不猜值；由宋术侧给出后回填".to_string(),
    };

    // —— IB.04：指南显著性调制因子（原文 7.3 仅给概念，无公式 → 说明）
    let ib04 = PlaceholderBlock {
        value: None,
        status: "not_implemented_in_model".to_string(),
        grade: "D".to_string(),
        note: "QI.IB.04 指南显著性调制因子：原文 7.3 只给调制函数概念（热应激期阴凉节点显著度指数增长等），未给可执行公式与参数 → 不编造；由指南侧按自身模型消费本单 IA/G 与 M 段".to_string(),
    };

    // —— IB.05：Φ₃ 触发标志位集 + P 段清单（D.6 措施 QM 码；空则空）
    // I 单不生成方案：P 段取判级结果里已有 measures（契约 measures 为空 → 空表）
    let p_list: Vec<String> = computed.as_ref().map(|c| c.measure_codes()).unwrap_or_default();
    let mut flags: Vec<String> = Vec::new();
    if let Some(Computed::Simple(p)) = &computed {
        for pt in &p.points {
            for (code, o) in &pt.objects {
                if o.r > 0.0 {
                    flags.push(format!("trigger:{}", code));
                }
            }
        }
    }
    let ib05 = Ib05Block { flags, p_list };

    // —— IB.06：Φ₄ 应激损失系数（原文无公式 → 说明）
    let ib06 = PlaceholderBlock {
        value: None,
        status: "not_implemented_in_model".to_string(),
        grade: "D".to_string(),
        note: "QI.IB.06 应激损失系数：原文未给可执行公式，且本线不做经济评估（边界）→ 只留字段；需 Φ₄ 侧按自身模型给".to_string(),
    };

    // —— IB.07：σ_QY 下行不确定度（读数 sigma 中位数；无则空表）
    let ib07 = build_ib07(&window_readings, &req.point_id);

    // —— 窗口小时数（按本地日累计）
    let window_hours = ib01.hours;

    let solar_term = solar::solar_term_at(req.eval_ts, tz).unwrap_or("").to_string();
    let purpose = match req.requester.as_str() {
        "宋术" => "forensic timeline review only（时序分析精化输入：ADD / 温度序列）",
        "指南" => "habitat salience modulation input（空间感知动态权重输入）",
        "PHI1" => "Phi1 physiological driver input（G 驱动向量）",
        "PHI3" => "Phi3 intervention flag input（触发标志位与 P 段清单）",
        "PHI4" => "Phi4 stress loss coefficient input（应激损失系数）",
        _ => "interface delivery only",
    };

    // 按去向裁剪的载荷清单
    let to_requester: Vec<String> = match req.requester.as_str() {
        "宋术" => vec!["QI.IB.01".into(), "QI.IB.02".into(), "QI.IB.03".into(), "QI.IB.07".into()],
        "指南" => vec!["QI.IB.04".into(), "QI.IB.07".into()],
        "PHI1" => vec!["QI.IA.01".into(), "QI.IA.02".into(), "QI.IA.03".into(), "QI.IA.04".into(), "QI.IA.05".into()],
        "PHI3" => vec!["QI.IB.05".into()],
        "PHI4" => vec!["QI.IB.06".into()],
        _ => Vec::new(),
    };

    Ok(InterfaceOrder {
        qyd_id,
        kind: "I".to_string(),
        no_grade: true,
        requester: req.requester.clone(),
        site_id,
        unit_id: req.unit_id.clone(),
        point_id: req.point_id.clone(),
        cluster,
        medium,
        grade: req.grade.clone().or_else(|| Some("C".to_string())),
        management_unit: if is_group { "group".to_string() } else { "individual".to_string() },
        solar_term: solar_term.clone(),
        solar_term_zh: solar::term_name_zh(&solar_term).to_string(),
        issued_at: req.eval_ts,
        window_from_ms: req.window_from_ms,
        window_to_ms: req.window_to_ms,
        window_hours,
        valid_until: "one_shot".to_string(),
        m: InterfaceM { snapshot, missing, n_readings: window_readings.len() },
        i: InterfaceI {
            ia,
            ib01,
            ib02,
            ib03,
            ib04,
            ib05,
            ib06,
            ib07,
            delivered_at: req.eval_ts,
            ack_at: None,
        },
        l: InterfaceL {
            purpose_statement: purpose.to_string(),
            immutable: true,
            one_shot: true,
            note: "不判等级、不出方案、不作诊断；一次性交付；ADD 口径差异由宋术核验".to_string(),
            to_requester,
        },
    })
}

/// IB.01：按本地日聚合 T_micro（点位干球）/ T_station（WX.T2M）→ 日均 / 微站差 / ADD
fn build_add_block(
    readings: &[Reading],
    point_id: &str,
    station_point: &str,
    t_base: f64,
    tz: i32,
    from_ms: i64,
    to_ms: i64,
) -> AddBlock {
    use std::collections::BTreeMap;
    // 站点温度：优先 WX.T2M；若没有则退到气象站点 WX 的任意温度（或 QR.RA.01 在 station_point）
    let pick_series = |code: &str, point: &str| -> Vec<(i64, f64)> {
        let mut v: Vec<(i64, f64)> = readings
            .iter()
            .filter(|r| r.point_id == point && r.code == code && r.ts >= from_ms && r.ts <= to_ms)
            .map(|r| (r.ts, r.value))
            .collect();
        v.sort_by_key(|x| x.0);
        v
    };
    let micro = pick_series(codes::DRY_BULB, point_id);
    let mut station = pick_series("WX.T2M", station_point);
    if station.is_empty() {
        station = pick_series(codes::DRY_BULB, station_point);
    }
    // 按本地日分组：微（点位）与站（WX）各算日均、小时数、ADD
    let day_of = |ts: i64| -> String { derive::local_day(ts, tz) };
    let mut m_by_day: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
    for (ts, v) in &micro {
        m_by_day.entry(day_of(*ts)).or_default().push((*ts, *v));
    }
    let mut s_by_day: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
    for (ts, v) in &station {
        s_by_day.entry(day_of(*ts)).or_default().push((*ts, *v));
    }
    // 用读数采样间隔估算覆盖小时：小时数 = (末−首)/3600000 + 名义步长（15min=0.25h）/ …… 
    // 这里按 D.21 口径：每日小时数取首末时间差 + 一个采样步长（无步长信息时按 15 min）；上限 24
    let hours_of = |xs: &[(i64, f64)], fallback: f64| -> f64 {
        if xs.len() < 2 {
            return fallback.min(24.0);
        }
        let span = (xs.last().unwrap().0 - xs.first().unwrap().0) as f64 / 3_600_000.0;
        let step = span / (xs.len() - 1) as f64;
        (span + step).min(24.0)
    };
    let maybe_step = {
        // 用微序列整体步长推断（若站点序列更密则用站点）
        let mut steps: Vec<f64> = Vec::new();
        for xs in m_by_day.values().chain(s_by_day.values()) {
            if xs.len() >= 2 {
                steps.push((xs[1].0 - xs[0].0) as f64 / 3_600_000.0);
            }
        }
        steps.iter().cloned().fold(f64::INFINITY, f64::min)
    };
    let default_step = if maybe_step.is_finite() && maybe_step > 0.0 { maybe_step } else { 0.25 };
    // 日集合：微序列日（若有）+ 站点日（若有）；窗口内有几天就列几天（哪怕缺一天）
    let mut days: Vec<String> = Vec::new();
    for d in m_by_day.keys().chain(s_by_day.keys()) {
        if !days.contains(d) {
            days.push(d.clone());
        }
    }
    days.sort();
    // 若完全没有温度读数，也要给出窗口内的日（空值），以保持 D.21 表结构
    if days.is_empty() {
        let mut t = from_ms;
        while t <= to_ms {
            let d = day_of(t);
            if !days.contains(&d) {
                days.push(d);
            }
            t += 86_400_000;
        }
    }
    let mean = |xs: &[(i64, f64)]| -> Option<f64> {
        if xs.is_empty() {
            None
        } else {
            Some(xs.iter().map(|x| x.1).sum::<f64>() / xs.len() as f64)
        }
    };
    let mut daily: Vec<DailyRow> = Vec::new();
    let mut add_micro = 0.0f64;
    let mut add_station = 0.0f64;
    let mut hours_total = 0.0f64;
    for d in &days {
        let mv = m_by_day.get(d).cloned().unwrap_or_default();
        let sv = s_by_day.get(d).cloned().unwrap_or_default();
        // 小时数：优先用微序列；无微用站；两者皆无 → 名义步长（保证 ADD 0）
        let h = if !mv.is_empty() {
            hours_of(&mv, default_step)
        } else if !sv.is_empty() {
            hours_of(&sv, default_step)
        } else {
            0.0
        };
        let t_micro = mean(&mv);
        let t_station = mean(&sv);
        let diff = match (t_micro, t_station) {
            (Some(a), Some(b)) => Some(r3(a - b)),
            _ => None,
        };
        let am = t_micro.map(|t| r3((t - t_base).max(0.0) * h));
        let as_ = t_station.map(|t| r3((t - t_base).max(0.0) * h));
        add_micro += am.unwrap_or(0.0);
        add_station += as_.unwrap_or(0.0);
        hours_total += h;
        daily.push(DailyRow {
            date: d.clone(),
            hours: r3(h),
            t_micro: t_micro.map(r3),
            t_station: t_station.map(r3),
            diff,
            add_micro: am,
            add_station: as_,
        });
    }
    let diff = r3(add_micro - add_station);
    let deficit_pct = if add_micro > 0.0 { Some(r3((add_micro - add_station) / add_micro * 100.0)) } else { None };
    AddBlock {
        t_base,
        add_micro: r3(add_micro),
        add_station: r3(add_station),
        deficit_pct,
        diff,
        hours: r3(hours_total),
        station_source: format!("{}.T2M（缺省回退 {}.QR.RA.01）", station_point, station_point),
        daily,
    }
}

/// IB.02：RH / 辐射日均与区间
fn build_ib02(readings: &[Reading], point_id: &str, daily: &[DailyRow], tz: i32) -> Ib02Block {
    use std::collections::BTreeMap;
    let by_day = |code: &str| -> Vec<Option<f64>> {
        let mut m: BTreeMap<String, f64> = BTreeMap::new();
        for r in readings.iter().filter(|r| r.point_id == point_id && r.code == code) {
            let d = derive::local_day(r.ts, tz);
            *m.entry(d).or_insert(0.0) += r.value;
        }
        let cnt_by_day: BTreeMap<String, usize> = readings
            .iter()
            .filter(|r| r.point_id == point_id && r.code == code)
            .fold(BTreeMap::new(), |mut a, r| {
                *a.entry(derive::local_day(r.ts, tz)).or_insert(0) += 1;
                a
            });
        daily
            .iter()
            .map(|d| m.get(&d.date).map(|sum| r3(sum / *cnt_by_day.get(&d.date).unwrap_or(&1) as f64)))
            .collect()
    };
    let rh_daily = by_day(codes::RH);
    let rad_daily = by_day(codes::SOLAR_RAD);
    let range_of = |rs: &[f64]| -> Option<[f64; 2]> {
        if rs.is_empty() {
            None
        } else {
            let lo = rs.iter().cloned().fold(f64::INFINITY, f64::min);
            let hi = rs.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            Some([r3(lo), r3(hi)])
        }
    };
    let rh_vals: Vec<f64> = readings.iter().filter(|r| r.point_id == point_id && r.code == codes::RH).map(|r| r.value).collect();
    let rad_vals: Vec<f64> = readings.iter().filter(|r| r.point_id == point_id && r.code == codes::SOLAR_RAD).map(|r| r.value).collect();
    Ib02Block {
        rh_daily,
        rad_daily,
        rh_range: range_of(&rh_vals),
        rad_range: range_of(&rad_vals),
        note: Some("GI.IB.02 按请求点位读数日均；无 WX 辐射读数时 rad_daily 为 null".to_string()),
    }
}

/// IB.07：σ_QY（读数 sigma 的中位数；无 sigma 数据 → 空表）
fn build_ib07(readings: &[Reading], point_id: &str) -> Ib07Block {
    let mut by_code: IndexMap<String, Vec<f64>> = IndexMap::new();
    for r in readings.iter().filter(|r| r.point_id == point_id) {
        if let Some(s) = r.sigma {
            by_code.entry(r.code.clone()).or_default().push(s);
        }
    }
    let mut sigma: IndexMap<String, f64> = IndexMap::new();
    for (code, mut v) in by_code {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = v.len();
        let med = if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 };
        sigma.insert(code, r4(med));
    }
    let has = !sigma.is_empty();
    Ib07Block {
        sigma,
        note: if has {
            "QI.IB.07 下行不确定度：取窗口内各读数 code 的 sigma 中位数（读数未带 sigma 时该 code 缺省）".to_string()
        } else {
            "QI.IB.07 下行不确定度：窗口内读数未提供 sigma → 空表（不编造）；需下游按自身 RMSE 或读数 sigma 补".to_string()
        },
    }
}

// ------------------------------------------------------------------ 读库入口（便捷）

/// 从 SQLite 库读窗口内读数并生成接口单（读库函数；核心计算仍为纯函数）
pub fn build_from_db(conn: &rusqlite::Connection, mut req: InterfaceRequest) -> Result<InterfaceOrder, String> {
    let site_id = req.site_id.split('/').next().unwrap_or(&req.site_id).to_string();
    let rs = crate::store::list_readings_window(conn, &site_id, req.window_from_ms, req.window_to_ms)
        .map_err(|e| format!("读库失败: {e}"))?;
    req.readings = rs;
    build_interface(&req)
}

/// 接口单 → Markdown 票面（D.21 版式：①头 ②结论 ④数据交付表 ⑦接口载荷 ⑧签署）
pub fn render_interface_md(o: &InterfaceOrder, tz_offset_min: i32) -> String {
    let mut s = String::new();
    s.push_str(&format!("# 气阳接口单 QYD-I · {}\n\n", o.qyd_id));
    s.push_str(&format!("> 接口单 ｜ {} ｜ 引擎 {}\n\n", o.cluster, crate::ENGINE_VERSION));

    // ① 票头
    s.push_str("## ① 票头\n\n| 字段 | 内容 |\n|---|---|\n");
    s.push_str(&format!("| 单号 | `{}` |\n", o.qyd_id));
    s.push_str(&format!("| 类型 | 接口单（QYD-I）｜ 一次性 ｜ 有效期 {} |\n", o.valid_until));
    s.push_str(&format!("| 场地/单元 | {}/{} ｜ {} ｜ 点位 {} |\n", o.site_id, o.unit_id, o.cluster, o.point_id));
    s.push_str(&format!(
        "| 请求方 | {} ｜ 窗口 {} → {}（{:.1} h） |\n",
        o.requester,
        solar::format_local(o.window_from_ms, tz_offset_min),
        solar::format_local(o.window_to_ms, tz_offset_min),
        o.window_hours
    ));
    s.push_str(&format!(
        "| 生成/交付 | {} ｜ 节气 {}（{}） |\n",
        solar::format_local(o.issued_at, tz_offset_min),
        o.solar_term,
        o.solar_term_zh
    ));
    s.push_str(&format!("| 置信 | {} ｜ 介质 {} ｜ 管理单元 {} |\n", o.grade.as_deref().unwrap_or("—"), o.medium, o.management_unit));

    // ② 结论
    s.push_str("\n## ② 结论\n\n**无分级**（不含 A/P/X/V，`no_grade=true`）；只交付数据。\n");
    if o.i.ib01.add_micro > 0.0 {
        if let Some(pct) = o.i.ib01.deficit_pct {
            s.push_str(&format!(
                "ADD 口径：微气候 ADD_micro={:.1}，站温 ADD_station={:.1}（T_base={:.1} °C）；差额 {:.1}，站温口径{} {:.1}%。\n",
                o.i.ib01.add_micro,
                o.i.ib01.add_station,
                o.i.ib01.t_base,
                o.i.ib01.diff,
                if pct >= 0.0 { "低估" } else { "高估" },
                pct.abs()
            ));
        }
    }

    // ③ 不适用
    s.push_str("\n## ③ 不适用\n\nA/P/X/V 段不适用（接口单只含 H S M I L）。\n");

    // ④ 数据交付
    s.push_str("\n## ④ 数据交付（M 段摘要）\n\n");
    if !o.i.ib01.daily.is_empty() {
        s.push_str("| 日期 | h | T_micro | T_station | 微−站 | ADD_micro | ADD_station |\n|---|---|---|---|---|---|---|\n");
        for d in &o.i.ib01.daily {
            let f = |x: Option<f64>| x.map(|v| format!("{v:.1}")).unwrap_or_else(|| "—".to_string());
            s.push_str(&format!(
                "| {} | {:.1} | {} | {} | {} | {} | {} |\n",
                &d.date[5..],
                d.hours,
                f(d.t_micro),
                f(d.t_station),
                f(d.diff),
                f(d.add_micro),
                f(d.add_station)
            ));
        }
        s.push_str(&format!(
            "| **合计** | **{:.1}** | — | — | — | **{:.1}** | **{:.1}** |\n",
            o.i.ib01.hours, o.i.ib01.add_micro, o.i.ib01.add_station
        ));
    }
    s.push_str(&format!(
        "\n`ADD=∫max(T_env−T_base,0)dt`，T_base={:.1} °C；站温来源 {}。\n",
        o.i.ib01.t_base, o.i.ib01.station_source
    ));

    // ⑦ 接口载荷
    s.push_str("\n## ⑦ 接口载荷\n\n| 载荷 | 值 |\n|---|---|\n");
    let ia = &o.i.ia;
    s.push_str(&format!(
        "| QI.IA.01 G_热应激 | {:.4} |\n| QI.IA.02 G_冷应激 | {:.4} |\n| QI.IA.03 G_辐射 | {:.4} |\n| QI.IA.04 G_湿度 | {:.4} |\n| QI.IA.05 G_通风 | {:.4} |\n",
        ia.g_heat, ia.g_cold, ia.g_radiation, ia.g_humidity, ia.g_vent
    ));
    s.push_str(&format!(
        "| QI.IA.06 S_QY | {:.3} |\n| QI.IA.07 等级 | issued={} / calc={} / critical={} |\n",
        ia.s_qy, ia.level_issued, ia.level_calc, ia.critical
    ));
    let pexp = match ia.p_exp {
        Some(v) => format!("{:.2}", v),
        None => "N/A".to_string(),
    };
    s.push_str(&format!("| QI.IA.08 p_exp | {} |\n", pexp));
    s.push_str(&format!(
        "| QI.IB.01 ADD | micro={:.1} / station={:.1} / deficit={} |\n",
        o.i.ib01.add_micro,
        o.i.ib01.add_station,
        o.i.ib01.deficit_pct.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "—".into())
    ));
    s.push_str(&format!(
        "| QI.IB.03 昆虫指数 | {}（{}） |\n",
        o.i.ib03.value.map(|v| format!("{v}")).unwrap_or_else(|| "null".into()),
        o.i.ib03.note
    ));
    s.push_str(&format!(
        "| QI.IB.04 指南调制 | {}（{}） |\n",
        o.i.ib04.status, o.i.ib04.note
    ));
    s.push_str(&format!(
        "| QI.IB.05 Φ₃ 标志位 | flags={:?} ｜ P 段={:?} |\n",
        o.i.ib05.flags, o.i.ib05.p_list
    ));
    s.push_str(&format!(
        "| QI.IB.06 Φ₄ 损失系数 | {}（{}） |\n",
        o.i.ib06.status, o.i.ib06.note
    ));
    let sig: Vec<String> = o.i.ib07.sigma.iter().map(|(k, v)| format!("{k}={v}")).collect();
    s.push_str(&format!(
        "| QI.IB.07 σ_QY | {} |\n",
        if sig.is_empty() { "空表（读数无 sigma）".to_string() } else { sig.join(" ") }
    ));
    s.push_str(&format!("| 交付/签收 | delivered={} ｜ ack={} |\n", o.i.delivered_at, o.i.ack_at.map(|v| v.to_string()).unwrap_or_else(|| "待下游回执".into())));
    s.push_str(&format!("| 按去向载荷 | {:?} |\n", o.l.to_requester));

    // ⑧ 签署与提示
    s.push_str("\n## ⑧ 签署与提示\n\n");
    s.push_str(&format!("- 用途声明：{}\n", o.l.purpose_statement));
    s.push_str("- **不判等级、不出方案、不作诊断**；一次性交付；`immutable=true`。\n");
    s.push_str(&format!("- {}\n", o.l.note));
    if !o.m.missing.is_empty() {
        s.push_str(&format!("- 缺失读数：{}\n", o.m.missing.join("、")));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::Reading;

    fn rd(point: &str, code: &str, ts: i64, v: f64) -> Reading {
        Reading::sample("VH01", point, code, ts, v, 0)
    }

    /// 2026-11-10 00:00 +08
    const T_FROM: i64 = 1_794_240_000_000;
    /// 2026-11-13 09:00 +08
    const T_TO: i64 = 1_794_531_600_000;
    /// 2026-11-13 09:30 +08
    const T_EVAL: i64 = 1_794_533_400_000;

    fn d21_readings() -> Vec<Reading> {
        // D.21 表：11-10 T_micro 18.6 / T_station 15.2；11-11 17.9/14.1；11-12 18.2/14.8；11-13 17.4/13.6
        // 每日小时：24/24/24/9（= 81h）。用 24h 内每 1h 一个样本近似 → 日均 = 值、小时数 = 24/9。
        let mut out = Vec::new();
        let days: [(&str, &str, i64, f64, f64, i64); 4] = [
            ("2026-11-10", "2026-11-10", 24, 18.6, 15.2, 0),
            ("2026-11-11", "2026-11-11", 24, 17.9, 14.1, 24),
            ("2026-11-12", "2026-11-12", 24, 18.2, 14.8, 48),
            ("2026-11-13", "2026-11-13", 9, 17.4, 13.6, 72),
        ];
        for (_s, _e, hours, tm, ts_, off_h) in days {
            for h in 0..hours {
                let ts = T_FROM + (off_h + h) * 3_600_000;
                out.push(rd("B1", codes::DRY_BULB, ts, tm));
                // 站温用 WX.T2M（site VH01）
                let mut w = Reading::sample("VH01", "WX", "WX.T2M", ts, ts_, 0);
                w.source = "model".into();
                out.push(w);
                out.push(rd("B1", codes::RH, ts, 60.0));
            }
        }
        // 最后一条在 11-13 08:00（9h 覆盖：00:00..08:00）→ window_to 09:00
        out
    }

    fn base_req() -> InterfaceRequest {
        InterfaceRequest {
            requester: "宋术".into(),
            site_id: "VH01".into(),
            unit_id: "balcony_box".into(),
            point_id: "B1".into(),
            window_from_ms: T_FROM,
            window_to_ms: T_TO,
            eval_ts: T_EVAL,
            profile: "".into(),
            tz_offset_min: 480,
            t_base: Some(10.0),
            station_point: None,
            management_unit: "individual".into(),
            cluster: Some("Z1.6".into()),
            grade: Some("C".into()),
            n_animals: Some(1),
            p_exp: Some(1.0),
            readings: d21_readings(),
        }
    }

    #[test]
    fn d21_add_case_reproduces_text() {
        // D.21：T_base=10 → ADD_micro 659.4、ADD_station 370.8、deficit 43.8%
        let o = build_interface(&base_req()).unwrap();
        assert_eq!(o.kind, "I");
        assert!(o.no_grade);
        assert_eq!(o.qyd_id, "QYD-I-VH01-20261113-0930-001-v1");
        assert_eq!(o.i.ib01.daily.len(), 4);
        let d0 = &o.i.ib01.daily[0];
        assert_eq!(d0.date, "2026-11-10");
        assert!((d0.hours - 24.0).abs() < 1e-9);
        assert!((d0.t_micro.unwrap() - 18.6).abs() < 0.05);
        assert!((d0.t_station.unwrap() - 15.2).abs() < 0.05);
        assert!((d0.diff.unwrap() - 3.4).abs() < 0.05);
        assert!((d0.add_micro.unwrap() - 206.4).abs() < 0.1, "{:?}", d0.add_micro);
        assert!((d0.add_station.unwrap() - 124.8).abs() < 0.1);
        // 合计
        assert!((o.i.ib01.add_micro - 659.4).abs() < 0.2, "add_micro {}", o.i.ib01.add_micro);
        assert!((o.i.ib01.add_station - 370.8).abs() < 0.2, "add_station {}", o.i.ib01.add_station);
        assert!((o.i.ib01.deficit_pct.unwrap() - 43.8).abs() < 0.2, "deficit {:?}", o.i.ib01.deficit_pct);
        assert!((o.i.ib01.diff - 288.6).abs() < 0.2);
        // 节气：11-13 09:30 → 立冬
        assert_eq!(o.solar_term, "lidong");
    }

    #[test]
    fn ia_g_uses_r_and_s_qy_uses_h_not_swapped() {
        // 热环境读数：T=36, RH=40, wind=0.2, NH3=20, rad=800 → M_HSI 高、NH3 r>0
        let ts = T_TO - 60_000;
        let mut rs = d21_readings();
        for (code, v) in [
            (codes::DRY_BULB, 36.0),
            (codes::RH, 40.0),
            (codes::WIND_SPEED, 0.2),
            (codes::GAS_NH3, 20.0),
            (codes::SOLAR_RAD, 800.0),
        ] {
            rs.push(rd("B1", code, ts, v));
        }
        let mut req = base_req();
        req.profile = "air:Z1.2".into(); // 有档案才有判据层 r → G 有值
        req.cluster = Some("Z1.2".into());
        req.readings = rs;
        let o = build_interface(&req).unwrap();
        let ia = &o.i.ia;
        // G 分量 ∈ [0,1]（clip）；G_通风 来自 NH3/wind；G_热 来自 M_HSI
        for g in [ia.g_heat, ia.g_cold, ia.g_radiation, ia.g_humidity, ia.g_vent] {
            assert!((0.0..=1.0).contains(&g), "G 越界 {g}");
        }
        assert!(ia.g_heat > 0.0, "热应激 G 应 > 0: {:?}", ia.g_sources);
        assert!(ia.g_vent > 0.0, "通风 G 应 > 0（NH3）: {:?}", ia.g_sources);
        // S_QY = 1 − min h 用 h：与 G 不是同源；G_heat 已 clip 到 ≤1，S_QY 也应 ≤1
        assert!((0.0..=1.0).contains(&ia.s_qy));
        // 可追溯：G 来源含判据 code
        assert!(ia.g_sources.values().flatten().any(|c| c == "M_HSI"), "{:?}", ia.g_sources);
        // 无方案：P 段空（I 单不生成方案）；标志位列出触发 code
        assert!(o.i.ib05.p_list.is_empty());
        assert!(o.i.ib05.flags.iter().any(|f| f.starts_with("trigger:")));
    }

    #[test]
    fn ungraded_one_shot_and_placeholders_are_honest() {
        let o = build_interface(&base_req()).unwrap();
        assert!(o.no_grade);
        assert!(o.l.immutable && o.l.one_shot);
        assert_eq!(o.valid_until, "one_shot");
        // IB.03 不实现：null + grade D
        assert!(o.i.ib03.value.is_none());
        assert_eq!(o.i.ib03.grade, "D");
        // IB.04 / IB.06 无公式：status 标明、值为 None
        assert!(o.i.ib04.value.is_none() && o.i.ib04.status.contains("not_implemented"));
        assert!(o.i.ib06.value.is_none() && o.i.ib06.status.contains("not_implemented"));
        // IB.05 无措施 → P 段空
        assert!(o.i.ib05.p_list.is_empty());
    }

    #[test]
    fn group_unit_marks_p_exp_na() {
        let mut req = base_req();
        req.management_unit = "group".into();
        let o = build_interface(&req).unwrap();
        assert_eq!(o.management_unit, "group");
        assert!(o.i.ia.p_exp.is_none(), "group 单元 IA.08 应记 N/A");
    }

    #[test]
    fn water_medium_buckets_differ_from_air() {
        // 水介质档案 water:Z6.1：DO→vent、pH/NH3N→humidity、Tw→radiation
        assert_eq!(g_bucket("water", "DO"), Some("vent"));
        assert_eq!(g_bucket("water", "flow"), Some("vent"));
        assert_eq!(g_bucket("water", "pH"), Some("humidity"));
        assert_eq!(g_bucket("water", "Tw"), Some("radiation"));
        assert_eq!(g_bucket("air", "DO"), None);
        // 空气：NH3 归 vent（不是 humidity）
        assert_eq!(g_bucket("air", "NH3"), Some("vent"));
        assert_eq!(g_bucket("air", "RH"), Some("humidity"));
    }

    #[test]
    fn render_md_has_d21_sections() {
        let o = build_interface(&base_req()).unwrap();
        let md = render_interface_md(&o, 480);
        assert!(md.contains("接口单"));
        assert!(md.contains("QYD-I-VH01-20261113-0930-001-v1"));
        assert!(md.contains("无分级"));
        assert!(md.contains("ADD_micro=659.4"));
        assert!(md.contains("QI.IA.01"));
        assert!(md.contains("QI.IB.07"));
        assert!(md.contains("不判等级、不出方案、不作诊断"));
        // 4 天日均表
        assert!(md.contains("11-10"));
        assert!(md.contains("11-13"));
    }

    #[test]
    fn window_filtering_and_validation() {
        // 窗口外读数不计入
        let mut req = base_req();
        req.window_to_ms = T_FROM + 3 * 3_600_000; // 只到 11-10 03:00 → 只 4 个样本？
        let o = build_interface(&req).unwrap();
        assert_eq!(o.i.ib01.daily.len(), 1);
        assert!((o.i.ib01.daily[0].hours - 4.0).abs() < 1e-9, "{:?}", o.i.ib01.daily[0]);
        // 非法窗口
        let mut bad = base_req();
        bad.window_to_ms = bad.window_from_ms - 1;
        assert!(build_interface(&bad).is_err());
        // 未知档案
        let mut badp = base_req();
        badp.profile = "air:NOPE".into();
        assert!(build_interface(&badp).is_err(), "非空未知档案应报错");
        // 空串 = 无档案：只交数据，IA 全 0
        let mut nop = base_req();
        nop.profile = "".into();
        let o = build_interface(&nop).unwrap();
        assert_eq!(o.i.ia.s_qy, 0.0);
        assert_eq!(o.i.ia.g_heat, 0.0);
    }

    #[test]
    fn no_readings_does_not_fabricate() {
        let mut req = base_req();
        req.readings = Vec::new();
        let o = build_interface(&req).unwrap();
        // 有窗口日但无数据：T/ADD 全是 None，ADD=0，deficit None
        assert_eq!(o.i.ib01.add_micro, 0.0);
        assert_eq!(o.i.ib01.add_station, 0.0);
        assert!(o.i.ib01.deficit_pct.is_none());
        assert!(o.i.ib01.daily.iter().all(|d| d.t_micro.is_none()));
        // S_QY 无点位 → 0（不编造）；IA 全 0
        assert_eq!(o.i.ia.s_qy, 0.0);
        assert_eq!(o.i.ia.level_issued, 0);
        assert!(o.m.snapshot.is_empty() && o.m.missing.len() >= 5);
    }
}
