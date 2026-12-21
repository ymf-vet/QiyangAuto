//! residence：阳宅 ERI / ANRI 旁路计算（S4 / 接入设计稿 项 A / 10-阳宅 F.8 + F.1.3–F.1.7 + F.5）
//!
//! **先旁路（12-20 拍板）**：结果不进 QYD payload、不改 7 单回归、不进判级链；
//! 只在 `pipeline` 开关（`SiteContext.residence`）打开时算进 `CycleOutcome.residence`，
//! 或由 `auto_env residence` CLI 独立输出。
//!
//! 口径（逐条按原文 F.8）：
//!   * 参数健康度 `h = 10^{−(d/d_c)²}`，`d = max(lo−s, s−hi, 0)`；区间内 1；达临界 0.1；值域 (0,1]
//!     （**不得为 0**，下界钳到 `NN_H=0.1`）；C 型直接给 h ∈ {1,0.7,0.4,0.1}；
//!   * 子簇分 `S_j = Σ w_i h_i / Σ w_i`（◆/◆ᶻ 权 ×2）；观测率 <50% 的子簇剔除并重归一；
//!     ◆/◆ᶻ 未观测不得跳过 → 按 h=0.1 计入并记 `nn_missing`（→ 封顶 59 + 熔断 44，禁出达标结论）；
//!   * 维度分 `R_i = Σ_j W_ij S_j`（活跃子簇重归一）；RAF 乘性版：`R_RAF = (Σ FL/LT 加权) × S_CR^κ`；
//!   * `R̃_i = R_i^{K_species}`；四象峰 `p_i = 1 if R̃≥μ else exp(−(μ−R̃)²/(2σ²))`；
//!   * `Ψ = 100 Σ w_i p_i`（w 可叠加 F.5.4 季节零和修正后归一）；
//!   * `K_bal = exp(−½ Σ_{i<j} w̄ (R_i−R_j)²) · min_i(R_i)^ε`（w̄=0.2, ε=0.3；用原始 R）；
//!   * `ANRI = K_bal · Ψ`；硬规则：任一 h ≤0.1 → ≤44（熔断/红色单项预警）；任一 ◆ h <0.5 → ≤59；
//!     `nn_missing ≠ ∅` → 同时触发上二者 + “◆未验证，仅供初筛”；`veto` → 不合规 + 熔断；
//!   * 等级：≥88 卓越（境）/ 75–87 良好 / 60–74 合格 / 45–59 待改善 / <45 告急；
//!     Alert：ANRI/100 ≥0.8→0；0.6–0.8→1；0.4–0.6→2；<0.4→3。
//!
//! 纯函数：不读时钟、无 I/O（B1）。

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::core::num::r4;

/// ◆/◆ᶻ 未观测或达临界时的健康度下限（F.1.3：值域 (0,1]，不得为 0）
pub const NN_H: f64 = 0.1;

// ------------------------------------------------------------------ 契约结构

/// 阳宅契约（`qy_residence.json` 的解析结果，S4 只用其中子集）
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub struct ResidenceContract {
    #[serde(default)]
    pub urds_version: String,
    pub peaks: IndexMap<String, PeakDef>,
    pub w_sub: WSub,
    #[serde(default)]
    pub season_delta: IndexMap<String, IndexMap<String, f64>>,
    pub k_bal: KBalCfg,
    pub caps: CapsCfg,
    #[serde(default)]
    pub clusters: IndexMap<String, ClusterKit>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PeakDef {
    pub mu: f64,
    pub sigma: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WSub {
    #[serde(rename = "RSB")]
    pub rsb: IndexMap<String, f64>,
    #[serde(rename = "RED")]
    pub red: IndexMap<String, f64>,
    #[serde(rename = "RAF_MUL")]
    pub raf_mul: IndexMap<String, f64>,
    #[serde(rename = "RMF")]
    pub rmf: IndexMap<String, f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KBalCfg {
    pub w_bar: f64,
    pub epsilon: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CapsCfg {
    pub nn_fail_cap: f64,
    pub fuse_cap: f64,
    pub nn_h: f64,
    pub h_floor: f64,
}

/// 叶簇套件（Z1.1 马 / Z1.2 牛）
#[derive(Debug, Clone, Deserialize)]
pub struct ClusterKit {
    pub species: String,
    pub k_species: f64,
    pub w_dim: IndexMap<String, f64>,
    pub params: IndexMap<String, ParamDef>,
}

/// 单个阳宅参数定义（温度范围 / 临界 / 权重 / ◆ 标记）
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ParamDef {
    /// `up` | `down` | `band` | `c`
    pub k: String,
    #[serde(default)]
    pub lo: Option<f64>,
    #[serde(default)]
    pub hi: Option<f64>,
    #[serde(default)]
    pub crit: Option<f64>,
    #[serde(default)]
    pub crit_lo: Option<f64>,
    #[serde(default)]
    pub crit_hi: Option<f64>,
    #[serde(default = "one")]
    pub w: f64,
    /// "◆" | "◆ᶻ" | None
    #[serde(default)]
    pub nn: Option<String>,
    #[serde(default)]
    pub g: Option<String>,
    #[serde(default)]
    pub src: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

fn one() -> f64 {
    1.0
}

impl ParamDef {
    pub fn is_nn(&self) -> bool {
        matches!(self.nn.as_deref(), Some("◆") | Some("◆ᶻ"))
    }
}

// ------------------------------------------------------------------ 输入 / 输出

/// 阳宅输入：参数健康度底层的原始值（缺 → None）
#[derive(Debug, Clone, Default)]
pub struct ResidenceInput {
    /// 参数码 → 观测值（None / 不存在 = 未观测）
    pub values: IndexMap<String, Option<f64>>,
    /// veto（法规不合规 / 绝对禁止项）
    pub veto: bool,
    /// 季节（"spring"/"summer"/"autumn"/"winter"；None = 不加季节修正）
    pub season: Option<String>,
}

/// 单维结果
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DimOut {
    /// 原始维度分 R（0–1）
    pub r: f64,
    /// 物种敏感度 R̃ = R^K
    pub r_tilde: f64,
    /// 四象峰 p
    pub p: f64,
    /// 维度权重（季节修正后归一的实际用值）
    pub w: f64,
    /// 活跃子簇分
    #[serde(default)]
    pub sub: IndexMap<String, f64>,
}

/// 阳宅输出（旁路；不进 QYD payload）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResidenceOut {
    pub cluster: String,
    pub species: String,
    pub k_species: f64,
    /// 四维：RSB/RED/RAF/RMF
    pub dims: IndexMap<String, DimOut>,
    /// Ψ = 100 Σ w_i p_i
    pub psi: f64,
    /// 协调系数 K_bal
    pub k_bal: f64,
    /// ANRI（已应用封顶/熔断）
    pub anri: f64,
    /// 原始 ANRI（未封顶）
    pub anri_raw: f64,
    /// 等级（卓越（境）/良好/合格/待改善/告急/不合规）
    pub grade: String,
    /// 预警级 0–3
    pub alert: u8,
    /// 预警文案（红色单项 / ◆未验证 等）
    #[serde(default)]
    pub warnings: Vec<String>,
    /// 生效的封顶/熔断：如 "◆封顶59" "熔断44" "veto"
    pub caps: Vec<String>,
    /// ◆/◆ᶻ 未观测项（→ 封顶 + 熔断 + 禁出达标结论）
    pub nn_missing: Vec<String>,
    /// 其它未观测参数（非 ◆）
    pub missing: Vec<String>,
    /// 报告须标「◆未验证，仅供初筛」时为 true
    pub provisional: bool,
    /// 未观测健康度合计（按 ◆=0.1 计入）是否触发熔断
    pub fuse: bool,
    #[serde(default)]
    pub season: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

// ------------------------------------------------------------------ 参数健康度

/// 单参数健康度 h（F.1.3）。返回 None 表示"非 ◆ 且未观测"（由调用方决定剔除/重归一）。
fn param_h(p: &ParamDef, v: Option<f64>) -> Option<f64> {
    let v = v?;
    let h = match p.k.as_str() {
        "up" => {
            let lo = p.lo.unwrap_or(0.0);
            if v >= lo {
                1.0
            } else {
                let dc = (lo - p.crit.unwrap_or(lo)).max(1e-9);
                let d = lo - v;
                10.0f64.powf(-(d / dc).powi(2))
            }
        }
        "down" => {
            let hi = p.hi.unwrap_or(0.0);
            if v <= hi {
                1.0
            } else {
                let dc = (p.crit.unwrap_or(hi) - hi).max(1e-9);
                let d = v - hi;
                10.0f64.powf(-(d / dc).powi(2))
            }
        }
        "band" => {
            let lo = p.lo.unwrap_or(f64::NEG_INFINITY);
            let hi = p.hi.unwrap_or(f64::INFINITY);
            if v >= lo && v <= hi {
                1.0
            } else if v < lo {
                let dc = (lo - p.crit_lo.unwrap_or(lo)).max(1e-9);
                let d = lo - v;
                10.0f64.powf(-(d / dc).powi(2))
            } else {
                let dc = (p.crit_hi.unwrap_or(hi) - hi).max(1e-9);
                let d = v - hi;
                10.0f64.powf(-(d / dc).powi(2))
            }
        }
        "c" => v.clamp(0.0, 1.0),
        _ => v.clamp(0.0, 1.0),
    };
    Some(h.clamp(NN_H, 1.0))
}

/// 把 `PARAM.SUB.n` 拆成 (维度, 子簇)
pub fn split_code(code: &str) -> Option<(&str, &str, &str)> {
    let mut it = code.split('.');
    let dim = it.next()?;
    let sub = it.next()?;
    let num = it.next()?;
    Some((dim, sub, num))
}

// ------------------------------------------------------------------ 主计算

/// 计算 ANRI（纯函数）。`w_override` 给定时覆盖维度权重（A-1/A-2 直接指定用）；
/// 否则用套件 `w_dim` × 季节零和修正（若 `input.season` 给出）后归一。
pub fn compute_anri(input: &ResidenceInput, kit: &ClusterKit, w_override: Option<&IndexMap<String, f64>>, contract: &ResidenceContract) -> ResidenceOut {
    let dims_order = ["RSB", "RED", "RAF", "RMF"];
    let mut caps: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut nn_missing: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut fuse = false;

    // —— 1) 逐参数 h（按子簇聚合）
    // (dim, sub) → Vec<(code, h, w, is_nn)>
    let mut sub_acc: IndexMap<(String, String), Vec<(String, f64, f64, bool)>> = IndexMap::new();
    for (code, p) in &kit.params {
        let v = input.values.get(code).copied().flatten();
        let is_nn = p.is_nn();
        let (dim, sub) = match split_code(code) {
            Some((d, s, _)) => (d.to_string(), s.to_string()),
            None => continue,
        };
        match (v, param_h(p, v)) {
            (Some(_), Some(h)) => {
                if h <= NN_H + 1e-12 {
                    if is_nn {
                        nn_missing.push(code.clone());
                    } else {
                        missing.push(format!("{code}（h={h:.3} 达临界）"));
                    }
                    // 熔断：任一 h ≤0.1（含非 ◆ 达临界）
                    fuse = true;
                }
                sub_acc.entry((dim, sub)).or_default().push((code.clone(), h, p.w, is_nn));
            }
            _ => {
                if is_nn {
                    // ◆/◆ᶻ 不得跳过 → 按 h=0.1 保守计入
                    nn_missing.push(code.clone());
                    fuse = true;
                    sub_acc.entry((dim, sub)).or_default().push((code.clone(), NN_H, p.w, true));
                } else {
                    missing.push(code.clone());
                    // 非 ◆ 未观测：不计入该子簇（走观测率重归一）
                    sub_acc.entry((dim, sub)).or_default();
                }
            }
        }
    }
    nn_missing.sort();
    missing.sort();

    // —— 2) 子簇分（◆ 权 ×2；观测率 <50% 的子簇剔除）
    // 观测率：该子簇全部参数中"有值或 ◆ 计入"的占比
    let mut all_count: IndexMap<(String, String), usize> = IndexMap::new();
    for code in kit.params.keys() {
        if let Some((d, s, _)) = split_code(code) {
            *all_count.entry((d.to_string(), s.to_string())).or_insert(0) += 1;
        }
    }
    let mut sub_scores: IndexMap<(String, String), f64> = IndexMap::new();
    for ((dim, sub), items) in &sub_acc {
        let total = *all_count.get(&(dim.clone(), sub.clone())).unwrap_or(&items.len());
        let obs = items.len();
        // 观测率 <50% → 剔除（0 个参数的子簇也剔除）
        if obs == 0 || (obs * 2 < total) {
            continue;
        }
        let mut num = 0.0;
        let mut den = 0.0;
        for (_c, h, w, is_nn) in items {
            let ww = if *is_nn { w * 2.0 } else { *w };
            num += ww * h;
            den += ww;
        }
        if den > 0.0 {
            sub_scores.insert((dim.clone(), sub.clone()), num / den);
        }
    }

    // —— 3) 维度分：R = Σ W S（活跃子簇重归一）
    let wsub_of = |dim: &str| -> &IndexMap<String, f64> {
        match dim {
            "RSB" => &contract.w_sub.rsb,
            "RED" => &contract.w_sub.red,
            "RAF" => &contract.w_sub.raf_mul,
            "RMF" => &contract.w_sub.rmf,
            _ => &contract.w_sub.rsb,
        }
    };
    let mut dim_r: IndexMap<String, f64> = IndexMap::new();
    for dim in dims_order {
        if dim == "RAF" {
            // 乘性版：FL/LT/UV 加权和 × S_CR^κ（CR 未启用 → 乘子 1）
            let mut num = 0.0;
            let mut den = 0.0;
            for sub in ["FL", "LT", "UV"] {
                if let Some(s) = sub_scores.get(&(dim.to_string(), sub.to_string())) {
                    if let Some(w) = wsub_of(dim).get(sub) {
                        num += w * s;
                        den += w;
                    }
                }
            }
            if den > 0.0 {
                let mut r = num / den;
                if let Some(cr) = sub_scores.get(&(dim.to_string(), "CR".to_string())) {
                    let kappa = if *cr < 0.5 { 1.0 } else { 0.5 };
                    r *= cr.powf(kappa);
                }
                dim_r.insert(dim.to_string(), r.clamp(0.0, 1.0));
            }
        } else {
            let mut num = 0.0;
            let mut den = 0.0;
            for (sub, w) in wsub_of(dim) {
                if let Some(s) = sub_scores.get(&(dim.to_string(), sub.clone())) {
                    num += w * s;
                    den += w;
                }
            }
            if den > 0.0 {
                dim_r.insert(dim.to_string(), (num / den).clamp(0.0, 1.0));
            }
        }
    }

    // —— 4) 权重：w_override 优先，否则 w_dim + 季节修正 → 归一（只对已算出的维度归一）
    let mut w_base: IndexMap<String, f64> = IndexMap::new();
    match w_override {
        Some(w) => {
            for d in dims_order {
                if let Some(v) = w.get(d) {
                    w_base.insert(d.to_string(), *v);
                }
            }
        }
        None => {
            for d in dims_order {
                let mut v = *kit.w_dim.get(d).unwrap_or(&0.0);
                if let Some(season) = &input.season {
                    if let Some(delta) = contract.season_delta.get(season).and_then(|m| m.get(d)) {
                        v += *delta;
                    }
                }
                w_base.insert(d.to_string(), v);
            }
        }
    }
    // 归一（只算 present 的维度；若全部为 0 → 平均）
    let active_sum: f64 = dims_order.iter().filter(|d| dim_r.contains_key(**d)).filter_map(|d| w_base.get(*d)).sum();
    let active_n = dims_order.iter().filter(|d| dim_r.contains_key(**d)).count();
    if active_n == 0 {
        // 无任何可算维度：不编造 → ANRI 0，告急
        return ResidenceOut {
            cluster: String::new(),
            species: kit.species.clone(),
            k_species: kit.k_species,
            dims: IndexMap::new(),
            psi: 0.0,
            k_bal: 0.0,
            anri: 0.0,
            anri_raw: 0.0,
            grade: "告急".into(),
            alert: 3,
            warnings: vec!["无可算维度（参数全缺测且非 ◆）".into()],
            caps: vec!["无数据".into()],
            nn_missing,
            missing,
            provisional: true,
            fuse: true,
            season: input.season.clone(),
            note: Some("阳宅旁路：无参数可算，不编造分数".into()),
        };
    }

    let mut dims: IndexMap<String, DimOut> = IndexMap::new();
    let mut psi = 0.0;
    let mut all_r: Vec<f64> = Vec::new();
    let mut warnings_extra: Vec<String> = Vec::new();
    for d in dims_order {
        let Some(&r) = dim_r.get(d) else { continue };
        let w_raw = *w_base.get(d).unwrap_or(&0.0);
        let w = if active_sum.abs() > 1e-12 { w_raw / active_sum } else { 1.0 / active_n as f64 };
        let r_tilde = if r <= 0.0 { 0.0 } else { r.powf(kit.k_species) };
        let peak = contract.peaks.get(d);
        let (mu, sigma) = peak.map(|p| (p.mu, p.sigma)).unwrap_or((0.8, 0.13));
        let p = if r_tilde >= mu {
            1.0
        } else {
            let z = (mu - r_tilde) / sigma;
            (-0.5 * z * z).exp()
        };
        psi += w * p;
        all_r.push(r);
        let mut sub_out: IndexMap<String, f64> = IndexMap::new();
        for (sub, _w_sub) in wsub_of(d) {
            if let Some(s) = sub_scores.get(&(d.to_string(), sub.clone())) {
                sub_out.insert(sub.clone(), r4(*s));
            }
        }
        // 乘性 RAF 的 S_CR 也记入 sub（若启用）
        if d == "RAF" {
            if let Some(cr) = sub_scores.get(&(d.to_string(), "CR".to_string())) {
                sub_out.insert("CR".to_string(), r4(*cr));
            }
        }
        dims.insert(d.to_string(), DimOut { r: r4(r), r_tilde: r4(r_tilde), p: r4(p), w: r4(w), sub: sub_out });
    }
    psi *= 100.0;
    // 全 0 权重 / 无维度
    if dims.is_empty() {
        psi = 0.0;
    }

    // —— 5) K_bal（用原始 R；主项按 F.8.3 文本用 R̃ 的说明——公式里是 R；示例用原始 R）
    let wbar = contract.k_bal.w_bar;
    let eps = contract.k_bal.epsilon;
    let mut pair_sum = 0.0;
    for i in 0..all_r.len() {
        for j in (i + 1)..all_r.len() {
            let d = all_r[i] - all_r[j];
            pair_sum += d * d;
        }
    }
    let min_r = all_r.iter().cloned().fold(f64::INFINITY, f64::min);
    let k_bal = if all_r.is_empty() {
        0.0
    } else {
        (-0.5 * wbar * pair_sum).exp() * min_r.max(1e-9).powf(eps)
    };

    // —— 6) ANRI + 硬规则
    let anri_raw = psi * k_bal;
    let mut anri = anri_raw;

    // ◆ 封顶：任一 ◆/◆ᶻ h <0.5（含缺测按 0.1）
    let mut nn_fail = false;
    for (code, p) in &kit.params {
        if !p.is_nn() {
            continue;
        }
        let v = input.values.get(code).copied().flatten();
        if let Some(h) = param_h(p, v) {
            if h < 0.5 {
                nn_fail = true;
            }
        } else {
            nn_fail = true; // 未观测 ◆ 已按 h=0.1 计入
        }
    }
    if nn_fail {
        anri = anri.min(contract.caps.nn_fail_cap);
        caps.push(format!("◆封顶{:.0}", contract.caps.nn_fail_cap));
    }
    if fuse {
        anri = anri.min(contract.caps.fuse_cap);
        caps.push(format!("熔断{:.0}", contract.caps.fuse_cap));
    }
    if !nn_missing.is_empty() {
        warnings.push(format!("◆未验证，仅供初筛（◆/◆ᶻ 未观测 {} 项按 h=0.1 计入）", nn_missing.len()));
    }
    if input.veto {
        caps.push("veto".into());
        warnings.push("veto：不合规（熔断，优先于一切评分结论）".into());
        anri = anri.min(contract.caps.fuse_cap);
    }
    warnings.extend(warnings_extra.drain(..));

    // —— 7) 等级与预警
    let grade = if input.veto {
        "不合规".to_string()
    } else if anri >= 88.0 {
        "卓越（境）".to_string()
    } else if anri >= 75.0 {
        "良好".to_string()
    } else if anri >= 60.0 {
        "合格".to_string()
    } else if anri >= 45.0 {
        "待改善".to_string()
    } else {
        "告急".to_string()
    };
    let ratio = (anri / 100.0).clamp(0.0, 1.0);
    let alert: u8 = if ratio >= 0.8 {
        0
    } else if ratio >= 0.6 {
        1
    } else if ratio >= 0.4 {
        2
    } else {
        3
    };
    let provisional = !nn_missing.is_empty();

    ResidenceOut {
        cluster: String::new(),
        species: kit.species.clone(),
        k_species: kit.k_species,
        dims,
        psi: r4(psi),
        k_bal: r4(k_bal),
        anri: r4(anri),
        anri_raw: r4(anri_raw),
        grade,
        alert,
        warnings,
        caps,
        nn_missing,
        missing,
        provisional,
        fuse,
        season: input.season.clone(),
        note: Some("阳宅旁路（只算不判）：结果不进 QYD payload、不改 7 单回归；「◆未验证，仅供初筛」时不得出达标结论".into()),
    }
}

/// 便捷：按契约里的簇代码计算（自动填 cluster 字段）
pub fn compute_by_cluster(input: &ResidenceInput, cluster: &str, contract: &ResidenceContract) -> Option<ResidenceOut> {
    let kit = contract.clusters.get(cluster)?;
    let mut out = compute_anri(input, kit, None, contract);
    out.cluster = cluster.to_string();
    Some(out)
}

/// 季节 → 由节气码推断（立春..谷雨=spring，立夏..大暑=summer，立秋..霜降=autumn，其余 winter）
pub fn season_of_term(term: &str) -> &'static str {
    match term {
        "lichun" | "yushui" | "jingzhe" | "chunfen" | "qingming" | "guyu" => "spring",
        "lixia" | "xiaoman" | "mangzhong" | "xiazhi" | "xiaoshu" | "dashu" => "summer",
        "liqiu" | "chushu" | "bailu" | "qiufen" | "hanlu" | "shuangjiang" => "autumn",
        _ => "winter",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> &'static ResidenceContract {
        crate::contract::residence()
    }

    fn kit_from_params(species: &str, k_species: f64, w_dim: &[(&str, f64)], params: &[(&str, ParamDef)]) -> ClusterKit {
        let mut w = IndexMap::new();
        for (d, v) in w_dim {
            w.insert(d.to_string(), *v);
        }
        let mut pm = IndexMap::new();
        for (c, p) in params {
            pm.insert(c.to_string(), (*p).clone());
        }
        ClusterKit { species: species.to_string(), k_species, w_dim: w, params: pm }
    }

    fn p_up(lo: f64, crit: f64) -> ParamDef {
        ParamDef { k: "up".into(), lo: Some(lo), crit: Some(crit), ..blank() }
    }
    fn blank() -> ParamDef {
        ParamDef { k: "c".into(), lo: None, hi: None, crit: None, crit_lo: None, crit_hi: None, w: 1.0, nn: None, g: None, src: None, name: None, unit: None, note: None }
    }

    /// 用例 A-1（10-阳宅 F.8.5 / E.5.4 三猫家庭）：R=(.80,.85,.75,.60)，w=(.30,.15,.15,.40)，K=1.05
    /// → Ψ=77.54，K_bal=0.8460，ANRI=65.6 合格
    #[test]
    fn a1_peaks_and_coordination_example() {
        // 用 4 个空套件 + w_override 直接算：每维给一个 c 型参数（值=给定 R）
        let params: Vec<(&str, ParamDef)> = vec![
            ("RSB.SP.05", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
            ("RED.TH.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
            ("RAF.FL.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
            ("RMF.SB.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
        ];
        let kit = kit_from_params("猫", 1.05, &[("RSB", 0.3), ("RED", 0.15), ("RAF", 0.15), ("RMF", 0.4)], &params);
        let mut vals = IndexMap::new();
        vals.insert("RSB.SP.05".to_string(), Some(0.80));
        vals.insert("RED.TH.01".to_string(), Some(0.85));
        vals.insert("RAF.FL.01".to_string(), Some(0.75));
        vals.insert("RMF.SB.01".to_string(), Some(0.60));
        let input = ResidenceInput { values: vals, veto: false, season: None };
        let out = compute_anri(&input, &kit, None, contract());
        // R̃ 与 p
        assert!((out.dims["RSB"].r_tilde - 0.7911).abs() < 0.001, "{:?}", out.dims["RSB"]);
        assert!((out.dims["RED"].r_tilde - 0.8431).abs() < 0.001);
        assert!((out.dims["RAF"].r_tilde - 0.7393).abs() < 0.001);
        assert!((out.dims["RMF"].r_tilde - 0.5849).abs() < 0.001);
        assert!((out.dims["RSB"].p - 0.9715).abs() < 0.001);
        assert!((out.dims["RED"].p - 1.0).abs() < 0.0001);
        assert!((out.dims["RAF"].p - 0.8967).abs() < 0.001);
        assert!((out.dims["RMF"].p - 0.4987).abs() < 0.001);
        assert!((out.psi - 77.54).abs() < 0.05, "psi {}", out.psi);
        assert!((out.k_bal - 0.8460).abs() < 0.001, "k_bal {}", out.k_bal);
        assert!((out.anri - 65.6).abs() < 0.1, "anri {}", out.anri);
        assert_eq!(out.grade, "合格");
        assert_eq!(out.alert, 1);
    }

    /// 用例 A-2（F.1.7 完整链条）：RSB 子簇 SP .85 / FZ .90 / VS .8333 / GD .60 / DR 1.00 → R=0.831；
    /// K=0.90，w=(.30,.25,.25,.20)，其余三维 R=(0.75,0.78,0.70) → Ψ=99.66，K_bal=0.8953，ANRI=89.2（卓越）
    #[test]
    fn a2_full_chain_example() {
        // 用 c 型参数把每个子簇的 S 值直接给定
        let mut params: Vec<(&str, ParamDef)> = Vec::new();
        for (code, v) in [("RSB.SP.01", 0.85), ("RSB.FZ.01", 0.90), ("RSB.VS.01", 0.8333), ("RSB.GD.01", 0.60), ("RSB.DR.01", 1.0)] {
            let _ = v;
            params.push((code, ParamDef { k: "c".into(), w: 1.0, ..blank() }));
        }
        params.push(("RED.TH.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }));
        params.push(("RAF.FL.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }));
        params.push(("RMF.SB.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }));
        let kit = kit_from_params("猪", 0.90, &[("RSB", 0.30), ("RED", 0.25), ("RAF", 0.25), ("RMF", 0.20)], &params);
        let mut vals = IndexMap::new();
        for (code, v) in [("RSB.SP.01", 0.85), ("RSB.FZ.01", 0.90), ("RSB.VS.01", 0.8333), ("RSB.GD.01", 0.60), ("RSB.DR.01", 1.0)] {
            vals.insert(code.to_string(), Some(v));
        }
        vals.insert("RED.TH.01".into(), Some(0.75));
        vals.insert("RAF.FL.01".into(), Some(0.78));
        vals.insert("RMF.SB.01".into(), Some(0.70));
        let out = compute_anri(&ResidenceInput { values: vals, veto: false, season: None }, &kit, None, contract());
        assert!((out.dims["RSB"].r - 0.831).abs() < 0.001, "{:?}", out.dims["RSB"]);
        assert!((out.dims["RSB"].r_tilde - 0.8465).abs() < 0.001);
        assert!((out.psi - 99.66).abs() < 0.05, "psi {}", out.psi);
        assert!((out.k_bal - 0.8953).abs() < 0.001, "k_bal {}", out.k_bal);
        assert!((out.anri - 89.2).abs() < 0.1, "anri {}", out.anri);
        assert_eq!(out.grade, "卓越（境）");
    }

    #[test]
    fn h_boundaries_and_floor() {
        // up: lo=12 crit=8 → 值 12→1；10（d=2,dc=4 → 10^-0.25=0.5623）；8→0.1；7→仍钳 0.1（不得为 0）
        let p = p_up(12.0, 8.0);
        assert_eq!(param_h(&p, Some(12.0)), Some(1.0));
        assert!((param_h(&p, Some(10.0)).unwrap() - 0.5623).abs() < 0.002);
        assert!((param_h(&p, Some(8.0)).unwrap() - 0.1).abs() < 1e-9);
        assert_eq!(param_h(&p, Some(7.0)).unwrap(), NN_H, "值域不得为 0，钳到 0.1");
        assert_eq!(param_h(&p, Some(-100.0)).unwrap(), NN_H);
        // band: 区间内 1，越界按侧 dc
        let mut b = blank();
        b.k = "band".into();
        b.lo = Some(50.0);
        b.hi = Some(75.0);
        b.crit_lo = Some(30.0);
        b.crit_hi = Some(90.0);
        assert_eq!(param_h(&b, Some(60.0)), Some(1.0));
        assert!((param_h(&b, Some(30.0)).unwrap() - 0.1).abs() < 1e-9);
        assert!((param_h(&b, Some(90.0)).unwrap() - 0.1).abs() < 1e-9);
        // c 型：给定值直接为 h（0..1 钳制）
        assert_eq!(param_h(&b, None), None);
        let mut c = blank();
        c.k = "c".into();
        assert_eq!(param_h(&c, Some(0.7)), Some(0.7));
    }

    #[test]
    fn nn_missing_caps_to_59_and_fuse_44() {
        // Z1.2 牛：给一个 ◆ 参数缺测（RSB.SP.05）→ nn_missing → 封顶 59 + 熔断 44，provisional
        let k = contract();
        let kit = k.clusters.get("Z1.2").unwrap();
        let mut vals: IndexMap<String, Option<f64>> = IndexMap::new();
        // 其余 ◆ 给好值（1.0），使只有 SP.05 缺
        for (code, p) in &kit.params {
            if p.is_nn() {
                vals.insert(code.clone(), Some(if p.k == "c" { 1.0 } else { p.lo.or(p.hi).unwrap_or(1.0) }));
            }
        }
        vals.insert("RSB.SP.05".into(), None); // ◆ 缺测
        let out = compute_anri(&ResidenceInput { values: vals, veto: false, season: None }, kit, None, k);
        assert!(out.nn_missing.contains(&"RSB.SP.05".to_string()), "{:?}", out.nn_missing);
        assert!(out.caps.iter().any(|c| c.starts_with("◆封顶")), "{:?}", out.caps);
        assert!(out.caps.iter().any(|c| c.starts_with("熔断")), "{:?}", out.caps);
        assert!(out.anri <= 44.0 + 1e-9, "熔断封顶 44，got {}", out.anri);
        assert!(out.provisional);
        assert!(out.warnings.iter().any(|w| w.contains("◆未验证")), "{:?}", out.warnings);
    }

    #[test]
    fn veto_marks_noncompliant() {
        let k = contract();
        let kit = k.clusters.get("Z1.1").unwrap();
        let mut vals: IndexMap<String, Option<f64>> = IndexMap::new();
        for (code, p) in &kit.params {
            vals.insert(code.clone(), Some(if p.k == "c" { 1.0 } else { p.lo.or(p.hi).unwrap_or(1.0) }));
        }
        let out = compute_anri(&ResidenceInput { values: vals, veto: true, season: None }, kit, None, k);
        assert_eq!(out.grade, "不合规");
        assert!(out.caps.iter().any(|c| c == "veto"));
        assert!(out.warnings.iter().any(|w| w.contains("不合规")));
        assert!(out.anri <= 44.0 + 1e-9);
    }

    #[test]
    fn c_type_four_levels() {
        // C 型查表四档：1 / 0.7 / 0.4 / 0.1 直接作为 h 进入子簇分
        let mut c = blank();
        c.k = "c".into();
        assert_eq!(param_h(&c, Some(1.0)), Some(1.0));
        assert_eq!(param_h(&c, Some(0.7)), Some(0.7));
        assert_eq!(param_h(&c, Some(0.4)), Some(0.4));
        assert_eq!(param_h(&c, Some(0.1)), Some(0.1));
    }

    #[test]
    fn subcluster_dropped_when_observation_below_half() {
        // RSB 有 5 个子簇参数（SP/FZ/VS/GD/DR），只给 SP → 其余 4 个 0 观测被剔除，R_RSB = S_SP
        // 但若某子簇 2 个参数只给 1 个（<50%）→ 该子簇剔除
        let params = vec![
            ("RSB.SP.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
            ("RSB.FZ.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
            ("RSB.FZ.02", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
            ("RED.TH.01", ParamDef { k: "c".into(), w: 1.0, ..blank() }),
        ];
        let kit = kit_from_params("牛", 1.05, &[("RSB", 0.25), ("RED", 0.30), ("RAF", 0.25), ("RMF", 0.20)], &params);
        let mut vals = IndexMap::new();
        vals.insert("RSB.SP.01".to_string(), Some(0.8));
        vals.insert("RSB.FZ.01".to_string(), Some(0.9)); // FZ 只给 1/2 → 观测率 50%？2 个参数给 1 个 = 50% ≥50 → 保留
        vals.insert("RED.TH.01".to_string(), Some(0.7));
        let out = compute_anri(&ResidenceInput { values: vals, veto: false, season: None }, &kit, None, contract());
        // FZ 观测率 1/2 = 50% → 保留
        assert!(out.dims["RSB"].sub.contains_key("FZ"), "{:?}", out.dims["RSB"].sub);
        // 若把 FZ.01 也去掉 → FZ 观测率 0 → 剔除，RSB 只剩 SP
        let mut vals2 = IndexMap::new();
        vals2.insert("RSB.SP.01".to_string(), Some(0.8));
        vals2.insert("RED.TH.01".to_string(), Some(0.7));
        let out2 = compute_anri(&ResidenceInput { values: vals2, veto: false, season: None }, &kit, None, contract());
        assert!(!out2.dims["RSB"].sub.contains_key("FZ"));
        assert!((out2.dims["RSB"].r - 0.8).abs() < 1e-9, "{:?}", out2.dims["RSB"]);
    }

    #[test]
    fn seasonal_weight_matrix_matches_f54() {
        // F.5.4：夏 RED +0.08 → 马 RED 0.30+0.08=0.38（其余归一后）
        let k = contract();
        let kit = k.clusters.get("Z1.1").unwrap();
        let mut vals = IndexMap::new();
        for (code, p) in &kit.params {
            vals.insert(code.clone(), Some(if p.k == "c" { 1.0 } else { p.lo.or(p.hi).unwrap_or(1.0) }));
        }
        let out = compute_anri(&ResidenceInput { values: vals, veto: false, season: Some("summer".into()) }, kit, None, k);
        // 归一后 RED 权重应为 0.38/1.0（零和 → 和仍 1）→ 0.38
        assert!((out.dims["RED"].w - 0.38).abs() < 0.002, "summer RED w = {}", out.dims["RED"].w);
        let out_w = compute_anri(&ResidenceInput { values: out_dummy_values(&kit), veto: false, season: Some("winter".into()) }, kit, None, k);
        // 冬 RMF +0.08 → 0.17+0.08=0.25
        assert!((out_w.dims["RMF"].w - 0.25).abs() < 0.002, "winter RMF w = {}", out_w.dims["RMF"].w);
        let _ = out_dummy_values(&kit);
    }
    fn out_dummy_values(kit: &ClusterKit) -> IndexMap<String, Option<f64>> {
        let mut vals = IndexMap::new();
        for (code, p) in &kit.params {
            vals.insert(code.clone(), Some(if p.k == "c" { 1.0 } else { p.lo.or(p.hi).unwrap_or(1.0) }));
        }
        vals
    }

    #[test]
    fn real_clusters_compute_and_season_helper() {
        let k = contract();
        assert_eq!(k.clusters.len(), 2);
        for (cid, kit) in &k.clusters {
            let vals = out_dummy_values(kit);
            let out = compute_compat(cid, vals, k);
            assert!(out.anri > 80.0, "{cid} 全达标应高分: {}", out.anri);
            assert!(out.nn_missing.is_empty());
        }
        assert_eq!(season_of_term("xiaoshu"), "summer");
        assert_eq!(season_of_term("lidong"), "winter");
        assert_eq!(season_of_term("lichun"), "spring");
        assert_eq!(season_of_term("qiufen"), "autumn");
    }

    fn compute_compat(cid: &str, vals: IndexMap<String, Option<f64>>, k: &ResidenceContract) -> ResidenceOut {
        compute_by_cluster(&ResidenceInput { values: vals, veto: false, season: None }, cid, k).unwrap()
    }
}
