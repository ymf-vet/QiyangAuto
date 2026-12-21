//! 理论内核（纯函数，1:1 移植 `参考实现/theory.py`，D.9 + E.7.2）
//!
//! 全部无 I/O、不读时钟、不随机（B1）。常量来自内嵌契约 `qy_config.json`。
//! 移植注意：
//!   * `level` / `is_critical` 的 `EPS=1e-9` 边界必须保留（EX-06 NH3 r=0.6 → ▲2；EX-05 W2 DO r=-0.4 → ○0）。
//!   * `level` 只返回 0–3；`4` 是发布级（`issue_level`）的内部表示（3*），不是计算级。
//!   * `band_r` 区间内取较近边界的负带符号距离；等距取 `max`（照抄 Python，不"修正"）。

use crate::contract::{self, IssueRule};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Upper,
    Lower,
}

fn cfg() -> &'static contract::Config {
    contract::config()
}

fn eps() -> f64 {
    cfg().eps
}

// ---------------------------------------------------------------- D.9 基础

/// 露点温度（Magnus）：T_dp = B·g/(A−g)，g = ln(RH/100) + A·t/(B+t)
pub fn dew_point(t_c: f64, rh: f64) -> f64 {
    let (a, b) = (cfg().a_mag, cfg().b_mag);
    let g = (rh / 100.0).ln() + a * t_c / (b + t_c);
    b * g / (a - g)
}

/// 风速等效降温（负，风冷）：ΔT_wind = −κ_s·v^0.6
pub fn delta_t_wind(kappa_s: f64, v: f64) -> f64 {
    -kappa_s * v.powf(0.6)
}

/// 温湿综合指数微气候精化（D.9）：t_eq + 0.36·t_dp + 41.2 + ΔT_wind − ΔT_shade
pub fn m_hsi(t_eq: f64, t_dp: f64, d_t_wind: f64, d_t_shade: f64) -> f64 {
    t_eq + 0.36 * t_dp + 41.2 + d_t_wind - d_t_shade
}

/// 归一化偏离度（D.4.1）：上限型 (x−τ)/d_c；下限型 (τ−x)/d_c
pub fn ratio(x: f64, tau: f64, d_c: f64, side: Side) -> f64 {
    match side {
        Side::Upper => (x - tau) / d_c,
        Side::Lower => (tau - x) / d_c,
    }
}

/// B 型双侧：到最近边界的带符号距离 / 该侧 d_c；区间内为负；等距取较大 r
pub fn band_r(x: f64, lo: f64, hi: f64, dc_lo: f64, dc_hi: f64) -> f64 {
    if x < lo {
        return (lo - x) / dc_lo;
    }
    if x > hi {
        return (x - hi) / dc_hi;
    }
    let d_lo = x - lo;
    let d_hi = hi - x;
    if d_lo < d_hi {
        return -d_lo / dc_lo;
    }
    if d_hi < d_lo {
        return -d_hi / dc_hi;
    }
    (-d_lo / dc_lo).max(-d_hi / dc_hi)
}

/// 计算级（D.9 原样）：r≤−0.4→0；≤0→1；≤0.6→2；其余→3（带 EPS 边界）
pub fn level(r: f64) -> u8 {
    let e = eps();
    if r <= -0.4 + e {
        0
    } else if r <= 0.0 + e {
        1
    } else if r <= 0.6 + e {
        2
    } else {
        3
    }
}

/// 危急标记（D.9）：r > 1.0 + EPS。3* 是渲染层符号，不并入 level。
pub fn is_critical(r: f64) -> bool {
    r > 1.0 + eps()
}

/// 健康度 h = 10^(−max(0,r)²)
pub fn health(r: f64) -> f64 {
    10.0f64.powf(-(r.max(0.0)).powi(2))
}

/// 气阳综合偏离 S_QY = 1 − min_j h_j（D.4.1）。空输入视为编程错误（不静默给正常）。
pub fn s_qy(rs: &[f64]) -> f64 {
    assert!(!rs.is_empty(), "s_qy: 至少需要一个判据 r");
    let h_min = rs.iter().map(|&r| health(r)).fold(f64::INFINITY, f64::min);
    1.0 - h_min
}

/// 判据层分量 G（A1）：min(1, max(0, max r))。参考实现定义了但未调用；供 suggest.G 使用。
pub fn g_component(rs: &[f64]) -> f64 {
    let m = rs.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    m.clamp(0.0, 1.0)
}

/// 发布级（A3）：计算级 + 有据调整，封顶 4（=★3*），下限 0。
/// 规则不去重、不校 evidence——校验在 decide 层做。
pub fn issue_level(lc: u8, rules: &[IssueRule]) -> u8 {
    let mut li = lc as i32;
    for ru in rules {
        li += ru.delta;
    }
    li.clamp(0, 4) as u8
}

/// 群体级（D.4.3）：L_max；p_exp<10% → max(1, L_max−1)；p_exp=None 或 L_max=0 → L_max
pub fn group_level(levels: &[u8], p_exp: Option<f64>) -> u8 {
    let lmax = *levels.iter().max().expect("group_level: levels 非空");
    if lmax == 0 {
        return 0;
    }
    match p_exp {
        None => lmax,
        Some(p) => {
            let g = &cfg().group;
            if p >= g.p_exp_threshold {
                lmax
            } else {
                g.downgrade_min.max(lmax - 1)
            }
        }
    }
}

pub fn level_symbol(l: u8) -> &'static str {
    match l {
        0 => "○0",
        1 => "◐1",
        2 => "▲2",
        3 => "■3",
        4 => "★3*",
        _ => "?",
    }
}

pub fn level_name(l: u8) -> &'static str {
    match l {
        0 => "正常",
        1 => "关注",
        2 => "警戒",
        3 => "处置",
        4 => "危急",
        _ => "未知",
    }
}

// ---------------------------------------------------------------- E.7.2 生成引擎

/// 由管理温度上限生成 M-HSI 阈值（仅内温）：uct + 0.36·T_dp(uct,rh_ref) + 41.2
pub fn tau_from_uct(uct: f64, rh_ref: f64) -> f64 {
    uct + 0.36 * dew_point(uct, rh_ref) + 41.2
}

/// 先验生成（E.7.2）：返回 (μ, σ·1.25^ℓ, 'C' if ℓ≤1 else 'D')
pub fn gen_prior(mu_z: f64, sigma_z: f64, ell: u32) -> (f64, f64, char) {
    (mu_z, sigma_z * 1.25f64.powi(ell as i32), if ell <= 1 { 'C' } else { 'D' })
}

/// 正态—正态共轭更新（E.7.2）
pub fn bayes_update(mu0: f64, sig0: f64, xs: &[f64], sig_obs: f64) -> (f64, f64) {
    let n = xs.len() as f64;
    assert!(n > 0.0, "bayes_update: xs 非空");
    let xbar = xs.iter().sum::<f64>() / n;
    let prec = 1.0 / (sig0 * sig0) + n / (sig_obs * sig_obs);
    let mu = (mu0 / (sig0 * sig0) + n * xbar / (sig_obs * sig_obs)) / prec;
    (mu, prec.powf(-0.5))
}

/// 非离子氨比例（E.7.2 / J.6.3）：f = 1/(1+10^(pKa−pH))
pub fn nh3_fraction(t_w: f64, ph: f64) -> f64 {
    let pka = 0.09018 + 2729.92 / (t_w + 273.15);
    1.0 / (1.0 + 10f64.powf(pka - ph))
}

// ---------------------------------------------------------------- D.7.2 验证判据

/// 验证判据（D.7.2，判单据闭环 A4）：返回 "pass" / "partial" / "fail"
///
/// * pass    ：复测后各位置 level_issued ≤ 1
/// * partial ：等级至少降 1 级且位置级 ≤ 2 且无新 ≥2 级象
/// * fail    ：其余
///
/// 骨架说明：参考实现未实现「或 r_j ≤ 0」分支（差异清单 §6-T2）；此处保持与 Python 一致。
pub fn validation_outcome(
    before_levels: &[u8],
    after_levels: &[u8],
    after_group_max: u8,
    new_ge2: bool,
) -> &'static str {
    if after_levels.iter().all(|&l| l <= 1) {
        return "pass";
    }
    let lb = before_levels.iter().copied().max().unwrap_or(0);
    let la = after_levels.iter().copied().max().unwrap_or(0);
    let dropped = la < lb;
    if dropped && after_group_max <= 2 && !new_ge2 {
        "partial"
    } else {
        "fail"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(got: f64, want: f64, tol: f64) {
        assert!((got - want).abs() <= tol, "got={got} want={want} tol={tol}");
    }

    #[test]
    fn d9_core_26_checks() {
        approx(dew_point(13.8, 66.0), 7.55, 0.01);
        approx(delta_t_wind(1.8, 0.7), -1.45, 0.01);
        approx(m_hsi(13.8, dew_point(13.8, 66.0), delta_t_wind(1.8, 0.7), 0.0), 56.3, 0.1);
        approx(ratio(86.2, 72.0, 10.0, Side::Upper), 1.42, 1e-9);
        approx(ratio(2.4, 5.0, 2.0, Side::Lower), 1.30, 1e-9);
        approx(band_r(66.0, 50.0, 75.0, 20.0, 15.0), -0.60, 1e-9);
        approx(band_r(0.20, 0.1, 0.3, 0.5, 0.5), -0.20, 1e-9);
        approx(band_r(8.6, 7.5, 8.5, 0.5, 0.5), 0.20, 1e-9);
        assert_eq!(level(-0.41), 0);
        assert_eq!(level(-0.4), 0);
        assert_eq!(level(-0.39), 1);
        assert_eq!(level(0.0), 1);
        assert_eq!(level(0.6), 2);
        assert_eq!(level(1.42), 3);
        assert!(is_critical(1.42));
        assert!(!is_critical(0.84));
        approx(health(1.42), 0.0096, 0.0001);
        approx(s_qy(&[1.42, 1.01, 0.44]), 0.99, 0.005);
        approx(s_qy(&[0.51, 0.34, 0.12]), 0.45, 0.005);
        approx(s_qy(&[-1.57, -1.68, -1.77]), 0.00, 1e-9);
        approx(g_component(&[-0.5, 0.51, 0.3]), 0.51, 1e-9);
        assert_eq!(issue_level(3, &[IssueRule { rule_id: "t".into(), reason: "".into(), evidence: "".into(), delta: 1 }]), 4);
        assert_eq!(issue_level(4, &[IssueRule { rule_id: "t".into(), reason: "".into(), evidence: "".into(), delta: 1 }]), 4);
        assert_eq!(group_level(&[3, 3, 2], Some(1.0)), 3);
        assert_eq!(group_level(&[3, 3, 2], Some(0.05)), 2);
        assert_eq!(group_level(&[3, 3, 2], None), 3);
    }

    #[test]
    fn e72_generation_8_checks() {
        approx(tau_from_uct(25.0, 60.0), 72.2, 0.1);
        let (mu, sig, g) = gen_prior(25.0, 1.5, 1);
        assert_eq!(mu, 25.0);
        approx(sig, 1.88, 0.01);
        assert_eq!(g, 'C');
        let (_, _, g4) = gen_prior(25.0, 1.5, 4);
        assert_eq!(g4, 'D');
        let (mup, sigp) = bayes_update(25.0, 1.5, &[27.0; 6], 2.0);
        approx(mup, 26.5, 0.05);
        approx(sigp, 0.72, 0.02);
        approx(nh3_fraction(30.8, 8.6), 0.2524, 0.0005);
    }

    #[test]
    fn d72_validation_4_checks() {
        assert_eq!(validation_outcome(&[3, 3], &[0, 1], 1, false), "pass");
        assert_eq!(validation_outcome(&[3, 3], &[2, 2], 2, false), "partial");
        assert_eq!(validation_outcome(&[3, 3], &[2, 3], 3, false), "fail");
        assert_eq!(validation_outcome(&[3, 2], &[3, 2], 3, false), "fail");
    }

    #[test]
    fn eps_boundaries_and_band_edge() {
        // 危急阈值带 EPS：1.0 本身不是危急
        assert!(!is_critical(1.0));
        assert!(is_critical(1.0 + 1e-8));
        // 区间内恰在边界 → r = 0（负零已由 r4 规范）
        assert_eq!(crate::core::num::r4(band_r(70.0, 50.0, 70.0, 20.0, 15.0)), 0.0);
        // 全 0 群体级特判：不因 p_exp 低而抬高到 1
        assert_eq!(group_level(&[0, 0, 0], Some(0.0)), 0);
        // issue_level 下限保护
        assert_eq!(issue_level(1, &[IssueRule { rule_id: "x".into(), reason: "".into(), evidence: "".into(), delta: -3 }]), 0);
    }
}
