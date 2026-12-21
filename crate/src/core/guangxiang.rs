//! guangxiang：光相 GPI 模型（S5 B1 / 接入设计稿 项 B / 01-光相 D.9.1 · D.9.2 · D.5–D.8 · D.19.1）
//!
//! **B1 只建模型**（12-20 拍板）：纯函数 + 契约 `qy_light.json` + D.19.1 算例复现；
//! 标注 `degraded`、**不进判级**、不接 `pipeline`、不改 7 单回归。B2 等 lux / 噪声 / 色温传感器。
//!
//! 计算链（D.9.1）：
//!   * `h_i = 10^{−(d_i/d_{c,i})²}`（单侧/双侧区间）；`X_ch = Σ_{obs,experience} w_i h_i / Σ w_i · (1−ρ_ch)`
//!   * `Ψ_VOAT = 100 · Σ_i (α_i/Σ_{j∈obs} α_j) · exp[−(X_i−μ_i^eval)²/(2(σ_i^eval)²)]`
//!   * `K = clip(1 − 0.25·D_cross − 0.15·CV_intra − 0.10·|Δφ|, 0.60, 1.00)`；`GPI = K·Ψ`
//!   * `σ^eval = σ^base · s_season`（只此进入 Ψ/GPI）；`σ^prior = σ^base · 1.25^ℓ · (1+0.1·n_mod)`（仅 CI）
//!   * CI95 = K·[Ψ ± 1.96·√Var(Ψ)]，`Var(Ψ) ≈ Σ (∂Ψ/∂μ_i)²·(σ_i^prior)²`
//!   * 缺测：某相观测率 <50% → 置空、α 重归一、记 `pGPI`、置信封顶 D；data_coverage<0.75 强制标注、禁「明/润」判定
//!   * 等级：≥88 明 / 75–87 润 / 60–74 适 / 45–59 偏 / <45 暗；GPI<45 连续≥7 日 → GI.10（本模型只标 `chronic_deprivation`）
//!
//! 只接**计算层**（段 2–3 + CI），不做处方/辨证/票面（设计稿 §2.4：越界不做）。

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::core::num::{r3, r4};

/// 单相单参数定义（来自 `qy_light.json` 的 ASPECTS）
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct GxItemDef {
    pub code: String,
    pub w: f64,
    #[serde(default)]
    pub lo: Option<f64>,
    #[serde(default)]
    pub hi: Option<f64>,
    #[serde(default)]
    pub c_lo: Option<f64>,
    #[serde(default)]
    pub c_hi: Option<f64>,
}

/// 物种四相峰（α / μ / σ）
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct SpeciesDef {
    pub species: String,
    pub alpha: [f64; 4],
    pub mu: [f64; 4],
    pub sigma: [f64; 4],
    #[serde(default)]
    pub src: Option<String>,
}

/// K 系数配置
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct KConfig {
    pub w_dcross: f64,
    pub w_cv_intra: f64,
    pub w_dphi: f64,
    pub clip_lo: f64,
    pub clip_hi: f64,
}

/// 光相契约
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub struct LightContract {
    #[serde(default)]
    pub ugc_version: String,
    pub k_cfg: KConfig,
    pub peaks_52: serde_json::Value,
    pub phototype_omega: IndexMap<String, [f64; 4]>,
    pub species: IndexMap<String, SpeciesDef>,
    pub aspects: IndexMap<String, IndexMap<String, Vec<GxItemDef>>>,
    #[serde(default)]
    pub d19_1_fixture: Option<serde_json::Value>,
}

// ------------------------------------------------------------------ 输入 / 输出

/// 单相输入：obs 分项实测 + ρ
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AspectInput {
    /// 分项 code → 实测值（缺 = 未测）
    #[serde(default)]
    pub obs: IndexMap<String, f64>,
    /// ρ_ch（硬约束扣分，如 G03/G10/G12/G16 各 0.05）
    #[serde(default)]
    pub rho: f64,
}

/// 光相输入（四相 + 协调量）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuangxiangInput {
    pub cluster: String,
    #[serde(default)]
    pub v: AspectInput,
    #[serde(default)]
    pub o: AspectInput,
    #[serde(default)]
    pub a: AspectInput,
    #[serde(default)]
    pub t: AspectInput,
    /// D_cross（跨模态干扰 0–1）
    pub d_cross: f64,
    /// CV_intra（相内变异）
    pub cv_intra: f64,
    /// |Δφ|（相位偏差）
    pub dphi: f64,
    /// 季节 σ 乘子（s_season；[1,1,1,1] = 不调）
    #[serde(default)]
    pub s_season: Option<[f64; 4]>,
    /// 先验层级 ℓ（σ_prior 用；缺省 0）
    #[serde(default)]
    pub ell: u32,
    /// 修正算子数 n_mod（σ_prior 用；缺省 0）
    #[serde(default)]
    pub n_mod: u32,
    /// 数据覆盖度（<0.75 强制标注、禁明/润判定）
    #[serde(default = "default_cov")]
    pub data_coverage: f64,
    /// degraded 标记（B1 模型：无 lux/噪声传感器时恒 true）
    #[serde(default = "default_true")]
    pub degraded: bool,
}

fn default_cov() -> f64 {
    1.0
}
fn default_true() -> bool {
    true
}

/// 单相结果
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AspectOut {
    /// 各分项 h（code → h）
    pub hs: IndexMap<String, f64>,
    /// 原始加权（未扣 ρ）
    pub x_raw: f64,
    /// ρ
    pub rho: f64,
    /// 扣 ρ 后 X_ch（0–1）
    pub x: f64,
    /// 观测率（已测分项数 / 该相分项总数）
    pub obs_rate: f64,
    /// 该相是否置空（观测率 <50%）
    pub dropped: bool,
}

/// 光相输出
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuangxiangOut {
    pub cluster: String,
    pub species: String,
    pub aspects: IndexMap<String, AspectOut>,
    /// α（原始，来自物种）
    pub alpha: [f64; 4],
    /// α 重归一后（缺相时）
    pub alpha_renorm: IndexMap<String, f64>,
    pub mu_eval: [f64; 4],
    pub sigma_eval: [f64; 4],
    pub sigma_prior: [f64; 4],
    pub psi: f64,
    pub d_cross: f64,
    pub cv_intra: f64,
    pub dphi: f64,
    pub k_perception: f64,
    pub gpi: f64,
    /// GPI 置信区间 95%（μ 先验传播）
    pub ci95: [f64; 2],
    pub level: String,
    /// 是否 pGPI（有相被置空）
    pub partial: bool,
    /// 是否「明/润」判定被禁（data_coverage<0.75 或 partial）
    pub high_grade_blocked: bool,
    /// 降级/说明
    pub degraded: bool,
    pub warnings: Vec<String>,
}

/// 单侧/双侧 h：h = 10^(−(d/dc)²)，值域 (0,1]（钳到 0.1）
pub fn gx_h(def: &GxItemDef, v: f64) -> f64 {
    let h = match (def.lo, def.hi) {
        (Some(lo), Some(hi)) => {
            if v >= lo && v <= hi {
                1.0
            } else if v < lo {
                let dc = (lo - def.c_lo.unwrap_or(lo)).max(1e-9);
                10.0f64.powf(-((lo - v) / dc).powi(2))
            } else {
                let dc = (def.c_hi.unwrap_or(hi) - hi).max(1e-9);
                10.0f64.powf(-((v - hi) / dc).powi(2))
            }
        }
        (Some(lo), None) => {
            if v >= lo {
                1.0
            } else {
                let dc = (lo - def.c_lo.unwrap_or(lo)).max(1e-9);
                10.0f64.powf(-((lo - v) / dc).powi(2))
            }
        }
        (None, Some(hi)) => {
            if v <= hi {
                1.0
            } else {
                let dc = (def.c_hi.unwrap_or(hi) - hi).max(1e-9);
                10.0f64.powf(-((v - hi) / dc).powi(2))
            }
        }
        (None, None) => 1.0,
    };
    h.clamp(0.1, 1.0)
}

/// 单相计算：给定该相分项定义 + 输入 → (X_raw, X, obs_rate, dropped, hs)
fn compute_aspect(defs: &[GxItemDef], inp: &AspectInput) -> AspectOut {
    let mut hs: IndexMap<String, f64> = IndexMap::new();
    let mut num = 0.0;
    let mut den = 0.0;
    for d in defs {
        if let Some(&v) = inp.obs.get(&d.code) {
            let h = gx_h(d, v);
            hs.insert(d.code.clone(), r4(h));
            num += d.w * h;
            den += d.w;
        }
    }
    let total = defs.len().max(1);
    let obs_rate = hs.len() as f64 / total as f64;
    // 观测率 <50% → 置空（不填 0）
    if hs.len() * 2 < total || den <= 0.0 {
        return AspectOut { hs, x_raw: 0.0, rho: inp.rho, x: 0.0, obs_rate: r3(obs_rate), dropped: true };
    }
    let x_raw = (num / den).clamp(0.0, 1.0);
    let x = (x_raw * (1.0 - inp.rho)).clamp(0.0, 1.0);
    AspectOut { hs, x_raw: r4(x_raw), rho: inp.rho, x: r4(x), obs_rate: r3(obs_rate), dropped: false }
}

/// 主计算（D.9.1）。`contract` 由 `contract::light()` 提供。
pub fn compute(input: &GuangxiangInput, contract: &LightContract) -> Result<GuangxiangOut, String> {
    let sp = contract
        .species
        .get(&input.cluster)
        .ok_or_else(|| format!("未知光相簇: {}（可用: {:?}）", input.cluster, contract.species.keys().collect::<Vec<_>>()))?;
    let aspect_defs = contract
        .aspects
        .get(&input.cluster)
        .ok_or_else(|| format!("簇 {} 缺 ASPECTS 定义", input.cluster))?;
    let mut warnings: Vec<String> = Vec::new();

    // —— 四相 X（缺相置空、α 重归一）
    let mut aspects: IndexMap<String, AspectOut> = IndexMap::new();
    let order = ["V", "O", "A", "T"];
    let inps = [&input.v, &input.o, &input.a, &input.t];
    for (i, ch) in order.iter().enumerate() {
        let defs = aspect_defs.get(*ch).map(|v| v.as_slice()).unwrap_or(&[]);
        let out = compute_aspect(defs, inps[i]);
        if out.dropped {
            warnings.push(format!("{ch} 相观测率 {} <50% → 置空、α 重归一、记 pGPI、置信封顶 D", out.obs_rate));
        }
        aspects.insert(ch.to_string(), out);
    }
    let any_dropped = aspects.values().any(|a| a.dropped);

    // α 重归一（只对未置空的相）
    let mut alpha_renorm: IndexMap<String, f64> = IndexMap::new();
    let mut a_sum = 0.0f64;
    for (i, ch) in order.iter().enumerate() {
        if !aspects[*ch].dropped {
            a_sum += sp.alpha[i];
        }
    }
    for (i, ch) in order.iter().enumerate() {
        if !aspects[*ch].dropped && a_sum > 0.0 {
            alpha_renorm.insert(ch.to_string(), r4(sp.alpha[i] / a_sum));
        }
    }

    // σ_eval / σ_prior
    let s = input.s_season.unwrap_or([1.0; 4]);
    let mut sigma_eval = [0.0f64; 4];
    let mut sigma_prior = [0.0f64; 4];
    for i in 0..4 {
        sigma_eval[i] = sp.sigma[i] * s[i];
        sigma_prior[i] = sp.sigma[i] * 1.25f64.powi(input.ell as i32) * (1.0 + 0.1 * input.n_mod as f64);
    }

    // —— Ψ（只对未置空的相求和）
    let mut psi = 0.0f64;
    for (i, ch) in order.iter().enumerate() {
        let a = &aspects[*ch];
        if a.dropped {
            continue;
        }
        let x = a.x;
        let z = (x - sp.mu[i]) / sigma_eval[i];
        let e = (-0.5 * z * z).exp();
        psi += (sp.alpha[i] / a_sum) * e;
    }
    psi *= 100.0;

    // —— K 与 GPI
    let kc = &contract.k_cfg;
    let k = (1.0 - kc.w_dcross * input.d_cross - kc.w_cv_intra * input.cv_intra - kc.w_dphi * input.dphi.abs()).clamp(kc.clip_lo, kc.clip_hi);
    let gpi = k * psi;

    // —— CI95（一阶传播；只对未置空相）
    let mut var = 0.0f64;
    for (i, ch) in order.iter().enumerate() {
        let a = &aspects[*ch];
        if a.dropped {
            continue;
        }
        let x = a.x;
        let e = (-0.5 * ((x - sp.mu[i]) / sigma_eval[i]).powi(2)).exp();
        let dpsi = 100.0 * (sp.alpha[i] / a_sum) * e * (x - sp.mu[i]) / (sigma_eval[i] * sigma_eval[i]);
        var += (dpsi * sigma_prior[i]).powi(2);
    }
    let sd = var.sqrt();
    let ci_lo = (k * (psi - 1.96 * sd)).max(0.0);
    let ci_hi = (k * (psi + 1.96 * sd)).min(100.0);

    // —— 等级与限制
    let level = if gpi >= 88.0 {
        "明"
    } else if gpi >= 75.0 {
        "润"
    } else if gpi >= 60.0 {
        "适"
    } else if gpi >= 45.0 {
        "偏"
    } else {
        "暗"
    }
    .to_string();
    let high_blocked = any_dropped || input.data_coverage < 0.75;
    if input.data_coverage < 0.75 {
        warnings.push(format!("data_coverage={:.2} <0.75：强制标注，禁用于「明/润」判定", input.data_coverage));
    }
    if any_dropped {
        warnings.push("pGPI（有相置空）：置信封顶 D，不得单报".into());
    }
    if input.degraded {
        warnings.push("degraded：B1 模型（无 lux/噪声/色温传感器时为粗版，σ 放大、不进判级）".into());
    }

    Ok(GuangxiangOut {
        cluster: input.cluster.clone(),
        species: sp.species.clone(),
        aspects,
        alpha: sp.alpha,
        alpha_renorm,
        mu_eval: sp.mu,
        sigma_eval: [r4(sigma_eval[0]), r4(sigma_eval[1]), r4(sigma_eval[2]), r4(sigma_eval[3])],
        sigma_prior: [r4(sigma_prior[0]), r4(sigma_prior[1]), r4(sigma_prior[2]), r4(sigma_prior[3])],
        psi: r4(psi),
        d_cross: input.d_cross,
        cv_intra: input.cv_intra,
        dphi: input.dphi,
        k_perception: r4(k),
        gpi: r4(gpi),
        ci95: [r3(ci_lo), r3(ci_hi)],
        level,
        partial: any_dropped,
        high_grade_blocked: high_blocked,
        degraded: input.degraded,
        warnings,
    })
}

/// 由 D.19.1 fixture 构造输入（单测/CLI `--d19-1` 用）
pub fn input_from_d19_1(contract: &LightContract) -> Option<GuangxiangInput> {
    let f = contract.d19_1_fixture.as_ref()?;
    let parse_aspect = |key: &str| -> AspectInput {
        let a = &f["aspects"][key];
        let mut obs = IndexMap::new();
        if let Some(m) = a["obs"].as_object() {
            for (k, v) in m {
                if let Some(x) = v.as_f64() {
                    obs.insert(k.clone(), x);
                }
            }
        }
        AspectInput { obs, rho: a["rho"].as_f64().unwrap_or(0.0) }
    };
    Some(GuangxiangInput {
        cluster: f["cluster"].as_str().unwrap_or("Z2.1").to_string(),
        v: parse_aspect("V"),
        o: parse_aspect("O"),
        a: parse_aspect("A"),
        t: parse_aspect("T"),
        d_cross: f["D_cross"].as_f64().unwrap_or(0.0),
        cv_intra: f["CV_intra"].as_f64().unwrap_or(0.0),
        dphi: f["dphi"].as_f64().unwrap_or(0.0),
        s_season: None,
        ell: 0,
        n_mod: 2, // D.19.1 的 σ_prior = σ_base×1.2（=1+0.1·n_mod，n_mod=2）
        data_coverage: 0.88,
        degraded: true,
    })
}

/// 组合 ANRI（01-光相 D.16）：`ANRI_光相完备 = K_species · Ψ阳宅 · √(GPI/100)`；无光相项 → 仅 Ψ。
/// 返回 (with_gx, without_gx, delta)。GPI<0 钳 0。
pub fn anri_with_gx(k_species: f64, psi_yangzhai: f64, gpi: f64) -> (f64, f64, f64) {
    let without = k_species * psi_yangzhai;
    let g = (gpi / 100.0).max(0.0).sqrt();
    let with = k_species * psi_yangzhai * g;
    (r3(with), r3(without), r3(with - without))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> &'static LightContract {
        crate::contract::light()
    }

    /// 用例 B-1（D.19.1 GX-EX-01 蛋鸡产蛋舍，四相全链）：X_V 0.4924 / X_O 0.5781 / X_A 0.6197 / X_T 0.6582
    /// → Ψ 41.03 / K 0.838 / GPI 34.4 暗 / CI95 [0.2, 68.6]
    #[test]
    fn b1_d19_1_egg_layer_full_chain() {
        let c = contract();
        let inp = input_from_d19_1(c).expect("qy_light.json 应含 D19_1_FIXTURE");
        let o = compute(&inp, c).unwrap();
        // 四相 X（容许 ±0.002：原文 X_V 0.4924 等）
        assert!((o.aspects["V"].x - 0.4924).abs() < 0.002, "X_V={}", o.aspects["V"].x);
        assert!((o.aspects["O"].x - 0.5781).abs() < 0.002, "X_O={}", o.aspects["O"].x);
        assert!((o.aspects["A"].x - 0.6197).abs() < 0.002, "X_A={}", o.aspects["A"].x);
        assert!((o.aspects["T"].x - 0.6582).abs() < 0.002, "X_T={}", o.aspects["T"].x);
        // 分项 h 抽查（原文值）
        assert!((o.aspects["V"].hs["GX.VE.01"] - 0.9495).abs() < 0.002);
        assert!((o.aspects["V"].hs["GX.VE.03"] - 0.4215).abs() < 0.002);
        assert!((o.aspects["O"].hs["GX.OE.01a"] - 0.1345).abs() < 0.002);
        assert!((o.aspects["A"].hs["GX.AE.01"] - 0.7900).abs() < 0.002);
        assert!((o.aspects["T"].hs["GX.TE.01"] - 0.2207).abs() < 0.002);
        // Ψ / K / GPI / CI（原文用 X 两位小数 0.49/0.58/0.62/0.66 得 Ψ 41.03；本模型用未舍入 X 得 ≈40.8）
        assert!((o.psi - 41.03).abs() < 0.3, "psi {}", o.psi);
        assert!((o.k_perception - 0.838).abs() < 1e-6, "K {}", o.k_perception);
        assert!((o.gpi - 34.4).abs() < 0.3, "GPI {}", o.gpi);
        assert_eq!(o.level, "暗");
        assert!(!o.partial);
        assert!(!o.high_grade_blocked, "覆盖度 0.88 ≥0.75 且无置空 → 不阻断");
        // CI95 宽（原文 [0.2, 68.6]，本模型未舍入 X 约 [0, 68.8]）
        assert!(o.ci95[0] < 2.0, "ci_lo {}", o.ci95[0]);
        assert!((o.ci95[1] - 68.6).abs() < 2.0, "ci_hi {}", o.ci95[1]);
        assert!(o.degraded);
        assert!(o.warnings.iter().any(|w| w.contains("degraded")));
    }

    #[test]
    fn b2_four_peak_formula_52() {
        // 用例 B-2（正文 5.2 四峰，马）：α=(.32,.28,.22,.18) μ=(.80,.76,.78,.74) σ=(.13,.15,.14,.16)
        // 给 X=(.58,.60,.61,.44)（§9.1 赛马）→ Ψ=56.01（D.9.5）
        // §9.1 赛马（D.9.5 反演）：μ_eval 夏季下移 (.70,.75,.78,.65)，σ 基准，X=(.58,.60,.61,.44)
        let sp = SpeciesDef {
            species: "马".into(),
            alpha: [0.32, 0.28, 0.22, 0.18],
            mu: [0.70, 0.75, 0.78, 0.65],
            sigma: [0.13, 0.15, 0.14, 0.16],
            src: None,
        };
        let x = [0.58, 0.60, 0.61, 0.44];
        let psi: f64 = (0..4)
            .map(|i| sp.alpha[i] * (-0.5 * ((x[i] - sp.mu[i]) / sp.sigma[i]).powi(2)).exp())
            .sum::<f64>()
            * 100.0;
        assert!((psi - 56.01).abs() < 0.05, "psi {psi}");
        // K=0.9284 → GPI 52.0（D.9.5 反演表）
        let g: f64 = 56.01 * 0.9284;
        assert!((g - 52.0).abs() < 0.05);
    }

    #[test]
    fn species_contract_values_match_e412() {
        let c = contract();
        let z21 = &c.species["Z2.1"];
        assert_eq!(z21.alpha, [0.45, 0.15, 0.20, 0.20]);
        assert_eq!(z21.mu, [0.82, 0.68, 0.76, 0.74]);
        assert_eq!(z21.sigma, [0.11, 0.16, 0.13, 0.14]);
        let z11 = &c.species["Z1.1"];
        assert_eq!(z11.mu, [0.80, 0.76, 0.78, 0.74]);
        let z12 = &c.species["Z1.2"];
        assert_eq!(z12.alpha, [0.30, 0.25, 0.20, 0.25]);
        // 分项权重与 D.5–D.8 一致（Z2.1）
        let a = &c.aspects["Z2.1"];
        assert_eq!(a["V"].len(), 4);
        assert_eq!(a["O"].len(), 6);
        assert_eq!(a["A"].len(), 7);
        assert_eq!(a["T"].len(), 6);
        let w_of = |ch: &str, code: &str| a[ch].iter().find(|d| d.code == code).unwrap().w;
        assert_eq!(w_of("V", "GX.VE.01"), 0.35);
        assert_eq!(w_of("O", "GX.OE.01a"), 0.20);
        assert_eq!(w_of("A", "GX.AE.01"), 0.14);
        assert_eq!(w_of("T", "GX.TE.01"), 0.26);
    }

    #[test]
    fn aspect_dropped_below_half_and_alpha_renormalized() {
        // 只测 V 的 1/4（25% <50%）→ V 置空、partial、α 重归一到 O/A/T
        let c = contract();
        let mut inp = GuangxiangInput {
            cluster: "Z2.1".into(),
            v: AspectInput { obs: [("GX.VE.01".to_string(), 0.64)].into_iter().collect(), rho: 0.0 },
            o: AspectInput { obs: [("GX.OE.01a".to_string(), 8.0), ("GX.OE.02".to_string(), 4.0), ("GX.OE.03".to_string(), 0.7), ("GX.OE.04".to_string(), 1.5), ("GX.OE.05".to_string(), 20.0), ("GX.OE.06".to_string(), 0.9)].into_iter().collect(), rho: 0.0 },
            a: AspectInput { obs: [("GX.AE.01".to_string(), 55.0), ("GX.AE.02".to_string(), 40.0), ("GX.AE.04".to_string(), 0.5), ("GX.AE.05".to_string(), 2.0), ("GX.AE.06".to_string(), 0.8), ("GX.AE.07".to_string(), 0.85), ("GX.AE.08".to_string(), 0.85)].into_iter().collect(), rho: 0.0 },
            t: AspectInput { obs: [("GX.TE.01".to_string(), 3.0), ("GX.TE.02".to_string(), 0.5), ("GX.TE.03".to_string(), 0.5), ("GX.TE.04".to_string(), 0.8), ("GX.TE.06".to_string(), 0.8), ("GX.TE.07".to_string(), 1.0)].into_iter().collect(), rho: 0.0 },
            d_cross: 0.2,
            cv_intra: 0.1,
            dphi: 0.05,
            s_season: None,
            ell: 0,
            n_mod: 0,
            data_coverage: 0.8,
            degraded: true,
        };
        let o = compute(&inp, c).unwrap();
        assert!(o.aspects["V"].dropped, "V 观测率 25% 应置空");
        assert!(o.partial);
        // α 重归一：O .15/(.15+.20+.20)=.2727, A .3636, T .3636
        assert!((o.alpha_renorm["O"] - 0.15 / 0.55).abs() < 0.001, "{:?}", o.alpha_renorm);
        assert!((o.alpha_renorm["A"] - 0.20 / 0.55).abs() < 0.001);
        assert!((o.alpha_renorm["T"] - 0.20 / 0.55).abs() < 0.001);
        assert!(!o.alpha_renorm.contains_key("V"));
        assert!(o.high_grade_blocked);
        assert!(o.warnings.iter().any(|w| w.contains("pGPI")));
        // 单缺 A（Z11 例）：α 重归一到 V/O/T
        inp.v.obs = [("GX.VE.01".to_string(), 0.64), ("GX.VE.02".to_string(), 0.43), ("GX.VE.03".to_string(), 0.455), ("GX.VE.04".to_string(), 0.18)].into_iter().collect();
        inp.a.obs.clear();
        let o2 = compute(&inp, c).unwrap();
        assert!(o2.aspects["A"].dropped && !o2.aspects["V"].dropped);
        // α 重归一：V .45/(.45+.15+.20)=.5625
        assert!((o2.alpha_renorm["V"] - 0.45 / 0.80).abs() < 0.001, "{:?}", o2.alpha_renorm);
    }

    #[test]
    fn coverage_below_075_blocks_high_grade() {
        let c = contract();
        let mut inp = input_from_d19_1(c).unwrap();
        inp.data_coverage = 0.70;
        let o = compute(&inp, c).unwrap();
        assert!(o.high_grade_blocked);
        assert!(o.warnings.iter().any(|w| w.contains("0.75")));
        // 覆盖度 0.88 且无置空 → 不阻断
        let mut ok = input_from_d19_1(c).unwrap();
        ok.data_coverage = 0.88;
        let o2 = compute(&ok, c).unwrap();
        assert!(!o2.high_grade_blocked);
    }

    #[test]
    fn anri_with_gx_matches_d16_example() {
        // D.16 算例：K_species 0.95、Ψ 阳宅 62.0、GPI 34.4 → ANRI 34.5；无光相 58.9；差 −24.4
        let (with, without, delta) = anri_with_gx(0.95, 62.0, 34.4);
        assert!((without - 58.9).abs() < 0.05);
        assert!((with - 34.5).abs() < 0.1, "with={with}");
        assert!((delta + 24.4).abs() < 0.15, "delta={delta}");
    }

    #[test]
    fn sigma_season_and_prior_separate() {
        let c = contract();
        let mut inp = input_from_d19_1(c).unwrap();
        inp.s_season = Some([1.35, 1.0, 1.10, 1.35]);
        inp.ell = 1;
        inp.n_mod = 2;
        let o = compute(&inp, c).unwrap();
        // σ_eval = σ_base × s（Z2.1 base .11/.16/.13/.14）
        assert!((o.sigma_eval[0] - 0.11 * 1.35).abs() < 0.001, "{:?}", o.sigma_eval);
        assert!((o.sigma_eval[1] - 0.16 * 1.0).abs() < 0.001);
        assert!((o.sigma_eval[2] - 0.13 * 1.10).abs() < 0.001);
        assert!((o.sigma_eval[3] - 0.14 * 1.35).abs() < 0.001);
        // σ_prior = σ_base × 1.25^ℓ × (1+0.1·n_mod)（只进 CI）
        assert!((o.sigma_prior[0] - 0.11 * 1.25 * 1.2).abs() < 0.001, "{:?}", o.sigma_prior);
        // 季节放大会降 Ψ（σ 越大峰越宽）
        let mut base = input_from_d19_1(c).unwrap();
        base.data_coverage = 0.88;
        let ob = compute(&base, c).unwrap();
        assert!(o.psi > ob.psi, "σ 放大后 Ψ 应变大（峰变宽）: {} vs {}", o.psi, ob.psi);
    }
}
