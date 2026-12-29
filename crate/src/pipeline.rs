//! pipeline：收数 → derive → decide → state → suggest → store → notify 的串线（v0.1）
//!
//! 设计稿 §2.3 数据链：`ingest（收原始量）→ derive（算派生量、组装判据对象）→ decide（纯函数判级）
//! → state（状态机）→ suggest → notify`。本模块是这条链的胶水：
//!   1. 从库里读该站点时间窗内的读数（已落盘，B2）；
//!   2. 按判据档案 `contract/qy_profiles.json` 派生判据对象（窗口对齐 / 超窗降级 / 缺测标记）；
//!   3. 组临时 `Case` 喂给 `decide::compute`（纯函数，1:1 原引擎）；
//!   4. 缺测限制象 → D.10 上调规则（v0.1 用同型场地先验 ◇D 兜底）；M-HSI 60min 外推越级 → D.4.2 规则；
//!   5. `suggest::build_suggest_planned`（D.6 贪心措施 + expected）；
//!   6. 落 `decisions` 表（`INSERT OR IGNORE`，同输入同 `decision_id` 幂等）。
//!
//! 全部输入显式（读数 + `eval_ts` + `SiteContext`），不读系统时钟，同一输入必得同一结论（B1 / T5）。
//! 推送（webhook/看板）由调用方（`web` / CLI）负责，本模块不碰 I/O 之外的副作用。

use indexmap::IndexMap;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::contract::{self, Case, IssueRule, ObjKind, PointSpec};
use crate::core::decide::{self, Computed};
use crate::core::derive::{self, DeriveOptions, DerivedPoint, Freshness};
use crate::actuate::{self, ShadowCommand};
use crate::core::suggest::{build_suggest_planned_with_effects, MeasureContext, MeasurePlan, Suggest};
use crate::core::trend;
use crate::ingest::Reading;
use crate::state::{self, DecisionRecord, TicketState, Track};
use crate::store;

/// 回看窗口：2 h（覆盖趋势外推 60 min 窗口 + 最大对齐窗 5 min）
pub const LOOKBACK_MS: i64 = 2 * 60 * 60 * 1000;
/// 趋势外推最少点数（与 `core::trend` 约定一致）
pub const TREND_MIN_POINTS: usize = 3;
/// D.10 实测频率切换阈值：近 7 日内至少有这么多个「有记录天」才用实测频率，否则回退同型场地先验 ◇D
pub const MIN_LIMIT_DAYS: u32 = 3;

/// 一次评估的站点/场景上下文（静态输入）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteContext {
    /// 完整 site 串（case.site，如 "DF01/barn_south"）；读数 site_id 取其 '/' 前段
    pub site: String,
    /// 判据档案键（如 "air:Z1.2"）
    pub profile: String,
    /// 点位清单（按评估顺序）
    pub points: Vec<String>,
    /// 单据主题（缺省取 site）
    pub subject: Option<String>,
    pub grade: Option<String>,
    pub pc_ver: Option<String>,
    /// 群体暴露比例（p_exp）；None → 1.0（不降级）
    pub p_exp: Option<f64>,
    pub n_animals: Option<u32>,
    /// 物种 κ_s 覆盖；None → 取档案 species → KAPPA_S
    pub kappa_s: Option<f64>,
    /// 节气本地时区偏移（分钟）
    pub tz_offset_min: i32,
    /// 遮阴/辐射修正 ΔT_shade（℃）
    pub d_t_shade: f64,
    /// D.6 预算（相对单位成本之和）；None = 不设上限
    pub budget: Option<f64>,
    /// 当前 Fault 设备（措施健康闸门）
    pub fault_devices: Vec<String>,
    /// 是否冬季（None → 由 eval_ts 节气推）
    pub winter: Option<bool>,
    /// v0.2：时钟偏移超限阈值（ms）；超限读数标降级不进判据。0 = 不判；缺省 1000
    #[serde(default = "default_clock_limit")]
    pub clock_limit_ms: i64,
    /// 数据源降级派生（v0.2 续）：气象 API 等只有 T_db/RH/wind/辐射 时，
    /// 缺失的 T_eq 回退 T_db（ΔT_eq=0，谨慎）、NH3 回退 0（非限制象）、grad 回退 0；
    /// Some(值映射) 时按映射缺省；None = 严格（缺项即 Missing，不出正常结论）
    #[serde(default)]
    pub fallback: Option<IndexMap<String, f64>>,
    /// S1（项 D）：节气阈值修正开关（`[solar] apply` / `--solar-apply`）。
    /// None/false = 只算不叠加（默认，7 单回归与既有判级零影响）；true = 按 `qy_solar.json`
    /// 把 Δτ 叠到 `M_HSI`（热阈下调）与 `cold`（冷预警温度阈值上调）的 τ 上。
    /// `skip_serializing_if` 保证「未开」时上下文指纹与历史完全一致（None 与 Some(false) 都不序列化，
    /// 历史时刻重跑仍命中同 `decision_id` 幂等）。
    #[serde(default, skip_serializing_if = "solar_off")]
    pub solar_apply: Option<bool>,
    /// S4（项 A）：阳宅簇码（"Z1.1" 马 / "Z1.2" 牛）。None = 不算阳宅旁路（默认，7 单回归零影响）。
    /// 纯旁路开关：**不参与序列化**（不进输入指纹），开了也不改 `decision_id`/幂等（同输入同决策）。
    #[serde(default, skip_serializing)]
    pub residence: Option<String>,
    /// D.3.1 双轨收口：payload.grade 策略。None/"case" = 回显单据自报级（默认，
    /// 与 7 单回归 / 历史单完全一致）；Some("min") = 单据级与档案聚合级（D.3.1 所用参数
    /// 最低级，`contract::profile_grade`）取较低者。开启会进 SiteContext 序列化
    /// → `decision_id`/输入指纹随策略变化（与 `solar_apply` 同理，历史单不回填）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade_policy: Option<String>,
}

/// 指纹稳定用：只有显式 Some(true) 才进规范串；None / Some(false) 视为未开、不序列化
fn solar_off(v: &Option<bool>) -> bool {
    !matches!(v, Some(true))
}

impl SiteContext {
    /// 气象参考项降级派生用的缺省映射（T_eq 回退 T_db 由 derive 内部处理，不在此表）
    pub fn weather_fallback() -> IndexMap<String, f64> {
        let mut m = IndexMap::new();
        m.insert("NH3".to_string(), 0.0);
        m.insert("grad".to_string(), 0.0);
        m
    }
}

fn default_clock_limit() -> i64 {
    1000
}

impl SiteContext {
    pub fn new(site: &str, profile: &str, points: &[&str]) -> Self {
        SiteContext {
            site: site.to_string(),
            profile: profile.to_string(),
            points: points.iter().map(|s| s.to_string()).collect(),
            subject: None,
            grade: Some("C".to_string()),
            pc_ver: Some(contract::profiles_version().to_string()),
            p_exp: Some(1.0),
            n_animals: None,
            kappa_s: None,
            tz_offset_min: 480,
            d_t_shade: 0.0,
            budget: None,
            fault_devices: Vec::new(),
            winter: None,
            clock_limit_ms: default_clock_limit(),
            fallback: None,
            solar_apply: None,
            residence: None,
            grade_policy: None,
        }
    }

    pub fn site_id(&self) -> &str {
        self.site.split('/').next().unwrap_or(&self.site)
    }
}

/// 一次评估的产物
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CycleOutcome {
    pub eval_ts: i64,
    /// 整体新鲜度（Fresh < Stale < Missing，取最差）
    pub freshness: Freshness,
    /// 缺测/超窗的限制象（"P1:NH3"）
    pub missing_limiting: Vec<String>,
    /// 全部缺测/超窗对象（"P1:NH3:missing"）
    pub stale_objects: Vec<String>,
    /// 无任何可评位置（数据不可用）：此时 computed/suggest 为 None，不出正常结论（B3）
    pub no_data: bool,
    pub computed: Option<Computed>,
    pub suggest: Option<Suggest>,
    pub plan: Option<MeasurePlan>,
    /// 趋势预升规则（若有）
    pub trend_rule: Option<IssueRule>,
    /// 已落库的决策记录（同输入重复运行幂等）
    pub decision: DecisionRecord,
    /// 本次是否新插入 decisions 表（false = 幂等命中已存在记录）
    pub inserted: bool,
    /// 影子指令（v0.2 actuate 影子模式：只记录不执行；已写入 device_events）
    pub shadow: Vec<ShadowCommand>,
    /// S1（项 D）：本轮 eval_ts 的节气信息（时刻粒度；只作展示/留痕，不进 payload）
    pub solar_term: String,
    /// S1（项 D）：本轮适用且**实际叠加**的节气修正（未开 `solar_apply` 时为空）
    pub solar_modifiers: Vec<SolarModifier>,
    /// S3（项 E）：HCSI 旁路结果（只算不判、不进 payload；档案无 hcsi_defaults 时为 None）
    #[serde(default)]
    pub hcsi: Option<crate::hcsi::HcsiBypass>,
    /// S4（项 A）：阳宅 ANRI 旁路结果（只算不判、不进 payload；`SiteContext.residence` 为 None 时不算）
    #[serde(default)]
    pub residence: Option<crate::core::residence::ResidenceOut>,
}

/// 节气修正明细（叠加到哪个判据、偏移多少、来源）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolarModifier {
    pub name: String,
    pub value: f64,
    pub grade: String,
    pub source: String,
    pub note: String,
}

/// 按节气给档案对象应用 Δτ（纯函数，返回新对象列表与生效明细）。
///
/// 口径（E.5.2 两纪律）：
///   * `cold`（down_low）：冷预警温度阈值**上调** → τ += cold_offset（正=更早预警）；
///   * `M_HSI`（down）：热阈**下调** → τ += heat_offset（负值，如小暑 −1.5 → 72→70.5）；
///   * 其它对象与带值 `band` τ 不动（原文明示 hot_wind_band 属 A6 分支，不在本表）。
/// 仅当偏移非 0 时记录明细（不写「修正 0」的噪声）。
fn apply_solar_delta(profile: &contract::ProfileDef, term: &str, sc: &contract::SolarContract) -> (contract::ProfileDef, Vec<SolarModifier>) {
    let mut p = profile.clone();
    let mut mods = Vec::new();
    let cold = sc.delta.cold_offset(term);
    let heat = sc.delta.heat_offset(term);
    if cold.abs() > 1e-12 || heat.abs() > 1e-12 {
        // 只有 M_HSI/cold 两种判据受影响；逐个对象按 code 叠加（τ 单值才动）
        for o in p.objects.iter_mut() {
            let (offset, name, note) = match o.code.as_str() {
                "cold" if cold.abs() > 1e-12 => {
                    (cold, "cold_tau_offset", format!("{} 冷预警上调 {:+.1}°C → τ_cold {:.1}→{:.1}", crate::core::solar::term_name_zh(term), cold, o.tau.as_one().unwrap_or(0.0), o.tau.as_one().unwrap_or(0.0) + cold))
                }
                "M_HSI" if heat.abs() > 1e-12 => {
                    (heat, "mhsi_tau_offset", format!("{} 热阈 {:+.2} → τ_MHSI {:.2}→{:.2}", crate::core::solar::term_name_zh(term), heat, o.tau.as_one().unwrap_or(0.0), o.tau.as_one().unwrap_or(0.0) + heat))
                }
                _ => continue,
            };
            if let Some(t) = o.tau.as_one() {
                o.tau = contract::Tau::One(t + offset);
                mods.push(SolarModifier {
                    name: name.to_string(),
                    value: offset,
                    grade: sc.grade.clone(),
                    source: format!("E.5.2（{}）", sc.src),
                    note,
                });
            }
        }
    }
    (p, mods)
}

/// 24 节气里的冬季节气（冬季防贼风提示用）
fn is_winter_term(term: Option<&str>) -> bool {
    matches!(term, Some("lidong" | "xiaoxue" | "daxue" | "dongzhi" | "xiaohan" | "dahan" | "lichun"))
}

/// FNV-1a 64（确定性、跨平台、无依赖）
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 输入指纹：读数（按 reading_id 排序）+ 上下文 + eval_ts 的规范串 → FNV-1a 64
pub fn input_fingerprint(readings: &[Reading], ctx: &SiteContext, eval_ts: i64) -> String {
    let mut items: Vec<&Reading> = readings.iter().collect();
    items.sort_by(|a, b| a.reading_id.cmp(&b.reading_id));
    let mut buf = String::new();
    buf.push_str(&eval_ts.to_string());
    buf.push('\n');
    buf.push_str(&serde_json::to_string(ctx).unwrap_or_default());
    buf.push('\n');
    for r in items {
        buf.push_str(&serde_json::to_string(r).unwrap_or_default());
        buf.push('\n');
    }
    format!("fnv1a64:{:016x}", fnv1a64(buf.as_bytes()))
}

/// 单据号：`QYD-{type}-{site}-{YYYYMMDD}-{HHMM}-001-v1`（本地时区由 `tz_offset_min` 显式给出）
/// 同一分钟多次评估由 `decision_id` 区分；序号 v0.1 固定 001（不伪造多单序号）
pub fn make_qyd_id(doc_type: &str, site_id: &str, eval_ts: i64, tz_offset_min: i32) -> String {
    let local_ms = eval_ts + (tz_offset_min as i64) * 60_000;
    let days = local_ms.div_euclid(86_400_000);
    let (y, m, d) = derive::civil_from_days(days);
    let ms_of_day = local_ms.rem_euclid(86_400_000);
    let hh = ms_of_day / 3_600_000;
    let mm = (ms_of_day % 3_600_000) / 60_000;
    format!("QYD-{doc_type}-{site_id}-{y:04}{m:02}{d:02}-{hh:02}{mm:02}-001-v1")
}

/// 决策号：`QYDEC-{site}-{eval_ts}-{指纹后 16 位}`（确定性；同输入同 id → 幂等）
pub fn make_decision_id(site_id: &str, eval_ts: i64, fingerprint: &str) -> String {
    let h = fingerprint.rsplit(':').next().unwrap_or(fingerprint);
    format!("QYDEC-{site_id}-{eval_ts}-{h}")
}

/// D.3.1 取低：`grade_policy="min"` 时，单据级取 `ctx.grade` 与档案聚合级
/// （`contract::profile_grade`，档案全部对象中最低级）较低者；其余值（None/"case"/未知）
/// 保持双轨默认——回显单据自报级（7 单回归 / 历史单不变）。
fn resolve_case_grade(ctx: &SiteContext) -> Option<String> {
    let case_g = ctx.grade.clone();
    if ctx.grade_policy.as_deref() != Some("min") {
        return case_g;
    }
    let agg = contract::profile_grade(&ctx.profile);
    match (case_g, agg) {
        (Some(c), Some(a)) => {
            if contract::grade_rank(&a) > contract::grade_rank(&c) {
                Some(a.to_string())
            } else {
                Some(c)
            }
        }
        (None, Some(a)) => Some(a.to_string()),
        (c, None) => c,
    }
}

fn base_case(ctx: &SiteContext, profile: &contract::ProfileDef, id: &str, points: Vec<PointSpec>, rules: Vec<IssueRule>) -> Case {
    Case {
        id: id.to_string(),
        kind: "A".to_string(),
        medium: profile.medium.clone(),
        cluster: profile.cluster.clone(),
        site: ctx.site.clone(),
        n_animals: ctx.n_animals,
        subject: ctx.subject.clone().unwrap_or_else(|| ctx.site.clone()),
        grade: resolve_case_grade(ctx),
        pc_ver: ctx.pc_ver.clone().or_else(|| Some(contract::profiles_version().to_string())),
        p_exp: ctx.p_exp.or(Some(1.0)),
        manual_review_required: None,
        points: Some(points),
        issue_rules: Some(rules),
        trend_uplift: None,
        measures: None,
        after: None,
        forecast: None,
        missing: None,
        rounds: None,
        tau: None,
        dc: None,
        expect: None,
    }
}

/// 跑一轮评估（`eval_ts` 显式传入，不读时钟）：derive → decide → state → suggest → 落库
pub fn run_cycle(conn: &Connection, ctx: &SiteContext, eval_ts: i64) -> Result<CycleOutcome, String> {
    let profile_ref = contract::profile(&ctx.profile).ok_or_else(|| {
        format!(
            "未知判据档案: {}（可用: {:?}）",
            ctx.profile,
            contract::profiles().keys().collect::<Vec<_>>()
        )
    })?;
    // S1（项 D）节气：时刻粒度判当前节气；`solar_apply=true` 才把 E.5.2 Δτ 叠到判据 τ（默认关闭）
    let solar_term = crate::core::solar::solar_term_at(eval_ts, ctx.tz_offset_min).unwrap_or("").to_string();
    let solar_on = ctx.solar_apply == Some(true) && !solar_term.is_empty();
    let (solar_profile, solar_modifiers) = if solar_on {
        apply_solar_delta(profile_ref, &solar_term, contract::solar())
    } else {
        (profile_ref.clone(), Vec::new())
    };
    let profile = &solar_profile;
    // v0.2 生效配置（反馈飞轮人工导入后）：覆盖 pc_ver 与 D.6 效应表；
    // 指纹含 pc_ver，所以新配置下的决策号会变、旧决策仍可回放（append-only）
    let mut ctx = ctx.clone();
    let active_ver = store::active_config_version(conn).map_err(|e| format!("读配置版本失败: {e}"))?;
    let active_effects = store::active_effects(conn).map_err(|e| format!("读生效效应表失败: {e}"))?;
    if let Some(v) = &active_ver {
        ctx.pc_ver = Some(v.clone());
    }
    let site_id = ctx.site_id().to_string();
    // v0.2：`device_events` 里 status=fault 的风机类设备并入措施健康闸门
    if store::list_device_events(conn).unwrap_or_default().iter().any(|(_, dev, _, st, _, _)| {
        st == "fault" && matches!(dev.as_str(), "fan" | "fan_stage_1" | "fan_stage_2" | "fan_stage_3" | "exhaust_fan")
    }) && !ctx.fault_devices.iter().any(|x| x == "fan")
    {
        ctx.fault_devices.push("fan".to_string());
    }
    let readings = store::list_readings_window(conn, &site_id, eval_ts - LOOKBACK_MS, eval_ts)
        .map_err(|e| format!("读库失败: {e}"))?;
    // v0.2 chrony：时钟偏移超阈值的读数标降级、不进判据（§4）；阈值 0 = 不判
    let clock_limit_ms = ctx.clock_limit_ms;
    let mut readings = readings;
    if clock_limit_ms > 0 {
        readings.retain(|r| !r.clock_offset_ms.map_or(false, |o| crate::chrony::is_clock_out_of_limit(o, clock_limit_ms)));
    }
    let fingerprint = input_fingerprint(&readings, &ctx, eval_ts);
    let decision_id = make_decision_id(&site_id, eval_ts, &fingerprint);

    let kappa = ctx
        .kappa_s
        .or_else(|| profile.species.as_deref().and_then(derive::kappa_of))
        .unwrap_or(1.8);
    let opt = DeriveOptions {
        tz_offset_min: ctx.tz_offset_min,
        kappa_s: kappa,
        d_t_shade: ctx.d_t_shade,
        ..DeriveOptions::default()
    };

    // —— 1. derive：逐点派生判据对象
    let derived: Vec<DerivedPoint> = ctx
        .points
        .iter()
        .map(|pid| derive::derive_point_fb(&readings, pid, profile, eval_ts, &opt, ctx.fallback.as_ref()))
        .collect();

    let mut freshness = Freshness::Fresh;
    let mut missing_limiting: Vec<String> = Vec::new();
    let mut stale_objects: Vec<String> = Vec::new();
    let mut limiting_basis: Vec<String> = Vec::new();
    let day = derive::local_day(eval_ts, ctx.tz_offset_min);
    let from_day = derive::local_day(eval_ts - 6 * 86_400_000, ctx.tz_offset_min);
    for dp in &derived {
        freshness = freshness.max(dp.freshness);
        for o in &dp.derived {
            if o.freshness == Freshness::Fresh {
                // v0.2：累计 limit_freq（该对象当周期是否为限制象：r>0 即正在约束）
                // 有效时间才累计：eval_ts<=0（空库/占位）会落一行 1970-01-01 的脏记录，直接跳过
                if eval_ts > 0 {
                    let is_lim = dp.objects.get(&o.code).map(|s| decide::r_of(s) > 0.0).unwrap_or(false);
                    let _ = store::record_limit_freq(conn, &site_id, &o.code, &day, is_lim);
                }
                continue;
            }
            stale_objects.push(format!("{}:{}:{}", dp.id, o.code, o.freshness.as_str()));
            // D.10 缺测限制象：近 7 日实测频率优先（有记录天 ≥ MIN_LIMIT_DAYS），否则回退同型场地先验 ◇D
            let (miss, total) =
                store::limit_freq_stats(conn, &site_id, &o.code, &from_day, &day).unwrap_or((0, 0));
            let (is_lim, basis) = if total >= MIN_LIMIT_DAYS {
                (miss * 2 >= total, format!("{}:{} 实测近7日 {}/{}", dp.id, o.code, miss, total))
            } else {
                (
                    o.limiting,
                    format!("{}:{} 同型场地先验 ◇D（实测样本 {}/{} 天）", dp.id, o.code, total, MIN_LIMIT_DAYS),
                )
            };
            if is_lim {
                missing_limiting.push(format!("{}:{}", dp.id, o.code));
                limiting_basis.push(basis);
            }
        }
    }

    // 可评位置：主判据（档案首个对象）新鲜才保留（位置失联/主判据缺测 → 该位置不可评）
    let points: Vec<PointSpec> = derived
        .iter()
        .filter(|dp| dp.primary_ok() && !dp.objects.is_empty())
        .map(|dp| dp.to_point_spec())
        .collect();

    // 设备故障（T11）：`device_events` 中 status=fault 的设备所挂点位（evidence JSON 的 point_id）
    // → 该点位不进本轮评估（不出正常结论、suggest 过滤依赖该设备的措施）
    let fault_points: Vec<String> = store::list_device_events(conn)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, _, _, status, _, _)| status == "fault")
        .filter_map(|(_, _, _, _, _, ev)| ev)
        .filter_map(|e| serde_json::from_str::<serde_json::Value>(&e).ok())
        .filter_map(|v| v.get("point_id").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .collect();
    let points: Vec<PointSpec> = points.into_iter().filter(|p| !fault_points.iter().any(|fp| fp == &p.id)).collect();

    // —— 无任何可评位置：数据不可用，不出正常结论（B3）
    if points.is_empty() {
        let qyd_id = make_qyd_id("M", &site_id, eval_ts, ctx.tz_offset_min);
        let payload = serde_json::json!({
            "status": "data_unavailable",
            "data_freshness": freshness.as_str(),
            "missing_limiting": missing_limiting,
            "stale_objects": stale_objects,
            "eval_ts": eval_ts,
            "note": "无新鲜可评读数：不出正常结论（B3）",
        });
        let rec = DecisionRecord {
            decision_id,
            qyd_id,
            ts: eval_ts,
            eval_ts,
            state: TicketState::Draft,
            track: Track::Single,
            parent_id: None,
            child_ids: vec![],
            rule_id: None,
            level_calc: 0,
            level_group_issued: 0,
            // 哨兵：-1 表示 S_QY 未知（不可解释为正常 0.0）
            s_qy: -1.0,
            input_fingerprint: fingerprint,
            payload: serde_json::to_string(&payload).map_err(|e| e.to_string())?,
        };
        let inserted = store::insert_decision(conn, &rec).map_err(|e| format!("落库失败: {e}"))?;
        return Ok(CycleOutcome {
            eval_ts,
            freshness,
            missing_limiting,
            stale_objects,
            no_data: true,
            computed: None,
            suggest: None,
            plan: None,
            trend_rule: None,
            decision: rec,
            inserted,
            shadow: Vec::new(),
            solar_term: solar_term.clone(),
            solar_modifiers: Vec::new(),
            hcsi: None,
            residence: None,
        });
    }

    // —— 2. 发布级调整规则
    let mut issue_rules: Vec<IssueRule> = Vec::new();
    if !missing_limiting.is_empty() {
        let any_emp = limiting_basis.iter().any(|s| s.contains("实测近7日"));
        let evidence = if any_emp {
            format!("D.10 限制象频率（实测）: {}", limiting_basis.join("; "))
        } else {
            format!("同型场地先验 ◇D（v0.2 实测样本不足回退）: {}", limiting_basis.join("; "))
        };
        issue_rules.push(IssueRule {
            rule_id: "D.10-missing-uplift".to_string(),
            reason: format!("缺测限制象: {}", missing_limiting.join(", ")),
            evidence,
            delta: 1,
        });
    }

    // 先算一遍拿当前计算级（用于趋势越级判定；id 占位，不影响判级数值）
    let probe = decide::compute(&base_case(&ctx, profile, "PENDING", points.clone(), issue_rules.clone()));

    // 趋势预升：对主判据为 M-HSI 的位置做 60min 窗口线性外推 1h，预测越级才出规则
    let mut trend_rule: Option<IssueRule> = None;
    if let Computed::Simple(p) = &probe {
        for (i, pt) in points.iter().enumerate() {
            let Some((code, spec)) = pt.objects.iter().next() else { continue };
            if code != "M_HSI" || spec.kind != ObjKind::Down {
                continue;
            }
            let (Some(tau), Some(dc)) = (spec.tau.as_one(), spec.dc.as_one()) else { continue };
            let series = derive::mhsi_series(&readings, &pt.id, eval_ts, derive::WINDOW_TREND_MS, kappa, ctx.d_t_shade);
            let tr = trend::linear_extrapolate(&series, derive::WINDOW_TREND_MS, TREND_MIN_POINTS);
            let current_level = p.points.get(i).map(|x| x.level_calc).unwrap_or(0);
            if let Some(rule) = trend::trend_uplift_rule(&tr, ObjKind::Down, tau, dc, current_level) {
                let evidence = match &tr {
                    trend::Trend::Forecast { value, slope_per_h } => {
                        format!("1h外推: M_HSI→{:.1} ({} 点, 斜率 {:+.1}/h)", value, series.len(), slope_per_h)
                    }
                    trend::Trend::Insufficient { .. } => "forecast".to_string(),
                };
                trend_rule = Some(IssueRule { evidence, ..rule });
                break;
            }
        }
    }
    if let Some(r) = &trend_rule {
        issue_rules.push(r.clone());
    }

    // —— 3. 单据号（按发布级定单据类型）→ 正式 compute
    let issued_probe = probe.level_group_issued();
    let critical_probe = matches!(&probe, Computed::Simple(p) if p.points.iter().any(|x| x.critical));
    let doc_type = state::doc_type_for(issued_probe, critical_probe);
    let qyd_id = make_qyd_id(doc_type, &site_id, eval_ts, ctx.tz_offset_min);
    let mut case = base_case(&ctx, profile, &qyd_id, points.clone(), issue_rules.clone());
    // 原文 D.3.1 / D.10：manual_review 两路触发——D 级参与≥2级决策（decide.rs 按 grade 判），
    // 或缺测象恰为限制象（本线即 D.10-missing-uplift 上调）。后者在 pipeline 侧置位，
    // 走 decide::manual_review_required 的 case 显式标记分支，不改其签名以免影响回归基准。
    if issue_rules.iter().any(|r| r.rule_id == "D.10-missing-uplift") {
        case.manual_review_required = Some(true);
    }
    let computed = decide::compute(&case);

    // —— 4. suggest（D.6 贪心措施 + expected）
    let first_ok = derived.iter().find(|d| d.primary_ok());
    let rh = first_ok.and_then(|d| d.raw.get("RH").copied());
    let t_c = first_ok.and_then(|d| d.raw.get("T_db").copied());
    let winter = ctx.winter.unwrap_or_else(|| is_winter_term(derive::solar_term(eval_ts, ctx.tz_offset_min)));
    let effects_basis = active_effects
        .as_ref()
        .map(|_| format!("飞轮标定配置 {}（回放通过后人工导入）", active_ver.clone().unwrap_or_default()));
    let mctx = MeasureContext {
        medium: profile.medium.clone(),
        rh,
        t_c,
        winter,
        fault_devices: ctx.fault_devices.clone(),
        data_freshness: Some(freshness.as_str().to_string()),
        budget: ctx.budget,
        effects_basis,
    };
    let issued = computed.level_group_issued();
    let critical = matches!(&computed, Computed::Simple(p) if p.points.iter().any(|x| x.critical));
    let ticket_state = state::initial_state(issued, critical);
    let eff_table = active_effects.as_ref().unwrap_or_else(|| contract::effects());
    let (sg, plan) = build_suggest_planned_with_effects(
        &computed,
        &case,
        &mctx,
        eff_table,
        &decision_id,
        eval_ts,
        ticket_state.as_str(),
        "single",
        None,
    );
    let payload = serde_json::to_string(&sg).map_err(|e| e.to_string())?;
    // v0.2 actuate 影子模式：只记录「若要控制会发什么指令」，不执行；仅新决策落库时写，避免幂等重跑重复
    let shadow = actuate::shadow_commands(&sg);

    let rec = DecisionRecord {
        decision_id,
        qyd_id,
        ts: eval_ts,
        eval_ts,
        state: ticket_state,
        track: Track::Single,
        parent_id: None,
        child_ids: vec![],
        rule_id: issue_rules.first().map(|r| r.rule_id.clone()),
        level_calc: computed.level_group_calc(),
        level_group_issued: issued,
        s_qy: computed.s_qy(),
        input_fingerprint: fingerprint,
        payload,
    };
    let inserted = store::insert_decision(conn, &rec).map_err(|e| format!("落库失败: {e}"))?;
    // 影子指令只在新决策落库时写 device_events，避免幂等重跑重复
    if inserted {
        for c in &shadow {
            let ev = serde_json::to_string(c).map_err(|e| e.to_string())?;
            store::insert_device_event(conn, &c.device, eval_ts, "shadow_cmd", Some(&c.qm), &ev)
                .map_err(|e| format!("写影子指令失败: {e}"))?;
        }
    }

    // S3（项 E）：HCSI 旁路（只算不判；不进 payload/判据链/措施；档案无 hcsi_defaults → None）
    let hcsi = crate::hcsi::compute_bypass(&readings, profile, &ctx.points, eval_ts);
    // S4（项 A）：阳宅 ANRI 旁路（只算不判；`ctx.residence` 指定簇码才算；静态项取库内 RS.*/阳宅码读数）
    let residence = ctx.residence.as_deref().and_then(|cluster| {
        let term = crate::core::solar::solar_term_at(eval_ts, ctx.tz_offset_min).unwrap_or("");
        let input = crate::residence_io::build_input_from_readings(
            conn,
            &site_id,
            &ctx.points,
            eval_ts,
            crate::residence_io::ResidenceSource { season: Some(crate::core::residence::season_of_term(term).to_string()) },
        );
        crate::core::residence::compute_by_cluster(&input.input, cluster, contract::residence())
    })
    .map(|mut r| {
        r.note = Some("阳宅旁路（只算不判）：不进 QYD payload、不改 7 单回归".to_string());
        r
    });

    Ok(CycleOutcome {
        eval_ts,
        freshness,
        missing_limiting,
        stale_objects,
        no_data: false,
        computed: Some(computed),
        suggest: Some(sg),
        plan: Some(plan),
        trend_rule,
        decision: rec,
        inserted,
        shadow,
        solar_term,
        solar_modifiers,
        hcsi,
        residence,
    })
}

/// 便捷入口：从库里读指定站点时间窗内读数（供测试/诊断）
pub fn readings_in_window(conn: &Connection, site_id: &str, eval_ts: i64) -> Result<Vec<Reading>, String> {
    store::list_readings_window(conn, site_id, eval_ts - LOOKBACK_MS, eval_ts).map_err(|e| e.to_string())
}

/// 只做派生不落库（供测试/CLI 诊断）
pub fn derive_all(
    readings: &[Reading],
    ctx: &SiteContext,
    eval_ts: i64,
) -> Result<(contract::ProfileDef, Vec<DerivedPoint>, DeriveOptions), String> {
    let profile = contract::profile(&ctx.profile)
        .ok_or_else(|| format!("未知判据档案: {}", ctx.profile))?
        .clone();
    let kappa = ctx
        .kappa_s
        .or_else(|| profile.species.as_deref().and_then(derive::kappa_of))
        .unwrap_or(1.8);
    let opt = DeriveOptions {
        tz_offset_min: ctx.tz_offset_min,
        kappa_s: kappa,
        d_t_shade: ctx.d_t_shade,
        ..DeriveOptions::default()
    };
    let dps = ctx
        .points
        .iter()
        .map(|pid| derive::derive_point_fb(readings, pid, &profile, eval_ts, &opt, ctx.fallback.as_ref()))
        .collect();
    Ok((profile, dps, opt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::derive::codes;
    use crate::ingest::Reading;
    use crate::store;

    /// 2026-07-15 13:30 +08:00（小暑）——评估时刻
    const T0: i64 = 1_784_093_400_000;
    /// 读数采样时刻（评估前 1 分钟）
    const T_R: i64 = T0 - 60_000;

    fn r(point: &str, code: &str, ts: i64, value: f64) -> Reading {
        Reading::sample("DF01", point, code, ts, value, 0)
    }

    /// EX-02 P1 读数（M-HSI 由 T_db/RH/wind 派生 ≈56.3）
    fn ex02_readings(ts: i64) -> Vec<Reading> {
        vec![
            r("P1", codes::DRY_BULB, ts, 13.8),
            r("P1", codes::RH, ts, 66.0),
            r("P1", codes::WIND_SPEED, ts, 0.7),
            r("P1", codes::SOLAR_RAD, ts, 210.0),
            r("P1", codes::GAS_NH3, ts, 6.0),
            // P2：T_eq 调成使 M-HSI = 55.2（同 T_db/RH/wind 基线下）
            r("P2", codes::DRY_BULB, ts, 13.8),
            r("P2", codes::RH, ts, 66.0),
            r("P2", codes::WIND_SPEED, ts, 0.7),
            r("P2", codes::T_EQ, ts, 12.73),
            r("P2", codes::SOLAR_RAD, ts, 210.0),
            r("P2", codes::GAS_NH3, ts, 5.0),
            // P3：M-HSI = 54.3
            r("P3", codes::DRY_BULB, ts, 13.8),
            r("P3", codes::RH, ts, 66.0),
            r("P3", codes::WIND_SPEED, ts, 0.7),
            r("P3", codes::T_EQ, ts, 11.83),
            r("P3", codes::SOLAR_RAD, ts, 200.0),
            r("P3", codes::GAS_NH3, ts, 5.5),
        ]
    }

    #[test]
    fn make_qyd_id_and_decision_id_are_deterministic() {
        let id = make_qyd_id("A", "DF01", T0, 480);
        assert_eq!(id, "QYD-A-DF01-20260715-1330-001-v1");
        // 时区偏移显式传入：UTC 05:30
        assert_eq!(make_qyd_id("M", "DF01", T0, 0), "QYD-M-DF01-20260715-0530-001-v1");
        let fp = "fnv1a64:0123456789abcdef";
        assert_eq!(make_decision_id("DF01", T0, fp), format!("QYDEC-DF01-{T0}-0123456789abcdef"));
    }

    #[test]
    fn initial_state_and_doc_type_mapping() {
        assert_eq!(state::initial_state(0, false), TicketState::Draft);
        assert_eq!(state::initial_state(1, false), TicketState::Draft);
        assert_eq!(state::initial_state(2, false), TicketState::Approved);
        assert_eq!(state::initial_state(3, true), TicketState::Approved);
        assert_eq!(state::doc_type_for(0, false), "M");
        assert_eq!(state::doc_type_for(1, false), "M");
        assert_eq!(state::doc_type_for(2, false), "W");
        assert_eq!(state::doc_type_for(3, false), "A");
        assert_eq!(state::doc_type_for(3, true), "A");
    }

    #[test]
    fn grade_policy_min_takes_profile_aggregate_lowest() {
        let mut ctx = SiteContext::new("NJ01/barn_a", "air:Z1.2", &["P1"]);
        ctx.grade = Some("C".into());
        // 默认（None/"case"）：双轨回显单据自报级，历史单与 7 单回归不变
        assert_eq!(resolve_case_grade(&ctx), Some("C".into()));
        ctx.grade_policy = Some("case".into());
        assert_eq!(resolve_case_grade(&ctx), Some("C".into()));
        // min：air:Z1.2 聚合级 D（NH3 未标定 ◇D）→ 单据级 C 取低为 D（D.3.1）
        assert_eq!(contract::profile_grade("air:Z1.2"), Some("D"));
        ctx.grade_policy = Some("min".into());
        assert_eq!(resolve_case_grade(&ctx), Some("D".into()));
        // 单据级更低时保持单据级（不往上调）
        ctx.grade = Some("D".into());
        assert_eq!(resolve_case_grade(&ctx), Some("D".into()));
    }

    #[test]
    fn pipeline_reproduces_ex02_from_raw_readings() {
        let conn = store::open_in_memory().unwrap();
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let ctx = SiteContext {
            grade: Some("C".into()),
            ..SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1", "P2", "P3"])
        };
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(!out.no_data);
        assert_eq!(out.freshness, Freshness::Fresh);
        assert!(out.missing_limiting.is_empty(), "{:?}", out.missing_limiting);
        let comp = out.computed.as_ref().unwrap();
        // 12-20 本场标定（QY-PC-1.1）后：air:Z1.2 的 M_HSI τ=39.4/dc=3.0，EX-02 的 13.8℃ 室外读数
        // 派生 M-HSI≈56.3 → r≈+5.62（■3 危急）；7 单回归基准走 decide::compute(case) 的显式 tau/dc，
        // 不受档案标定影响（金标准仍 QY-PC-1.0）。此处断言的是「契约档案 + 管线」的现口径。
        assert_eq!(comp.level_group_calc(), 3);
        assert_eq!(comp.level_group_issued(), 3);
        assert!((comp.s_qy() - 1.0).abs() < 1e-9);
        let Computed::Simple(p) = comp else { panic!() };
        let p1 = &p.points[0];
        assert_eq!(p1.id, "P1");
        // M-HSI 派生值 ≈56.27 → r = (56.27−39.4)/3.0 ≈ 5.62（标定后）
        let m = p1.objects["M_HSI"].r;
        assert!((m - 5.62).abs() < 0.05, "M_HSI r got {m}");
        assert_eq!(p1.objects.len(), 6);
        // 标定溯源：单据 pc_ver 取契约版本 QY-PC-1.1
        assert!(out.decision.payload.contains(r#""config_version":"QY-PC-1.1""#), "{}", out.decision.payload);
        // 单据号：发布级 3 → 处置单 QYD-A；时间 13:30 +08:00
        assert_eq!(out.decision.qyd_id, "QYD-A-DF01-20260715-1330-001-v1");
        assert_eq!(out.decision.state, TicketState::Approved);
        assert!(out.inserted);
        // suggest：发布级 3 → 有措施、有 expected；basis 注明演示先验效应表
        let sg = out.suggest.as_ref().unwrap();
        assert!(!sg.measures.is_empty(), "{:?}", sg.measures);
        assert!(!sg.expected.is_empty());
        assert_eq!(sg.config_version, "QY-PC-1.1");
        assert_eq!(sg.data_freshness, "fresh");
        assert_eq!(sg.site_id, "DF01");
        assert_eq!(sg.qyd_id, out.decision.qyd_id);
    }

    #[test]
    fn pipeline_marks_stale_and_missing_without_normal_conclusion() {
        let conn = store::open_in_memory().unwrap();
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1", "P2", "P3"]);
        // eval_ts 超过 5 min 温度窗 → 全部超窗 → 无新鲜可评位置 → no_data
        let out = run_cycle(&conn, &ctx, T_R + derive::WINDOW_TEMP_MS + 60_000).unwrap();
        assert!(out.no_data);
        assert_eq!(out.freshness, Freshness::Stale);
        assert!(out.computed.is_none() && out.suggest.is_none());
        let v: serde_json::Value = serde_json::from_str(&out.decision.payload).unwrap();
        assert_eq!(v["status"], "data_unavailable");
        // 哨兵：s_qy = -1 表示未知（不解释为正常 0.0）
        assert_eq!(out.decision.s_qy, -1.0);

        // 完全没有读数 → Missing（不是正常）
        let conn2 = store::open_in_memory().unwrap();
        let out2 = run_cycle(&conn2, &ctx, T0).unwrap();
        assert!(out2.no_data);
        assert_eq!(out2.freshness, Freshness::Missing);
    }

    #[test]
    fn pipeline_missing_limiting_object_adds_d10_uplift() {
        let conn = store::open_in_memory().unwrap();
        // P1 给全；P2 缺 NH3（限制象）；P3 给全
        for x in ex02_readings(T_R).into_iter().filter(|x| !(x.point_id == "P2" && x.code == codes::GAS_NH3)) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1", "P2", "P3"]);
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(!out.no_data);
        assert_eq!(out.freshness, Freshness::Missing);
        assert_eq!(out.missing_limiting, vec!["P2:NH3".to_string()]);
        // 缺测限制象 → D.10 上调（12-20 标定后 M_HSI 口径下 calc 已 3 → issued 4 ★3*，规则照记）
        assert_eq!(out.decision.level_calc, 3);
        assert_eq!(out.decision.level_group_issued, 4);
        assert_eq!(out.decision.rule_id.as_deref(), Some("D.10-missing-uplift"));
        let sg = out.suggest.as_ref().unwrap();
        assert_eq!(sg.data_freshness, "missing");
        assert!(sg.issue_rules.iter().any(|r| r.rule_id == "D.10-missing-uplift"));
        // 原文 D.3.1 第二路：缺测象恰为限制象 → manual_review_required=true（与 D 级触发无关）
        assert!(sg.manual_review_required, "缺测限制象应触发人工复核闸（D.3.1）");
    }

    #[test]
    fn pipeline_trend_uplift_from_rising_mhsi_series() {
        // 12-20 标定后 M_HSI τ=39.4/dc=3.0：趋势预升要求「外推级 > 当前已发布级」。
        // 构造一个够不到 ■3 的场景：每天只升一点、且风速大（κ 风冷）把 M-HSI 压在 τ 附近。
        // 例：干球 18 → 18.5 → 19℃，RH 60、风速 3.0 → M-HSI 约 44.9 → 45.4 → 45.9（r 1.8 → 2.2）
        // 外推 1h ≈ 47.4 → r≈2.67（仍 ■3? 需确认）—— 改用「低斜率 + 起点 r 在 ▲2 内」的序列。
        // 直接用公式验算（见下断言失败信息会打印实际值）。
        let conn = store::open_in_memory().unwrap();
        // 3 个采样时刻（每 20 min 一次）：干球 3.0 → 3.3 → 3.6℃，RH 65、风速 2.2 不变（均在带内）
        // M-HSI ≈ 40.25 → 40.65 → 41.06（r 0.28 → 0.42 → 0.55，当前 ▲2）；
        // 斜率 ≈2.4/h → 外推 1h ≈ 43.47 → r≈1.36（■3）> 当前 ▲2 → 预升
        let base = T0 - 41 * 60_000;
        let samples = [(0i64, 3.0), (20 * 60_000, 3.3), (40 * 60_000, 3.6)];
        for (off, tdb) in samples {
            let ts = base + off;
            store::insert_reading(&conn, &r("P1", codes::DRY_BULB, ts, tdb)).unwrap();
            store::insert_reading(&conn, &r("P1", codes::RH, ts, 65.0)).unwrap();
            store::insert_reading(&conn, &r("P1", codes::WIND_SPEED, ts, 2.2)).unwrap();
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(!out.no_data);
        assert_eq!(out.decision.level_calc, 2, "当前应为 ▲2（M-HSI r≈0.55），issued={}", out.decision.level_group_issued);
        let tr = out.trend_rule.as_ref().expect("上升序列应触发趋势预升");
        assert_eq!(tr.rule_id, "D.4.2-trend-uplift");
        assert!(tr.evidence.contains("1h外推"));
        assert!(out.decision.level_group_issued > out.decision.level_calc);
    }

    fn hot_readings(ts: i64, with_solar: bool) -> Vec<Reading> {
        let mut v = vec![
            r("P1", codes::DRY_BULB, ts, 30.0),
            r("P1", codes::RH, ts, 80.0),
            r("P1", codes::WIND_SPEED, ts, 0.2),
            r("P1", codes::GAS_NH3, ts, 8.0),
        ];
        if with_solar {
            v.push(r("P1", codes::SOLAR_RAD, ts, 300.0));
        }
        v
    }

    #[test]
    fn limit_freq_recorded_and_switches_d10_to_empirical_after_min_days() {
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        // ① 缺 SOLAR_RAD → RL 缺测；RL 档案非限制象 → 无实测历史时不触发 D.10
        let conn = store::open_in_memory().unwrap();
        for x in hot_readings(T_R, false) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let out0 = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(out0.missing_limiting.is_empty(), "先验非限制象不应上调: {:?}", out0.missing_limiting);
        assert!(out0.stale_objects.iter().any(|s| s == "P1:RL:missing"));
        assert!(out0.decision.rule_id.is_none());
        // ② 近 7 日实测仅 2 天 → 样本不足，仍回退先验（不上调）
        store::record_limit_freq(&conn, "DF01", "RL", "2026-07-10", true).unwrap();
        store::record_limit_freq(&conn, "DF01", "RL", "2026-07-11", true).unwrap();
        let out1 = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(out1.missing_limiting.is_empty(), "样本 2/3 天不足应回退先验: {:?} rules={:?}", out1.missing_limiting, out1.suggest.as_ref().map(|s| s.issue_rules.clone()));
        // ③ 第 3 天（≥ MIN_LIMIT_DAYS）且 3/3 ≥50% → 实测切换为限制象 → D.10 上调
        store::record_limit_freq(&conn, "DF01", "RL", "2026-07-12", true).unwrap();
        let out2 = run_cycle(&conn, &ctx, T0).unwrap();
        assert_eq!(out2.missing_limiting, vec!["P1:RL".to_string()]);
        assert_eq!(out2.decision.rule_id.as_deref(), Some("D.10-missing-uplift"));
        let rule = out2.suggest.as_ref().unwrap().issue_rules.iter().find(|r| r.rule_id == "D.10-missing-uplift").unwrap();
        assert!(rule.evidence.contains("实测近7日 3/3"), "{}", rule.evidence);
        assert!(rule.evidence.contains("实测"), "{}", rule.evidence);

        // ④ 新鲜周期会累计 limit_freq（当日 2026-07-15，wind 正 r → 限制象）
        let conn2 = store::open_in_memory().unwrap();
        for x in hot_readings(T_R, true) {
            store::insert_reading(&conn2, &x).unwrap();
        }
        let _ = run_cycle(&conn2, &ctx, T0).unwrap();
        assert_eq!(store::limit_freq_stats(&conn2, "DF01", "wind", "2026-07-15", "2026-07-15").unwrap(), (1, 1));
        assert_eq!(store::limit_freq_stats(&conn2, "DF01", "M_HSI", "2026-07-15", "2026-07-15").unwrap(), (1, 1));

        // ⑤ eval_ts<=0（空库/占位）不累计 limit_freq：不得出现 1970-01-01 脏行
        let conn3 = store::open_in_memory().unwrap();
        for x in hot_readings(T_R, true) {
            store::insert_reading(&conn3, &x).unwrap();
        }
        let _ = run_cycle(&conn3, &ctx, 0).unwrap();
        let rows = store::list_limit_freq(&conn3).unwrap();
        assert!(rows.iter().all(|r| r.2 != "1970-01-01"), "eval_ts=0 不应写 1970 行: {rows:?}");
        assert!(rows.is_empty(), "eval_ts=0 不应累计任何 limit_freq: {rows:?}");
    }

    #[test]
    fn pipeline_records_shadow_commands_without_executing() {
        let conn = store::open_in_memory().unwrap();
        for x in hot_readings(T_R, true) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(out.inserted);
        let sg = out.suggest.as_ref().unwrap();
        assert!(!sg.measures.is_empty());
        assert!(!out.shadow.is_empty(), "应有影子指令");
        let expect_n = sg.measures.iter().filter(|m| m.as_str() != "HANDOVER_VET").count();
        assert_eq!(out.shadow.len(), expect_n);
        for c in &out.shadow {
            assert_eq!(c.mode, "shadow");
            assert!(!c.executed);
            assert!(c.device != "unmapped", "{} 应有执行器映射", c.qm);
        }
        let evs = store::list_device_events(&conn).unwrap();
        assert_eq!(evs.len(), out.shadow.len());
        assert!(evs.iter().all(|e| e.3 == "shadow_cmd" && e.2 == T0));
        // 同输入重跑幂等：不重复写影子指令
        let out2 = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(!out2.inserted);
        assert_eq!(store::list_device_events(&conn).unwrap().len(), evs.len());
    }

    #[test]
    fn clock_offset_over_limit_is_downgraded_and_not_used() {
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        // 全部读数带超限偏移（2000 ms > 1000 ms）→ 不进判据 → no_data
        let conn = store::open_in_memory().unwrap();
        for mut x in hot_readings(T_R, true) {
            x.clock_offset_ms = Some(2000);
            store::insert_reading(&conn, &x).unwrap();
        }
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(out.no_data, "超限读数应被降级不进判据");
        assert_eq!(out.decision.s_qy, -1.0);
        assert_eq!(out.decision.level_group_issued, 0);
        // 阈值调大（0 = 不判）→ 读数可用，出正常结论
        let mut ctx2 = ctx.clone();
        ctx2.clock_limit_ms = 0;
        let out2 = run_cycle(&conn, &ctx2, T0).unwrap();
        assert!(!out2.no_data);
        assert!(out2.decision.level_group_issued >= 1);
        // 偏移在阈值内（500 ms）→ 可用
        let conn2 = store::open_in_memory().unwrap();
        for mut x in hot_readings(T_R, true) {
            x.clock_offset_ms = Some(500);
            store::insert_reading(&conn2, &x).unwrap();
        }
        let out3 = run_cycle(&conn2, &ctx, T0).unwrap();
        assert!(!out3.no_data);
        // 落盘的偏移字段可读回（数据质量字段随读数落盘）
        let rs = store::list_readings(&conn).unwrap();
        assert!(rs.iter().all(|r| r.clock_offset_ms == Some(2000)));
    }

    #[test]
    fn device_fault_blocks_point_and_ventilation_measures() {
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        let conn = store::open_in_memory().unwrap();
        for x in hot_readings(T_R, true) {
            store::insert_reading(&conn, &x).unwrap();
        }
        // T11：设备 Fault（风机 + 点位 P1）→ 点位不进评估 → no_data；且风机故障进措施闸门
        store::insert_device_event(&conn, "fan_stage_2", T0, "fault", Some("D.7.6-device-fault"), r#"{"point_id":"P1"}"#).unwrap();
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(out.no_data, "故障点位应不进评估");
        // 另一张单：故障设备不以 point_id 形式对应点位（无 evidence）时，点位仍评，但通风类措施被过滤
        let conn2 = store::open_in_memory().unwrap();
        for x in hot_readings(T_R, true) {
            store::insert_reading(&conn2, &x).unwrap();
        }
        store::insert_device_event(&conn2, "fan_stage_2", T0, "fault", Some("D.7.6-device-fault"), "{}").unwrap();
        let out2 = run_cycle(&conn2, &ctx, T0).unwrap();
        assert!(!out2.no_data);
        let sg = out2.suggest.as_ref().unwrap();
        assert!(!sg.measures.iter().any(|m| m == "QM02" || m == "QM05"), "风机故障应排除通风类: {:?}", sg.measures);
        assert!(sg.side_check.iter().any(|s| s.contains("设备故障")), "{:?}", sg.side_check);
    }

    // ---------------------------------------------------------------- S1（项 D）节气阈值修正

    /// 2026-08-05 14:30 +08:00（大暑：热阈 −1.5 演示中值）—— E.5.2/D.18 同季时刻
    const T_DASHU: i64 = 1_785_911_400_000;

    #[test]
    fn solar_term_is_reported_every_cycle() {
        let conn = store::open_in_memory().unwrap();
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        // 2026-07-15 13:30 +08 → 小暑（时刻粒度，09:57 交节）
        assert_eq!(out.solar_term, "xiaoshu");
        // 默认 solar_apply 未开：无修正、判级与原来一致（M-HSI r 仍按 τ=72 算）
        assert!(out.solar_modifiers.is_empty());
        let Computed::Simple(p) = out.computed.as_ref().unwrap() else { panic!() };
        // 未开节气叠加：M-HSI 仍按档案现值 τ=39.4/dc=3.0 → r=(56.27−39.4)/3≈5.62（未被小暑 −1.5 影响）
        assert!((p.points[0].objects["M_HSI"].r - 5.62).abs() < 0.05, "{}", p.points[0].objects["M_HSI"].r);
        // 显式 Some(false) 与 None 字节级一致（默认关闭 == 显式关闭）
        let conn2 = store::open_in_memory().unwrap();
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn2, &x).unwrap();
        }
        let mut ctx2 = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        ctx2.solar_apply = Some(false);
        let out2 = run_cycle(&conn2, &ctx2, T0).unwrap();
        assert!(out2.solar_modifiers.is_empty());
        assert_eq!(out.decision.payload, out2.decision.payload);
        assert_eq!(out.decision.decision_id, out2.decision.decision_id);
    }

    #[test]
    fn solar_apply_shifts_thresholds_and_is_off_by_default() {
        // 大暑时刻：T_db 30 / RH 70 / wind 0.6（与 E.5.2 大暑 τ_MHSI 72→70.5 同型场景）
        let ts_reading = T_DASHU - 60_000;
        let rs = vec![
            r("P1", codes::DRY_BULB, ts_reading, 30.0),
            r("P1", codes::RH, ts_reading, 70.0),
            r("P1", codes::WIND_SPEED, ts_reading, 0.6),
            r("P1", codes::GAS_NH3, ts_reading, 16.0),
            r("P1", codes::SOLAR_RAD, ts_reading, 300.0),
        ];
        let run = |apply: Option<bool>| {
            let conn = store::open_in_memory().unwrap();
            for x in &rs {
                store::insert_reading(&conn, x).unwrap();
            }
            let mut ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
            ctx.solar_apply = apply;
            run_cycle(&conn, &ctx, T_DASHU).unwrap()
        };
        // ① 默认关：大暑节气已识别，但不叠加、不改 τ/r
        let off = run(None);
        assert_eq!(off.solar_term, "dashu");
        assert!(off.solar_modifiers.is_empty(), "{:?}", off.solar_modifiers);
        let Computed::Simple(poff) = off.computed.as_ref().unwrap() else { panic!() };
        let m_off = poff.points[0].objects["M_HSI"].r;
        let c_off = poff.points[0].objects["cold"].r;
        // ② 开：Δτ 叠加 → M_HSI τ 72→70.5；cold 无修正（大暑热侧）→ r 不变
        let on = run(Some(true));
        assert_eq!(on.solar_term, "dashu");
        // 明细：只有 mhsi_tau_offset −1.5（冷侧为 0 不写噪声）
        assert_eq!(on.solar_modifiers.len(), 1, "{:?}", on.solar_modifiers);
        assert_eq!(on.solar_modifiers[0].name, "mhsi_tau_offset");
        assert!((on.solar_modifiers[0].value + 1.5).abs() < 1e-12);
        assert_eq!(on.solar_modifiers[0].source, "E.5.2（②）");
        let Computed::Simple(pon) = on.computed.as_ref().unwrap() else { panic!() };
        let m_on = pon.points[0].objects["M_HSI"].r;
        let c_on = pon.points[0].objects["cold"].r;
        // M-HSI r = (x − τ)/dc：τ 少 1.5 → r 高 1.5/dc；标定后 dc=3.0 → +0.5，精确对应
        assert!((m_on - (m_off + 1.5 / 3.0)).abs() < 1e-9, "off={m_off} on={m_on}");
        // cold 不受热侧修正影响（大暑 cold_offset=0）
        assert!((c_on - c_off).abs() < 1e-12, "cold off={c_off} on={c_on}");
        // 决策号因指纹含上下文而异（开关不同 → 不同输入），各自幂等
        assert_ne!(off.decision.decision_id, on.decision.decision_id);
    }

    #[test]
    fn solar_apply_cold_uplift_in_winter_term() {
        // 2026-01-08 07:30 +08：小寒（冷侧 +2.5 → τ_cold 6.5→9.0）—— EX-04 同型冬季时刻
        let t_eval: i64 = 1_767_828_600_000;
        let ts_reading = t_eval - 60_000;
        let rs = vec![
            r("P1", codes::DRY_BULB, ts_reading, 10.0),
            r("P1", codes::RH, ts_reading, 60.0),
            r("P1", codes::WIND_SPEED, ts_reading, 0.5),
            r("P1", codes::GAS_NH3, ts_reading, 6.0),
            r("P1", codes::SOLAR_RAD, ts_reading, 100.0),
        ];
        let run = |apply: Option<bool>| {
            let conn = store::open_in_memory().unwrap();
            for x in &rs {
                store::insert_reading(&conn, x).unwrap();
            }
            let mut ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
            ctx.solar_apply = apply;
            run_cycle(&conn, &ctx, t_eval).unwrap()
        };
        let off = run(None);
        let on = run(Some(true));
        assert_eq!(off.solar_term, "xiaohan");
        assert_eq!(on.solar_term, "xiaohan");
        assert_eq!(on.solar_modifiers.len(), 1, "{:?}", on.solar_modifiers);
        assert_eq!(on.solar_modifiers[0].name, "cold_tau_offset");
        assert!((on.solar_modifiers[0].value - 2.5).abs() < 1e-12);
        let Computed::Simple(poff) = off.computed.as_ref().unwrap() else { panic!() };
        let Computed::Simple(pon) = on.computed.as_ref().unwrap() else { panic!() };
        let c_off = poff.points[0].objects["cold"].r;
        let c_on = pon.points[0].objects["cold"].r;
        // cold 是 down_low：r=(τ−x)/dc；标定后 dc=1.1 → τ↑2.5 → r 高 2.5/1.1 ≈ 2.2727
        assert!((c_on - (c_off + 2.5 / 1.1)).abs() < 1e-3, "off={c_off} on={c_on}");
        // M-HSI 不受冷侧修正影响（小寒 heat_offset=0）
        assert!((pon.points[0].objects["M_HSI"].r - poff.points[0].objects["M_HSI"].r).abs() < 1e-12);
    }

    // ---------------------------------------------------------------- S3（项 E）HCSI 旁路

    #[test]
    fn hcsi_bypass_is_computed_but_does_not_touch_payload() {
        // 2026-07-15 13:30（小暑）：P1 干球 13.8 → HCSI = max(0, 13.8−25) = 0（奶牛 UCT 25）
        let conn = store::open_in_memory().unwrap();
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1", "P2", "P3"]);
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        let h = out.hcsi.as_ref().expect("air:Z1.2 应计算 HCSI 旁路");
        assert!(h.no_grade);
        assert_eq!(h.points.len(), 3, "P1/P2/P3 都有 T_db 读数 → 3 点");
        for p in &h.points {
            assert_eq!(p.proxy, "T_db");
            assert_eq!(p.t_tn, 25.0);
            assert_eq!(p.w_s, 1.0);
            assert_eq!(p.hcsi, 0.0, "13.8°C 远低于 UCT 25 → 0");
            assert_eq!(p.grade, "D");
            assert_eq!(p.grade_src, "④");
        }
        // 旁路不写进 payload：payload 字节里没有 HCSI 字样；决策号不受影响（同输入两次一致已由 T5 保证）
        assert!(!out.decision.payload.contains("HCSI"));
        assert!(!out.decision.payload.contains("hcsi"));
        // 7 单回归金标准由回归测试保证；这里确认对象集合仍为 6 个（无 HCSI 判据对象）
        let Computed::Simple(p) = out.computed.as_ref().unwrap() else { panic!() };
        assert_eq!(p.points[0].objects.len(), 6);
        assert!(p.points[0].objects.get("HCSI").is_none());
    }

    #[test]
    fn hcsi_bypass_positive_when_hot_and_water_profile_has_none() {
        // 大暑时刻干球 30°C（奶牛 UCT 25 → HCSI=5.0）；water:Z6.1 无 hcsi_defaults → None
        let ts = T_DASHU - 60_000;
        let conn = store::open_in_memory().unwrap();
        for (c, v) in [
            (codes::DRY_BULB, 30.0),
            (codes::RH, 70.0),
            (codes::WIND_SPEED, 0.6),
            (codes::GAS_NH3, 16.0),
            (codes::SOLAR_RAD, 300.0),
        ] {
            store::insert_reading(&conn, &r("P1", c, ts, v)).unwrap();
        }
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        let out = run_cycle(&conn, &ctx, T_DASHU).unwrap();
        let h = out.hcsi.as_ref().unwrap();
        assert_eq!(h.points.len(), 1);
        assert!((h.points[0].hcsi - 5.0).abs() < 1e-9, "T_db=30, UCT=25 → 5.0，got {}", h.points[0].hcsi);
        // 热应激但旁路仍不判级：payload 无 HCSI、对象仍 6 个
        assert!(!out.decision.payload.contains("HCSI"));
        let Computed::Simple(p) = out.computed.as_ref().unwrap() else { panic!() };
        assert_eq!(p.points[0].objects.len(), 6);
        // 水介质档案（无 hcsi_defaults）→ hcsi None
        let conn2 = store::open_in_memory().unwrap();
        for (c, v) in [(codes::DO, 6.0), (codes::T_WATER, 28.0), (codes::PH, 8.0)] {
            store::insert_reading(&conn2, &r("P1", c, ts, v)).unwrap();
        }
        let ctxw = SiteContext::new("DF01/pond", "water:Z6.1", &["P1"]);
        let outw = run_cycle(&conn2, &ctxw, T_DASHU).unwrap();
        assert!(outw.hcsi.is_none(), "water:Z6.1 无 hcsi_defaults → 不算 HCSI");
    }

    // ---------------------------------------------------------------- S4（项 A）阳宅 ANRI 旁路

    #[test]
    fn residence_bypass_off_by_default_and_never_in_payload() {
        let conn = store::open_in_memory().unwrap();
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn, &x).unwrap();
        }
        // 默认（residence=None）→ 不算、不写 payload
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        assert!(out.residence.is_none());
        assert!(!out.decision.payload.contains("ANRI"));
        // 显式开 -> 有旁路结果，但 payload 仍无 ANRI / 决策号不变（未序列化进指纹）
        let mut ctx_on = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        ctx_on.residence = Some("Z1.2".into());
        let conn2 = store::open_in_memory().unwrap();
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn2, &x).unwrap();
        }
        let out_on = run_cycle(&conn2, &ctx_on, T0).unwrap();
        let r = out_on.residence.as_ref().expect("residence=Z1.2 应算出旁路");
        assert_eq!(r.cluster, "Z1.2");
        assert!(r.anri.is_finite() && (0.0..=100.0).contains(&r.anri));
        assert!(!out_on.decision.payload.contains("ANRI"), "旁路不得进 payload");
        // 指纹/决策号与未开时一致（residence 不进规范串）
        assert_eq!(out.decision.decision_id, out_on.decision.decision_id);
    }

    #[test]
    fn residence_bypass_uses_db_static_params_and_marks_nn_missing() {
        // 库存静态参数（部分给）+ 动态读数；◆ 缺项 → nn_missing / 封顶 / provisional
        let conn = store::open_in_memory().unwrap();
        let t_static = T0 - 86_400_000;
        for (code, v) in [("RSB.SP.01", 12.0), ("RSB.DR.01", 2.0), ("RMF.SB.01", 0.8)] {
            let r = crate::residence_io::static_reading("DF01", code, v, t_static);
            store::insert_reading(&conn, &r).unwrap();
        }
        for x in ex02_readings(T_R) {
            store::insert_reading(&conn, &x).unwrap();
        }
        let ctx = {
            let mut c = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
            c.residence = Some("Z1.1".into());
            c
        };
        let out = run_cycle(&conn, &ctx, T0).unwrap();
        let r = out.residence.as_ref().expect("Z1.1 旁路");
        assert_eq!(r.cluster, "Z1.1");
        // 静态参数进值：SP.01=12 → h=1（lo=12）
        assert!(r.dims["RSB"].sub.contains_key("SP"), "{:?}", r.dims["RSB"].sub);
        // ◆ 参数未给（SP.05 等）→ nn_missing 非空、provisional、熔断
        assert!(!r.nn_missing.is_empty(), "未给 ◆ 应记 nn_missing");
        assert!(r.provisional);
        assert!(r.anri <= 44.0 + 1e-9, "熔断封顶 44，got {}", r.anri);
    }
}
