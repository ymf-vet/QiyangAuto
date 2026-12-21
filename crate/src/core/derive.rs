//! derive 层（纯函数，§2.3 / §2.7 / §7.1）：原始量 → 派生量，判据对象组装前的一步。
//!
//! 参考实现没有这一层（案例直接给判据值 x），本模块按设计稿补：
//!   * 窗口对齐：nearest-previous，不插值；记录 `lag_ms`；超窗标降级
//!   * 派生量：露点 / ΔT_wind / M-HSI / 非离子氨 / HCSI 定义式
//!   * 节气：由读数 ts + site 时区换算（B1，不读系统时钟）
//!
//! 骨架说明：T_eq（等效温度）在 D.3.3 为雷象原语、B.2 标「计算值」，实为 derive 中间量，
//! 故 `derive_mhsi` 把它作为显式入参（不猜推导式）。HCSI 原文 4.3.2 只给定义式，
//! `Φ_T^micro` 取哪个代理量、`T_TN,s` / `w_s` 取值原文均未指定，故 `derive_hcsi` 三参数全显式。
//! T_wb 全文仅标「计算值」（QR.RA.04），无任何公式、参考实现亦无，故不实现。

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::contract::{ObjSpec, PointSpec, ProfileDef};
use crate::core::theory as T;
use crate::ingest::Reading;

/// 原始观测量代码（§2.2，附录 B.2 / D.3.3）
pub mod codes {
    /// 体周风速 m/s
    pub const WIND_SPEED: &str = "QW.WC.01";
    /// 干球温度 °C
    pub const DRY_BULB: &str = "QR.RA.01";
    /// 相对湿度 %
    pub const RH: &str = "QR.RA.02";
    /// 气体（NH₃）ppm
    pub const GAS_NH3: &str = "QR.RD.01";
    /// 可吸入粉尘 mg/m³（原文附录 B：QR.RD.04）
    pub const GAS_DUST: &str = "QR.RD.04";
    /// 等效温度 °C（计算值）
    pub const T_EQ: &str = "QT.TA.01";
    /// 垂直温度梯度 °C/m
    pub const T_GRAD: &str = "QT.TB.01";
    /// 太阳辐射 W/m²
    pub const SOLAR_RAD: &str = "QE.EC.01";
    /// 黑球温度 °C
    pub const BLACK_GLOBE: &str = "QE.EC.02";
    /// 溶解氧 mg/L
    pub const DO: &str = "QR.RE.01";
    /// pH
    pub const PH: &str = "QR.RE.02";
    /// 氨氮（TAN）mg/L
    pub const TAN: &str = "QR.RE.03";
    /// 水温 °C
    pub const T_WATER: &str = "QR.RE.04";
    /// 水流速
    pub const FLOW: &str = "QR.RE.05";
}

/// 默认窗口（§2.7）：温度类 5 min、风类 1 min、趋势类 60 min
pub const WINDOW_TEMP_MS: i64 = 5 * 60 * 1000;
pub const WINDOW_WIND_MS: i64 = 60 * 1000;
pub const WINDOW_TREND_MS: i64 = 60 * 60 * 1000;

/// 对齐后的读数（nearest-previous）
#[derive(Debug, Clone, PartialEq)]
pub struct Aligned {
    pub value: f64,
    pub ts: i64,
    /// 判级时刻与锚点读数的时间差（ms）
    pub lag_ms: i64,
    /// 超过窗口 → 降级（不得用陈旧值凑数，B3）
    pub degraded: bool,
}

/// 窗口对齐：取 `eval_ts` 之前最近一条同点同码读数，不插值；超窗标 `degraded`。
/// 多个来源同码时按 ts 取最大；ts 相同取列表中靠后的（后到覆盖）。
pub fn align_nearest_previous(
    readings: &[Reading],
    point_id: &str,
    code: &str,
    eval_ts: i64,
    window_ms: i64,
) -> Option<Aligned> {
    let mut best: Option<&Reading> = None;
    for r in readings {
        if r.point_id != point_id || r.code != code || r.ts > eval_ts {
            continue;
        }
        match best {
            None => best = Some(r),
            Some(b) if r.ts >= b.ts => best = Some(r),
            _ => {}
        }
    }
    best.map(|b| Aligned {
        value: b.value,
        ts: b.ts,
        lag_ms: eval_ts - b.ts,
        degraded: eval_ts - b.ts > window_ms,
    })
}

/// M-HSI 派生：由干球温度、RH、风速、物种 κ_s 算露点 / 风冷 / 合成（§2.3）
pub fn derive_mhsi(t_eq: f64, t_db: f64, rh: f64, v: f64, kappa_s: f64, d_t_shade: f64) -> f64 {
    let t_dp = T::dew_point(t_db, rh);
    let d_t_wind = T::delta_t_wind(kappa_s, v);
    T::m_hsi(t_eq, t_dp, d_t_wind, d_t_shade)
}

/// 非离子氨（NH₃-N）派生：TAN × f_NH3(Tw, pH)（E.7.2 / J.6.3）
pub fn derive_nh3n(tan: f64, t_w: f64, ph: f64) -> f64 {
    tan * T::nh3_fraction(t_w, ph)
}

/// HCSI 热对流应激指数（正文 4.3.2）：max(0, Φ_T^micro − T_TN,s) × w_s^雷象。
///
/// 只实现原文给出的定义式，三个量全部由调用方传入，**不猜值**：
/// * `phi_t`：雷象场量 Φ_T^micro。原文 4.3.1 为定性比例式，附录可观测代理有
///   `T_eq` / `∇T` / `ΔHCI`，但未指定 HCSI 用哪个，故不内置映射。
/// * `t_tn`：物种热中性温度 T_TN,s，原文未给取值表。
/// * `w_s`：物种热应激敏感性系数 w_s^雷象，原文未给取值表。
/// 本函数不进判据链（契约无 HCSI 对象），仅供后续本场标定时显式接线。
pub fn derive_hcsi(phi_t: f64, t_tn: f64, w_s: f64) -> f64 {
    (phi_t - t_tn).max(0.0) * w_s
}

/// 由物种名取 κ_s（契约 KAPPA_S）
pub fn kappa_of(species: &str) -> Option<f64> {
    crate::contract::config().kappa_s.get(species).copied()
}

// ------------------------------------------------------------------ 按档案从读数派生判据对象（§7.1）

/// 新鲜度（B3）：Fresh < Stale < Missing，合并取最差
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    Fresh,
    /// 锚点存在但超窗（降级，不得用于判级）
    Stale,
    /// 无锚点（缺测）
    Missing,
}

impl Freshness {
    pub fn as_str(&self) -> &'static str {
        match self {
            Freshness::Fresh => "fresh",
            Freshness::Stale => "stale",
            Freshness::Missing => "missing",
        }
    }
}

/// derive 选项（全部显式传入，不读时钟/全局状态，B1）
#[derive(Debug, Clone)]
pub struct DeriveOptions {
    /// 节气本地时区偏移（分钟，默认 +480 = Asia/Shanghai）
    pub tz_offset_min: i32,
    /// 物种 κ_s（风冷系数）；缺省取档案 species → KAPPA_S
    pub kappa_s: f64,
    /// 遮阴/辐射修正 ΔT_shade（℃）；缺省 0（无遮阴修正数据时不编造）
    pub d_t_shade: f64,
    pub temp_window_ms: i64,
    pub wind_window_ms: i64,
}

impl Default for DeriveOptions {
    fn default() -> Self {
        DeriveOptions {
            tz_offset_min: 480,
            kappa_s: 1.8,
            d_t_shade: 0.0,
            temp_window_ms: WINDOW_TEMP_MS,
            wind_window_ms: WINDOW_WIND_MS,
        }
    }
}

/// 单对象派生结果（含超窗/缺测诊断）
#[derive(Debug, Clone, PartialEq)]
pub struct DerivedObject {
    pub code: String,
    /// 派生/对齐后的判据 x；缺测时为 None（超窗时仍算出值供诊断，但不得用于判级）
    pub x: Option<f64>,
    pub lag_ms: i64,
    pub freshness: Freshness,
    pub limiting: bool,
}

/// 单点派生结果
#[derive(Debug, Clone)]
pub struct DerivedPoint {
    pub id: String,
    /// 新鲜对象（按档案顺序；顺序即主判据优先序）
    pub objects: IndexMap<String, ObjSpec>,
    /// 全部对象派生结果（含超窗/缺测）
    pub derived: Vec<DerivedObject>,
    /// 锚点原始量（T_db / RH / wind，供措施上下文）
    pub raw: IndexMap<String, f64>,
    pub lag_ms: i64,
    pub freshness: Freshness,
}

impl DerivedPoint {
    /// 主判据（档案首个对象）是否新鲜可评
    pub fn primary_ok(&self) -> bool {
        self.derived.first().map(|o| o.freshness == Freshness::Fresh).unwrap_or(false)
    }

    /// 缺测/超窗且为限制象的对象 code（D.10 上调依据）
    pub fn missing_limiting(&self) -> Vec<String> {
        self.derived
            .iter()
            .filter(|o| o.limiting && o.freshness != Freshness::Fresh)
            .map(|o| o.code.clone())
            .collect()
    }

    pub fn to_point_spec(&self) -> PointSpec {
        // 运行时 derive 的点由档案对象顺序构造，primary 取首对象；契约案例里的
        // 显式 primary 才是权威口径（差异清单 P1）。此处留 None 走兼容回退。
        PointSpec { id: self.id.clone(), primary: None, objects: self.objects.clone() }
    }
}

fn align_with(
    readings: &[Reading],
    point_id: &str,
    code: &str,
    eval_ts: i64,
    window_ms: i64,
) -> (Option<Aligned>, Freshness) {
    match align_nearest_previous(readings, point_id, code, eval_ts, window_ms) {
        None => (None, Freshness::Missing),
        Some(a) => {
            let f = if a.degraded { Freshness::Stale } else { Freshness::Fresh };
            (Some(a), f)
        }
    }
}

struct ObjAcc {
    x: Option<f64>,
    lag_ms: i64,
    freshness: Freshness,
}

fn missing_obj() -> ObjAcc {
    ObjAcc { x: None, lag_ms: 0, freshness: Freshness::Missing }
}

/// 单对象派生：按对象 code 决定输入量与公式（§2.3 / §7.1）
/// 同 `derive_object`，但允许对缺测对象用 `fallback` 表给缺省值（数据源降级派生：
/// 气象 API 只有 T_db/RH/wind/辐射时，NH3→0、grad→0 作非限制象跳过；None = 严格）。
fn derive_object_fb(
    code: &str,
    readings: &[Reading],
    point_id: &str,
    eval_ts: i64,
    opt: &DeriveOptions,
    _fallback: Option<&IndexMap<String, f64>>,
) -> (ObjAcc, IndexMap<String, f64>) {
    let mut raw = IndexMap::new();
    let mut worst = Freshness::Fresh;
    let mut worst_lag = 0i64;

    // 取单个必需输入；任一必需输入非 Fresh → 对象非 Fresh
    let mut need = |rc: &str, window: i64| -> Option<f64> {
        let (a, f) = align_with(readings, point_id, rc, eval_ts, window);
        worst = worst.max(f);
        if let Some(al) = &a {
            worst_lag = worst_lag.max(al.lag_ms);
        }
        a.map(|al| al.value)
    };

    let acc = match code {
        "M_HSI" => {
            let t_db = need(codes::DRY_BULB, opt.temp_window_ms);
            let rh = need(codes::RH, opt.temp_window_ms);
            let v = need(codes::WIND_SPEED, opt.wind_window_ms);
            // t_eq 可选：新鲜时用，否则退回干球温度（不静默用陈旧 T_eq）
            let (teq_a, teq_f) = align_with(readings, point_id, codes::T_EQ, eval_ts, opt.temp_window_ms);
            let t_eq = match teq_a {
                Some(a) if teq_f == Freshness::Fresh => Some(a.value),
                _ => t_db,
            };
            if let (Some(t), Some(r), Some(w), Some(te)) = (t_db, rh, v, t_eq) {
                raw.insert("T_db".to_string(), t);
                raw.insert("RH".to_string(), r);
                raw.insert("wind".to_string(), w);
                ObjAcc {
                    x: Some(derive_mhsi(te, t, r, w, opt.kappa_s, opt.d_t_shade)),
                    lag_ms: worst_lag,
                    freshness: worst,
                }
            } else {
                // 缺输入：若已有部分原始量仍记录供上下文
                if let Some(t) = t_db { raw.insert("T_db".to_string(), t); }
                if let Some(r) = rh { raw.insert("RH".to_string(), r); }
                if let Some(w) = v { raw.insert("wind".to_string(), w); }
                ObjAcc { x: None, lag_ms: worst_lag, freshness: worst }
            }
        }
        "cold" => match need(codes::DRY_BULB, opt.temp_window_ms) {
            Some(t) => {
                raw.insert("T_db".to_string(), t);
                ObjAcc { x: Some(t), lag_ms: worst_lag, freshness: worst }
            }
            None => missing_obj(),
        },
        "RH" => match need(codes::RH, opt.temp_window_ms) {
            Some(r) => {
                raw.insert("RH".to_string(), r);
                ObjAcc { x: Some(r), lag_ms: worst_lag, freshness: worst }
            }
            None => missing_obj(),
        },
        "wind" => match need(codes::WIND_SPEED, opt.wind_window_ms) {
            Some(w) => {
                raw.insert("wind".to_string(), w);
                ObjAcc { x: Some(w), lag_ms: worst_lag, freshness: worst }
            }
            None => missing_obj(),
        },
        "RL" => match need(codes::SOLAR_RAD, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "NH3" => match need(codes::GAS_NH3, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "grad" => match need(codes::T_GRAD, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "dust" => match need(codes::GAS_DUST, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "DO" => match need(codes::DO, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "pH" => match need(codes::PH, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "Tw" => match need(codes::T_WATER, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "flow" => match need(codes::FLOW, opt.temp_window_ms) {
            Some(v) => ObjAcc { x: Some(v), lag_ms: worst_lag, freshness: worst },
            None => missing_obj(),
        },
        "NH3N" => {
            let tan = need(codes::TAN, opt.temp_window_ms);
            let tw = need(codes::T_WATER, opt.temp_window_ms);
            let ph = need(codes::PH, opt.temp_window_ms);
            match (tan, tw, ph) {
                (Some(a), Some(w), Some(p)) => ObjAcc { x: Some(derive_nh3n(a, w, p)), lag_ms: worst_lag, freshness: worst },
                _ => ObjAcc { x: None, lag_ms: worst_lag, freshness: worst },
            }
        }
        // 未知对象 code：不猜、不编造
        _ => missing_obj(),
    };
    (acc, raw)
}

/// 按档案从读数派生单点判据对象（§7.1）。纯函数，`eval_ts` 显式传入。
pub fn derive_point(
    readings: &[Reading],
    point_id: &str,
    profile: &ProfileDef,
    eval_ts: i64,
    opt: &DeriveOptions,
) -> DerivedPoint {
    derive_point_fb(readings, point_id, profile, eval_ts, opt, None)
}

/// 同 `derive_point`，带数据源降级缺省表（见 `derive_object_fb`）
pub fn derive_point_fb(
    readings: &[Reading],
    point_id: &str,
    profile: &ProfileDef,
    eval_ts: i64,
    opt: &DeriveOptions,
    fallback: Option<&IndexMap<String, f64>>,
) -> DerivedPoint {
    let mut objects: IndexMap<String, ObjSpec> = IndexMap::new();
    let mut derived: Vec<DerivedObject> = Vec::new();
    let mut raw: IndexMap<String, f64> = IndexMap::new();
    let mut worst_fresh = Freshness::Fresh;
    let mut worst_lag = 0i64;
    for po in &profile.objects {
        let (acc, obj_raw) = derive_object_fb(&po.code, readings, point_id, eval_ts, opt, fallback);
        for (k, v) in obj_raw {
            raw.entry(k).or_insert(v);
        }
        worst_fresh = worst_fresh.max(acc.freshness);
        worst_lag = worst_lag.max(acc.lag_ms);
        if acc.freshness == Freshness::Fresh {
            if let Some(x) = acc.x {
                objects.insert(po.code.clone(), po.to_spec(x));
            }
        }
        if acc.freshness != Freshness::Fresh {
            // 数据源降级派生（fallback 表）：缺测对象给缺省值并标 Fresh（非限制象跳过用）
            if let Some(fb) = fallback {
                if let Some(&v) = fb.get(&po.code) {
                    let spec = po.to_spec(v);
                    objects.insert(po.code.clone(), spec);
                    derived.push(DerivedObject {
                        code: po.code.clone(),
                        x: Some(v),
                        lag_ms: acc.lag_ms,
                        freshness: Freshness::Fresh,
                        limiting: false,
                    });
                    continue;
                }
            }
        }
        derived.push(DerivedObject {
            code: po.code.clone(),
            x: acc.x,
            lag_ms: acc.lag_ms,
            freshness: acc.freshness,
            limiting: po.limiting,
        });
    }
    DerivedPoint {
        id: point_id.to_string(),
        objects,
        derived,
        raw,
        lag_ms: worst_lag,
        freshness: worst_fresh,
    }
}

/// 趋势外推用的 M-HSI 历史序列：窗口内每个干球温度采样时刻各算一个 M-HSI（nearest-previous 对齐）
/// 返回按 ts 升序的 `(ts_ms, M_HSI)`；输入缺失的采样时刻跳过（不插值、不伪造）。
pub fn mhsi_series(
    readings: &[Reading],
    point_id: &str,
    eval_ts: i64,
    window_ms: i64,
    kappa_s: f64,
    d_t_shade: f64,
) -> Vec<(i64, f64)> {
    let from = eval_ts - window_ms;
    let mut ts_list: Vec<i64> = readings
        .iter()
        .filter(|r| r.point_id == point_id && r.code == codes::DRY_BULB && r.ts >= from && r.ts <= eval_ts)
        .map(|r| r.ts)
        .collect();
    ts_list.sort_unstable();
    ts_list.dedup();
    let mut out = Vec::new();
    for t in ts_list {
        let db = align_nearest_previous(readings, point_id, codes::DRY_BULB, t, WINDOW_TEMP_MS);
        let rh = align_nearest_previous(readings, point_id, codes::RH, t, WINDOW_TEMP_MS);
        let w = align_nearest_previous(readings, point_id, codes::WIND_SPEED, t, WINDOW_WIND_MS);
        let (Some(db), Some(rh), Some(w)) = (db, rh, w) else { continue };
        // 锚点必须是当前采样时刻的干球温度（避免重复取同一锚点）
        if db.ts != t {
            continue;
        }
        let t_eq = match align_nearest_previous(readings, point_id, codes::T_EQ, t, WINDOW_TEMP_MS) {
            Some(a) if !a.degraded => a.value,
            _ => db.value,
        };
        let m = derive_mhsi(t_eq, db.value, rh.value, w.value, kappa_s, d_t_shade);
        out.push((t, m));
    }
    out
}

// ------------------------------------------------------------------ 节气（演示表 ◇）

/// 24 节气（2026 演示值 ◇，按本地日期近似；正式版改为天文算法并进契约）
/// 返回 (月, 日, 节气码)
const SOLAR_TERMS_2026: [(u32, u32, &str); 24] = [
    (1, 5, "xiaohan"),
    (1, 20, "dahan"),
    (2, 4, "lichun"),
    (2, 18, "yushui"),
    (3, 5, "jingzhe"),
    (3, 20, "chunfen"),
    (4, 5, "qingming"),
    (4, 20, "guyu"),
    (5, 5, "lixia"),
    (5, 21, "xiaoman"),
    (6, 5, "mangzhong"),
    (6, 21, "xiazhi"),
    (7, 7, "xiaoshu"),
    (7, 23, "dashu"),
    (8, 7, "liqiu"),
    (8, 23, "chushu"),
    (9, 7, "bailu"),
    (9, 23, "qiufen"),
    (10, 8, "hanlu"),
    (10, 23, "shuangjiang"),
    (11, 7, "lidong"),
    (11, 22, "xiaoxue"),
    (12, 7, "daxue"),
    (12, 21, "dongzhi"),
];

/// 公历日期（Howard Hinnant 算法），days 为 1970-01-01 起的天数
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m as u32, d as u32)
}

/// 本地日期串 `YYYY-MM-DD`（ts 为 UTC epoch ms，时区偏移显式给出；不读系统时钟）
pub fn local_day(ts_ms: i64, tz_offset_min: i32) -> String {
    let local_ms = ts_ms + (tz_offset_min as i64) * 60_000;
    let (y, m, d) = civil_from_days(local_ms.div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

/// 由 UTC epoch ms + site 时区偏移（分钟，默认 +480 = Asia/Shanghai）判节气。
/// 骨架：仅内置 2026 演示表；其它年份返回 `None`（不猜）。
pub fn solar_term(ts_ms: i64, tz_offset_min: i32) -> Option<&'static str> {
    let local_ms = ts_ms + (tz_offset_min as i64) * 60_000;
    let days = local_ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    if y != 2026 {
        return None;
    }
    let mut cur = "dongzhi"; // 1/1 属于上年冬至之后、小寒之前
    for &(tm, td, name) in SOLAR_TERMS_2026.iter() {
        if (tm, td) <= (m, d) {
            cur = name;
        }
    }
    Some(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rd(point: &str, code: &str, ts: i64, value: f64) -> Reading {
        Reading::sample("DF01", point, code, ts, value, 0)
    }

    #[test]
    fn derive_mhsi_matches_d9_example() {
        // 验证套件：t_db=13.8, RH=66, v=0.7, κ=1.8, t_eq=13.8 → M-HSI ≈ 56.3
        let v = derive_mhsi(13.8, 13.8, 66.0, 0.7, 1.8, 0.0);
        assert!((v - 56.3).abs() < 0.1, "got {v}");
        assert_eq!(kappa_of("奶牛"), Some(1.8));
    }

    #[test]
    fn derive_nh3n_matches_ex05() {
        // EX-05 nh3_check: TAN 0.60, Tw 30.8, pH 8.6 → f=0.2524, NH3N ≈ 0.15
        let f = T::nh3_fraction(30.8, 8.6);
        assert!((f - 0.2524).abs() < 0.0005);
        let nh3n = derive_nh3n(0.60, 30.8, 8.6);
        assert!((nh3n - 0.1514).abs() < 0.002);
    }

    #[test]
    fn nearest_previous_alignment() {
        let rs = vec![
            rd("P1", codes::DRY_BULB, 1_000, 20.0),
            rd("P1", codes::DRY_BULB, 3_000, 21.0),
            rd("P1", codes::DRY_BULB, 9_000, 25.0), // 在 eval_ts 之后，不取
            rd("P2", codes::DRY_BULB, 3_500, 30.0), // 别的点
        ];
        let a = align_nearest_previous(&rs, "P1", codes::DRY_BULB, 5_000, WINDOW_TEMP_MS).unwrap();
        assert_eq!(a.value, 21.0);
        assert_eq!(a.ts, 3_000);
        assert_eq!(a.lag_ms, 2_000);
        assert!(!a.degraded);
        // 超窗 → 降级（仍返回锚点供诊断，但调用方不得用它凑数）
        let b = align_nearest_previous(&rs, "P1", codes::DRY_BULB, 5_000, 1_000).unwrap();
        assert_eq!(b.ts, 3_000);
        assert_eq!(b.lag_ms, 2_000);
        assert!(b.degraded);
        // 没有锚点
        assert!(align_nearest_previous(&rs, "P9", codes::DRY_BULB, 5_000, WINDOW_TEMP_MS).is_none());
    }

    #[test]
    fn solar_term_by_local_date() {
        // 2026-11-13 09:00 +08:00 → 立冬之后、小雪之前
        let ts = 1_794_531_600_000i64; // 2026-11-13T01:00:00Z = 09:00 +08:00
        let (y, m, d) = civil_from_days((ts + 480 * 60_000).div_euclid(86_400_000));
        assert_eq!((y, m, d), (2026, 11, 13));
        assert_eq!(solar_term(ts, 480), Some("lidong"));
        // 2026-07-15 → 小暑
        let ts2 = 1_784_083_200_000i64; // 2026-07-15T00:00:00Z = 08:00 +08:00
        assert_eq!(solar_term(ts2, 480), Some("xiaoshu"));
        // 其它年份不猜
        assert_eq!(solar_term(ts + 365 * 86_400_000, 480), None);
    }

    // ---------------------------------------------------------------- 按档案派生

    fn ex02_p1_readings(ts: i64) -> Vec<Reading> {
        vec![
            rd("P1", codes::DRY_BULB, ts, 13.8),
            rd("P1", codes::RH, ts, 66.0),
            rd("P1", codes::WIND_SPEED, ts, 0.7),
            rd("P1", codes::SOLAR_RAD, ts, 210.0),
            rd("P1", codes::GAS_NH3, ts, 6.0),
        ]
    }

    #[test]
    fn derive_point_matches_ex02_p1() {
        let profile = crate::contract::profile("air:Z1.2").unwrap();
        let rs = ex02_p1_readings(1_000_000);
        let dp = derive_point(&rs, "P1", profile, 1_060_000, &DeriveOptions::default());
        assert_eq!(dp.freshness, Freshness::Fresh);
        assert!(dp.primary_ok());
        assert_eq!(dp.objects.len(), 6);
        // M-HSI 由 T_db/RH/wind 派生：13.8/66/0.7/κ1.8 → ≈56.3（与 EX-02 契约一致）
        let m = dp.objects["M_HSI"].x;
        assert!((m - 56.3).abs() < 0.1, "M-HSI got {m}");
        assert_eq!(dp.objects["cold"].x, 13.8);
        assert_eq!(dp.objects["RH"].x, 66.0);
        assert_eq!(dp.objects["wind"].x, 0.7);
        assert_eq!(dp.objects["RL"].x, 210.0);
        assert_eq!(dp.objects["NH3"].x, 6.0);
        assert_eq!(dp.raw["T_db"], 13.8);
        assert_eq!(dp.raw["RH"], 66.0);
        // 对象顺序 = 档案顺序（主判据优先）
        assert_eq!(dp.objects.keys().next().unwrap(), "M_HSI");
        assert!(dp.missing_limiting().is_empty());
    }

    #[test]
    fn missing_and_stale_are_not_fresh() {
        let profile = crate::contract::profile("air:Z1.2").unwrap();
        // 只给 T_db/RH/wind，缺 RL 与 NH3（NH3 是限制象）
        let rs: Vec<Reading> = ex02_p1_readings(1_000_000).into_iter().filter(|r| r.code != codes::GAS_NH3 && r.code != codes::SOLAR_RAD).collect();
        let dp = derive_point(&rs, "P1", profile, 1_060_000, &DeriveOptions::default());
        assert_eq!(dp.freshness, Freshness::Missing);
        assert!(dp.primary_ok()); // 主判据 M_HSI 新鲜
        assert!(!dp.objects.contains_key("NH3"));
        assert_eq!(dp.missing_limiting(), vec!["NH3".to_string()]);
        let nh3 = dp.derived.iter().find(|o| o.code == "NH3").unwrap();
        assert_eq!(nh3.freshness, Freshness::Missing);
        assert!(nh3.x.is_none());

        // 超窗（eval_ts 超过 5min 窗口）→ Stale，不得用于判级
        let rs = ex02_p1_readings(1_000_000);
        let dp2 = derive_point(&rs, "P1", profile, 1_000_000 + WINDOW_TEMP_MS + 1, &DeriveOptions::default());
        assert_eq!(dp2.freshness, Freshness::Stale);
        assert!(!dp2.primary_ok());
        assert!(dp2.objects.is_empty());
        // 超窗对象仍算出诊断值但不进 objects
        let m = dp2.derived.iter().find(|o| o.code == "M_HSI").unwrap();
        assert_eq!(m.freshness, Freshness::Stale);
        assert!(m.x.is_some());
        assert!(dp2.missing_limiting().contains(&"M_HSI".to_string()));
    }

    #[test]
    fn hcsi_definition_formula() {
        // 原文 4.3.2 定义式：max(0, Φ_T − T_TN,s) × w_s。三参数全显式，不猜物种值。
        assert_eq!(derive_hcsi(28.0, 22.0, 1.5), 9.0);   // 超热中性 6℃ × 系数 1.5
        assert_eq!(derive_hcsi(22.0, 22.0, 1.5), 0.0);   // 恰在边界 → 0
        assert_eq!(derive_hcsi(19.0, 22.0, 1.5), 0.0);   // 低于热中性 → 截断为 0，不出负值
        assert_eq!(derive_hcsi(30.0, 22.0, 0.0), 0.0);   // 系数 0 → 无应激贡献
        // 不内置任何代理量映射 / 物种取值：同样的 phi_t 换 t_tn 结果随之变
        assert_eq!(derive_hcsi(28.0, 26.0, 1.5), 3.0);
    }

    #[test]
    fn mhsi_series_from_readings() {
        let base = 1_000_000i64;
        let mut rs = Vec::new();
        // 3 个采样时刻，每 20 min 一次，干球升温 2.5℃（RH/wind 不变）
        for (offset, val) in [(0i64, 13.8), (20 * 60_000, 16.3), (40 * 60_000, 18.8)] {
            let ts = base + offset;
            rs.push(rd("P1", codes::DRY_BULB, ts, val));
            rs.push(rd("P1", codes::RH, ts, 66.0));
            rs.push(rd("P1", codes::WIND_SPEED, ts, 0.7));
        }
        let series = mhsi_series(&rs, "P1", base + 40 * 60_000, WINDOW_TREND_MS, 1.8, 0.0);
        assert_eq!(series.len(), 3);
        // 温度升 → M-HSI 升（斜率 > 0）
        assert!(series[2].1 > series[0].1);
        // 窗口内无干球读数 → 空序列（不伪造）
        assert!(mhsi_series(&rs, "P1", base + 10 * 3_600_000, WINDOW_TREND_MS, 1.8, 0.0).is_empty());
    }
}
