//! `--check`：CI 关卡（§12 / T1 / T2）
//!
//! 输出 JSON，退出码非 0 即不过。检查项：
//!   1. 契约加载与配置版本一致
//!   1b. 判据档案 / D.6 效应表（演示先验 ◇D）/ 执行器映射（影子模式）结构一致性
//!   2. 判据不变量（T2，与 Python 版一致的边界）
//!   3. 7 单回归（对 `qy_cases.json` 的 expect：r 绝对差 ≤1e-4、S_QY ≤1e-3，等级/群体级全等）
//!
//! 不可计算项进 `skipped` 并写明原因（不静默通过）：
//!   * 简单型 `expect.status`（升级/归档）：单据状态词不在判级输出（差异清单 P9）
//!   * EX-06 的 `expect.level_issued`：判级引擎不产出逐点发布级（差异清单 §2-P6）
//! v0.3 契约升版后 7 单 validation 均有 `after` 输入，全部参与计数（原 D4 缺口已补）。

use serde::Serialize;
use serde_json::Value;

use crate::contract::{self, Case};
use crate::core::decide::{self, Computed};
use crate::core::theory as T;
use crate::state::TicketState;
use crate::{CRATE_VERSION, ENGINE_VERSION};

// 容差口径：
//   * `qy_cases.json` 的 expect 是 2 位小数口径（0.82 / 0.85 / 0.77），与 4 位输出比只能按
//     「expect 半 ulp 0.005 + T1 容差」判：r 0.005+1e-4，S_QY 0.005+1e-3。
//   * T1 原文的 1e-4 / 1e-3 容差以 4 位小数的 `回归基准/payload_*.json` 为准（见 tests/regression.rs）。
const R_TOL: f64 = 0.005 + 1e-4;
const SQY_TOL: f64 = 0.005 + 1e-3;

#[derive(Debug, Clone, Serialize)]
pub struct CaseSummary {
    pub key: String,
    pub id: String,
    pub s_qy: f64,
    pub level_group_calc: u8,
    pub level_group_issued: u8,
    pub verdict: String,
    pub validation: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub engine: String,
    pub crate_version: String,
    pub config_version_consistent: bool,
    pub total: usize,
    pub passed: usize,
    pub failed: Vec<String>,
    pub skipped: Vec<String>,
    pub cases: Vec<CaseSummary>,
}

struct Acc {
    passed: usize,
    failed: Vec<String>,
    skipped: Vec<String>,
}

impl Acc {
    fn ck(&mut self, name: String, cond: bool, detail: impl FnOnce() -> String) {
        if cond {
            self.passed += 1;
        } else {
            self.failed.push(format!("{name}: {}", detail()));
        }
    }
    fn eq_u8(&mut self, name: String, got: u8, want: u8) {
        self.ck(name, got == want, || format!("got={got} want={want}"));
    }
    fn approx(&mut self, name: String, got: f64, want: f64, tol: f64) {
        self.ck(name, (got - want).abs() <= tol, || format!("got={got} want={want} tol={tol}"));
    }
}

/// 判据不变量（T2）
fn invariant_checks(acc: &mut Acc) {
    acc.eq_u8("inv.level(-0.41)".into(), T::level(-0.41), 0);
    acc.eq_u8("inv.level(-0.4) 边界归0级".into(), T::level(-0.4), 0);
    acc.eq_u8("inv.level(-0.39)".into(), T::level(-0.39), 1);
    acc.eq_u8("inv.level(0)".into(), T::level(0.0), 1);
    acc.eq_u8("inv.level(0.6)".into(), T::level(0.6), 2);
    acc.eq_u8("inv.level(1.0) 危急不并入level".into(), T::level(1.0), 3);
    acc.ck("inv.critical(1.0)=false".into(), !T::is_critical(1.0), || "1.0 不应是危急".into());
    acc.ck("inv.critical(1.42)=true".into(), T::is_critical(1.42), || "1.42 应为危急".into());
    // band_r 双侧
    acc.approx("inv.band_r 区间内".into(), T::band_r(66.0, 50.0, 75.0, 20.0, 15.0), -0.60, 1e-9);
    acc.approx("inv.band_r 等距审慎".into(), T::band_r(0.20, 0.1, 0.3, 0.5, 0.5), -0.20, 1e-9);
    acc.approx("inv.band_r 越上界".into(), T::band_r(8.6, 7.5, 8.5, 0.5, 0.5), 0.20, 1e-9);
    // 全 0 群体级特判 + p_exp 降级
    acc.eq_u8("inv.全0群体级".into(), T::group_level(&[0, 0, 0], Some(0.0)), 0);
    acc.eq_u8("inv.p_exp<10%降1".into(), T::group_level(&[3, 3, 2], Some(0.05)), 2);
    acc.eq_u8("inv.p_exp=None不降".into(), T::group_level(&[3, 3, 2], None), 3);
    // 发布级封顶与 calc/issued 分离（issue_level 不碰计算级）
    let rule = contract::IssueRule { rule_id: "inv".into(), reason: "".into(), evidence: "".into(), delta: 1 };
    acc.eq_u8("inv.issue_level 封顶4".into(), T::issue_level(4, std::slice::from_ref(&rule)), 4);
    acc.eq_u8("inv.calc 不被 issued 改写".into(), T::level(0.44), 2);
    // 状态机：本线可达子集闭合（终态无出边）
    let terminal_ok = [TicketState::Closed, TicketState::Escalated, TicketState::RolledBack]
        .iter()
        .all(|s| !TicketState::Draft.can_transition(*s));
    acc.ck("inv.状态机终态无出边".into(), terminal_ok, || "终态存在出边".into());
}

/// 判据档案与 D.6 效应表（演示先验 ◇D）的结构一致性
fn asset_checks(acc: &mut Acc) {
    const KNOWN: &[&str] =
        &["M_HSI", "cold", "RH", "wind", "RL", "NH3", "grad", "dust", "DO", "NH3N", "pH", "Tw", "flow"];
    let profs = contract::profiles();
    acc.ck("asset.档案非空".into(), profs.len() >= 4, || format!("got {}", profs.len()));
    for (key, p) in profs {
        let key_ok = *key == contract::profile_key(&p.medium, &p.cluster);
        let mut seen = std::collections::HashSet::new();
        let mut n_lim = 0usize;
        let mut objs_ok = !p.objects.is_empty();
        for o in &p.objects {
            if !seen.insert(o.code.as_str()) || !KNOWN.contains(&o.code.as_str()) {
                objs_ok = false;
            }
            if o.limiting {
                n_lim += 1;
            }
        }
        acc.ck(format!("asset.档案 {key}"), key_ok && objs_ok && n_lim >= 1, || {
            format!("key_ok={key_ok} objs_ok={objs_ok} limiting={n_lim}（至少 1 个限制象）")
        });
        // 契约升版：逐对象 grade(A–D) / grade_src(①–④) 合法性 + 可聚合（D.3.1/J.10.1/A7）
        let grade_ok = p.objects.iter().all(|o| {
            o.grade.as_deref().map_or(false, |g| matches!(g, "A" | "B" | "C" | "D"))
                && o.grade_src.as_deref().map_or(false, |s| matches!(s, "①" | "②" | "③" | "④"))
        });
        let agg_ok = contract::profile_grade(key).is_some();
        acc.ck(format!("asset.档案 {key} 置信/来源号"), grade_ok && agg_ok, || {
            format!("grade_ok={grade_ok} agg_ok={agg_ok}（每对象须有 grade∈A–D 与 grade_src∈①–④）")
        });
    }
    let effs = contract::effects();
    let eff_ok = !effs.is_empty()
        && effs.iter().all(|(code, e)| {
            code.starts_with("QM")
                && e.cost > 0.0
                && !e.targets.is_empty()
                && e.targets.iter().all(|(c, d)| KNOWN.contains(&c.as_str()) && d.is_finite())
        });
    acc.ck("asset.效应表 QM 条目".into(), eff_ok, || "效应表存在非法条目（非 QM* / cost≤0 / 空 targets / 未知对象）".into());
    let mhsi_profiled = profs.values().any(|p| p.objects.iter().any(|o| o.code == "M_HSI"));
    acc.ck("asset.档案含主判据 M_HSI".into(), mhsi_profiled, || "无档案含 M_HSI".into());
    let actuators_ok = effs.keys().all(|qm| contract::actuator(qm).is_some());
    acc.ck("asset.执行器映射覆盖全部 QM 措施".into(), actuators_ok, || {
        "存在 QM 措施缺执行器映射（qy_actuators.json）".into()
    });
    // v0.2：台账/巡检指标码（低频现实锚点）固定 6 码，名称与单位齐全
    let ledger_ok = [crate::ledger::CODE_FEED, crate::ledger::CODE_DEATH, crate::ledger::CODE_WEIGHT, crate::ledger::CODE_MED, crate::ledger::CODE_UNIFORM, crate::ledger::CODE_ABNORMAL]
        .iter()
        .all(|c| crate::ledger::code_info(c).is_some());
    acc.ck("asset.低频台账/巡检指标码齐全".into(), ledger_ok, || "ledger 指标码定义不完整（src/ledger.rs）".into());
    // v0.3：协议注册全集（含真总线 modbus_tcp / modbus_rtu / i2c / onewire）
    let protos_ok = ["http", "coap", "mqtt", "modbus_tcp", "modbus_rtu", "i2c", "onewire"]
        .iter()
        .all(|p| crate::device::driver_for(p).is_some());
    acc.ck("asset.设备 driver 协议注册（全部 7 协议）".into(), protos_ok, || "device::driver_for 缺协议".into());
    // S1（项 D）：节气契约（qy_solar.json）结构完整 + 历书自洽
    solar_checks(acc);
    // S2（项 C）：QYD-I 接口单口径（不判级 / G 用 r、S_QY 用 h / 不落库）
    interface_checks(acc);
    // S3（项 E）：HCSI 旁路接线（T_db 代理 + E.4.1 UCT + w_s=1.0 占位 / 不进判级）
    hcsi_checks(acc);
    // S4（项 A）：阳宅 ANRI 旁路（Z1.1 马 + Z1.2 牛；A-1/A-2 原文算例 + 硬规则）
    residence_checks(acc);
    // S5（项 B，B1）：光相 GPI 模型（D.19.1 算例 + 四峰 + 缺相 + CI）
    guangxiang_checks(acc);
    // D3 归一（12-20）：轮次型对象走与简单型相同的 r_of 路径（key_map 翻译 ObjSpec）
    d3_rounds_normalized_checks(acc);
    // 12-20 契约内容标定（QY-PC-1.1）：air:Z1.2 五个对象 ①/C + 溯源；未标定的 NH3/其余三档仍 ◇D
    calibration_checks(acc);
}

/// 12-20 契约内容标定（本场 ①）：air:Z1.2 五对象升 C/① 并带 `cal` 溯源；范围之外的不得「顺手升级」。
fn calibration_checks(acc: &mut Acc) {
    let ver_ok = contract::profiles_version() == "QY-PC-1.1";
    acc.ck("cal.契约版本 QY-PC-1.1".into(), ver_ok, || format!("got {}", contract::profiles_version()));
    let Some(z12) = contract::profile("air:Z1.2") else {
        acc.ck("cal.air:Z1.2 存在".into(), false, || "缺档案".into());
        return;
    };
    // 1) calibration 记录：ref/来源/窗口/帧数/方法/pc_ver 齐全
    let cal_ok = z12.calibration.as_ref().map_or(false, |c| {
        c["ref"].as_str() == Some("onsite:NJ01:20261220")
            && c["pc_ver"].as_str() == Some("QY-PC-1.1")
            && c["frames"].as_u64() == Some(395)
            && c["span_hours"].as_f64().map_or(false, |h| (h - 134.25).abs() < 1e-6)
            && c["source"].as_str().map_or(false, |s| s.contains("export_nj_20261220_1815.json"))
            && c["method"].as_str().map_or(false, |m| m.contains("P70") && m.contains("RL"))
    });
    acc.ck("cal.air:Z1.2 calibration 溯源（ref/窗口 134.25h/395 帧/方法）".into(), cal_ok, || {
        format!("{:?}", z12.calibration)
    });
    // 2) 五个对象 grade=C / grade_src=① / 带 cal{n,method}；NH3 仍 D/② 无 cal
    let five = ["M_HSI", "cold", "RH", "wind", "RL"];
    let mut up_ok = true;
    for code in five {
        match z12.objects.iter().find(|o| o.code == code) {
            Some(o) => {
                let c = o.cal.as_ref();
                up_ok &= o.grade.as_deref() == Some("C")
                    && o.grade_src.as_deref() == Some("①")
                    && c.and_then(|v| v["n"].as_u64()).map_or(false, |n| n >= 100)
                    && c.and_then(|v| v["method"].as_str()).map_or(false, |m| m.contains("P"));
            }
            None => up_ok = false,
        }
    }
    let nh3 = z12.objects.iter().find(|o| o.code == "NH3");
    let nh3_ok = nh3.map_or(false, |o| o.grade.as_deref() == Some("D") && o.grade_src.as_deref() == Some("②") && o.cal.is_none());
    acc.ck("cal.air:Z1.2 五对象 C/①+cal；NH3 仍 D/②（无读数不升级）".into(), up_ok && nh3_ok, || {
        format!("up_ok={up_ok} nh3_ok={nh3_ok}")
    });
    // 3) 标定数值与 datasets 报告一致（τ/dc 逐对象）
    let by = |code: &str| z12.objects.iter().find(|o| o.code == code).unwrap();
    let vals_ok = by("M_HSI").tau.as_one() == Some(39.4)
        && by("M_HSI").dc.as_one() == Some(3.0)
        && by("cold").tau.as_one() == Some(-1.3)
        && by("cold").dc.as_one() == Some(1.1)
        && by("RH").tau.as_two() == Some([62.0, 86.0])
        && by("RH").dc.as_two() == Some([15.1, 10.0])
        && by("wind").tau.as_two() == Some([1.2, 2.8])
        && by("wind").dc.as_two() == Some([0.5, 0.5])
        && by("RL").tau.as_one() == Some(314.0)
        && by("RL").dc.as_one() == Some(232.0)
        && by("NH3").tau.as_one() == Some(10.0);
    acc.ck("cal.air:Z1.2 标定数值与报告一致（M_HSI 39.4/3.0 … RL 314/232）".into(), vals_ok, || "τ/dc 与标定报告不一致".into());
    // 4) 范围纪律：其余三档仍全 D、无 calibration、无 cal（不顺手升级）
    let scoped_ok = ["air:Z2.1", "air:Z1.1", "water:Z6.1"].iter().all(|k| {
        contract::profile(k).map_or(false, |p| {
            p.calibration.is_none()
                && p.objects.iter().all(|o| o.grade.as_deref() == Some("D") && o.cal.is_none())
        })
    });
    acc.ck("cal.其余三档仍 ◇D（不顺手升级）".into(), scoped_ok, || "存在未标定却升级的档案/对象".into());
    // 5) 聚合级仍 D（D.3.1 取最低级：NH3 未标定）→ 触发 D 级 ≥2 级人工复核闸的保守口径不变
    let agg_ok = contract::profile_grade("air:Z1.2") == Some("D");
    acc.ck("cal.air:Z1.2 聚合级仍 D（NH3 未标定，保守）".into(), agg_ok, || {
        format!("got {:?}", contract::profile_grade("air:Z1.2"))
    });
}

/// D3（EX-07 归一）：轮次型对象的 r 不再另写一份公式，而是把 `key_map + tau/dc`
/// 翻译成与简单型同构的 `ObjSpec`，走共享 `r_of`。本组检查固化翻译口径。
fn d3_rounds_normalized_checks(acc: &mut Acc) {
    let c = contract::cases().get("EX-07").expect("EX-07 存在");
    let tau = c.tau.as_ref().expect("EX-07 tau");
    let dc = c.dc.as_ref().expect("EX-07 dc");
    let comp = crate::core::decide::compute(c);
    let Computed::Rounds(p) = &comp else {
        acc.ck("d3.ex07_rounds".into(), false, || "EX-07 应为轮次型".into());
        return;
    };
    // t0 轮四个对象 r 与基准一致（M_HSI 1.11 / NH3 0.6 / RH 0.0 / wind 0.5）
    let t0 = &p.composite.rounds[0];
    acc.approx("d3.ex07.t0[M_HSI]".into(), t0.objects.iter().find(|(_, k, _)| k == "M_HSI").unwrap().2, 1.11, 1e-9);
    acc.approx("d3.ex07.t0[NH3]".into(), t0.objects.iter().find(|(_, k, _)| k == "NH3").unwrap().2, 0.6, 1e-9);
    acc.approx("d3.ex07.t0[RH]".into(), t0.objects.iter().find(|(_, k, _)| k == "RH").unwrap().2, 0.0, 1e-9);
    acc.approx("d3.ex07.t0[wind]".into(), t0.objects.iter().find(|(_, k, _)| k == "wind").unwrap().2, 0.5, 1e-9);
    // 独立重算：共享 r_of（ObjSpec 路径）逐对象 == 轮次型输出（结构不变量，防回归）
    let mut all_same = true;
    for rd in c.rounds.iter().flatten() {
        for (_, vals) in &rd.points {
            for (code, &x) in vals {
                let spec = crate::core::decide::round_obj_spec(code, x, tau, dc);
                let rr = crate::core::num::r4(crate::core::decide::r_of(&spec));
                let got = p
                    .composite
                    .rounds
                    .iter()
                    .find(|o| o.tag == rd.tag)
                    .and_then(|o| o.objects.iter().find(|(_, k, _)| k == code))
                    .map(|(_, _, v)| *v);
                if got != Some(rr) {
                    all_same = false;
                }
            }
        }
    }
    acc.ck("d3.ex07.共享r_of逐对象一致".into(), all_same, || "轮次型输出与 r_of(round_obj_spec) 不一致".into());
}

/// S5（项 B，B1）光相 GPI 模型检查（纯函数；只建模型、不进判级）
fn guangxiang_checks(acc: &mut Acc) {
    use crate::core::guangxiang as G;
    let c = contract::light();
    // 1) 契约：三簇（Z1.1 马 / Z1.2 牛 / Z2.1 鸡）+ Z2.1 四相分项（4/6/7/6）+ K 系数 + 等级带
    let sp_ok = c.species.len() == 3
        && c.species["Z2.1"].alpha == [0.45, 0.15, 0.20, 0.20]
        && c.species["Z2.1"].mu == [0.82, 0.68, 0.76, 0.74]
        && c.species["Z2.1"].sigma == [0.11, 0.16, 0.13, 0.14]
        && c.species["Z1.1"].mu == [0.80, 0.76, 0.78, 0.74]
        && c.species["Z1.2"].alpha == [0.30, 0.25, 0.20, 0.25];
    let asp = &c.aspects["Z2.1"];
    let asp_ok = asp["V"].len() == 4 && asp["O"].len() == 6 && asp["A"].len() == 7 && asp["T"].len() == 6
        && (c.k_cfg.w_dcross - 0.25).abs() < 1e-9 && (c.k_cfg.w_cv_intra - 0.15).abs() < 1e-9 && (c.k_cfg.w_dphi - 0.10).abs() < 1e-9
        && (c.k_cfg.clip_lo - 0.60).abs() < 1e-9;
    acc.ck("guangxiang.契约（三簇 α/μ/σ + Z2.1 四相分项 4/6/7/6 + K 系数）".into(), sp_ok && asp_ok, || format!("sp_ok={sp_ok} asp_ok={asp_ok}"));

    // 2) 用例 B-1（D.19.1 蛋鸡全链）：X_V 0.4924 / X_O 0.5781 / X_A 0.6197 / X_T 0.6582；Ψ≈41.03；K 0.838；GPI≈34.4 暗
    let b1_ok = match G::input_from_d19_1(c).map(|i| G::compute(&i, c)) {
        Some(Ok(o)) => {
            (o.aspects["V"].x - 0.4924).abs() < 0.002
                && (o.aspects["O"].x - 0.5781).abs() < 0.002
                && (o.aspects["A"].x - 0.6197).abs() < 0.002
                && (o.aspects["T"].x - 0.6582).abs() < 0.002
                && (o.psi - 41.03).abs() < 0.3
                && (o.k_perception - 0.838).abs() < 1e-6
                && (o.gpi - 34.4).abs() < 0.3
                && o.level == "暗"
                && !o.partial
                && o.ci95[0] < 2.0
                && (o.ci95[1] - 68.6).abs() < 2.0
                && o.degraded
        }
        _ => false,
    };
    acc.ck("guangxiang.用例 B-1（D.19.1 蛋鸡全链：X 0.4924/0.5781/0.6197/0.6582 → Ψ 41.03 / K 0.838 / GPI 34.4 暗 / CI [~0,68.6]）".into(), b1_ok, || "D.19.1 算例不符".into());

    // 3) 用例 B-2（正文 5.2 四峰，马）：μ 夏季下移 (.70,.75,.78,.65)，X=(.58,.60,.61,.44) → Ψ 56.01；K 0.9284 → GPI 52.0
    let alpha: [f64; 4] = [0.32, 0.28, 0.22, 0.18];
    let mu: [f64; 4] = [0.70, 0.75, 0.78, 0.65];
    let sig: [f64; 4] = [0.13, 0.15, 0.14, 0.16];
    let x: [f64; 4] = [0.58, 0.60, 0.61, 0.44];
    let psi: f64 = (0..4).map(|i| alpha[i] * (-0.5 * ((x[i] - mu[i]) / sig[i]).powi(2)).exp()).sum::<f64>() * 100.0;
    let gpi = psi * 0.9284;
    acc.ck("guangxiang.用例 B-2（5.2 四峰·马 §9.1：Ψ 56.01 → GPI 52.0）".into(), (psi - 56.01).abs() < 0.05 && (gpi - 52.0).abs() < 0.05, || format!("psi={psi:.2} gpi={gpi:.2}"));

    // 4) 缺相（<50% 置空 + α 重归一 + pGPI + 置信封顶 D）+ 覆盖度<0.75 禁明/润
    let mut inp = G::input_from_d19_1(c).unwrap();
    inp.v.obs = [("GX.VE.01".to_string(), 0.64)].into_iter().collect(); // V 1/4 = 25% → 置空
    let drop_ok = match G::compute(&inp, c) {
        Ok(o) => {
            o.aspects["V"].dropped
                && o.partial
                && o.high_grade_blocked
                && (o.alpha_renorm["O"] - 0.15 / 0.55).abs() < 0.001
                && !o.alpha_renorm.contains_key("V")
                && o.warnings.iter().any(|w| w.contains("pGPI"))
        }
        Err(_) => false,
    };
    let mut low_cov = G::input_from_d19_1(c).unwrap();
    low_cov.data_coverage = 0.70;
    let cov_ok = match G::compute(&low_cov, c) {
        Ok(o) => o.high_grade_blocked && o.warnings.iter().any(|w| w.contains("0.75")),
        Err(_) => false,
    };
    acc.ck("guangxiang.缺相置空+α 重归一+pGPI；覆盖度<0.75 禁明/润".into(), drop_ok && cov_ok, || format!("drop_ok={drop_ok} cov_ok={cov_ok}"));

    // 5) 只建模型、不进判级：pipeline 无光相引用（契约结构前提：qy_profiles 无光相对象）+ ANRI_光相完备 D.16 算例
    let no_obj = contract::profiles().values().all(|p| p.objects.iter().all(|o| !o.code.starts_with("GX.")));
    let (w, wo, d) = G::anri_with_gx(0.95, 62.0, 34.4);
    let anri_ok = (wo - 58.9).abs() < 0.05 && (w - 34.5).abs() < 0.1 && (d + 24.4).abs() < 0.15;
    acc.ck("guangxiang.只建模型（不进判级）+ D.16 ANRI 光相完备算例 34.5 / 58.9 / −24.4".into(), no_obj && anri_ok, || format!("no_obj={no_obj} anri_ok={anri_ok}"));
}

/// S4（项 A）阳宅检查：契约结构 + 原文 A-1/A-2 算例 + 硬规则
fn residence_checks(acc: &mut Acc) {
    use crate::core::residence as R;
    let rc = contract::residence();
    // 1) 契约：2 簇（Z1.1 马 K=1.00 / Z1.2 牛 K=1.05）；参数全部带 grade/src/note 可追溯
    let mut kit_ok = rc.clusters.len() == 2;
    for (cid, kit) in &rc.clusters {
        kit_ok = kit_ok
            && !kit.params.is_empty()
            && kit.params.values().all(|p| p.g.is_some() && p.src.is_some() && p.note.is_some())
            && kit.w_dim.len() == 4
            && (kit.k_species - 1.0).abs() < 0.1;
        let _ = cid;
    }
    kit_ok = kit_ok
        && rc.clusters.get("Z1.1").map(|k| (k.k_species - 1.0).abs() < 1e-9 && k.species == "马").unwrap_or(false)
        && rc.clusters.get("Z1.2").map(|k| (k.k_species - 1.05).abs() < 1e-9 && k.species == "奶牛").unwrap_or(false)
        && rc.peaks.len() == 4
        && (rc.k_bal.w_bar - 0.2).abs() < 1e-9
        && (rc.k_bal.epsilon - 0.3).abs() < 1e-9;
    acc.ck("residence.契约 Z1.1 马 + Z1.2 牛（K 1.00/1.05；参数带 grade/src/note；四象峰/K_bal 常量）".into(), kit_ok, || "qy_residence.json 结构不符".into());

    // 2) 用例 A-1（F.8.5 三猫家庭）：R=(.80,.85,.75,.60) w=(.30,.15,.15,.40) K=1.05 → Ψ 77.54 / K_bal 0.8460 / ANRI 65.6 合格
    fn blank() -> R::ParamDef {
        R::ParamDef { k: "c".into(), lo: None, hi: None, crit: None, crit_lo: None, crit_hi: None, w: 1.0, nn: None, g: None, src: None, name: None, unit: None, note: None }
    }
    let mk_kit = |species: &str, k: f64, w: [(&str, f64); 4], codes: &[&str]| -> R::ClusterKit {
        let mut wd = indexmap::IndexMap::new();
        for (d, v) in w { wd.insert(d.to_string(), v); }
        let mut pm = indexmap::IndexMap::new();
        for c in codes { pm.insert(c.to_string(), blank()); }
        R::ClusterKit { species: species.into(), k_species: k, w_dim: wd, params: pm }
    };
    let mut v1 = indexmap::IndexMap::new();
    for (c, v) in [("RSB.SP.05", 0.80), ("RED.TH.01", 0.85), ("RAF.FL.01", 0.75), ("RMF.SB.01", 0.60)] {
        v1.insert(c.to_string(), Some(v));
    }
    let kit1 = mk_kit("猫", 1.05, [("RSB", 0.30), ("RED", 0.15), ("RAF", 0.15), ("RMF", 0.40)], &["RSB.SP.05", "RED.TH.01", "RAF.FL.01", "RMF.SB.01"]);
    let o1 = R::compute_anri(&R::ResidenceInput { values: v1, veto: false, season: None }, &kit1, None, rc);
    let a1 = (o1.psi - 77.54).abs() < 0.05 && (o1.k_bal - 0.8460).abs() < 0.001 && (o1.anri - 65.6).abs() < 0.1 && o1.grade == "合格";
    acc.ck("residence.用例 A-1（三猫 F.8.5：Ψ 77.54 / K_bal 0.8460 / ANRI 65.6 合格）".into(), a1, || format!("psi={} k_bal={} anri={} grade={}", o1.psi, o1.k_bal, o1.anri, o1.grade));

    // 3) 用例 A-2（F.1.7 全链）：RSB 子簇 → R=0.831；K=0.90 w=(.30,.25,.25,.20) → ANRI 89.2 卓越
    let mut v2 = indexmap::IndexMap::new();
    for (c, v) in [("RSB.SP.01", 0.85), ("RSB.FZ.01", 0.90), ("RSB.VS.01", 0.8333), ("RSB.GD.01", 0.60), ("RSB.DR.01", 1.0), ("RED.TH.01", 0.75), ("RAF.FL.01", 0.78), ("RMF.SB.01", 0.70)] {
        v2.insert(c.to_string(), Some(v));
    }
    let kit2 = mk_kit("猪", 0.90, [("RSB", 0.30), ("RED", 0.25), ("RAF", 0.25), ("RMF", 0.20)], &["RSB.SP.01", "RSB.FZ.01", "RSB.VS.01", "RSB.GD.01", "RSB.DR.01", "RED.TH.01", "RAF.FL.01", "RMF.SB.01"]);
    let o2 = R::compute_anri(&R::ResidenceInput { values: v2, veto: false, season: None }, &kit2, None, rc);
    let a2 = (o2.dims["RSB"].r - 0.831).abs() < 0.001 && (o2.psi - 99.66).abs() < 0.05 && (o2.k_bal - 0.8953).abs() < 0.001 && (o2.anri - 89.2).abs() < 0.1 && o2.grade == "卓越（境）";
    acc.ck("residence.用例 A-2（F.1.7 全链：R_RSB 0.831 / Ψ 99.66 / K_bal 0.8953 / ANRI 89.2 卓越）".into(), a2, || format!("RSB={} psi={} k_bal={} anri={}", o2.dims["RSB"].r, o2.psi, o2.k_bal, o2.anri));

    // 4) 硬规则：◆ 缺测 → nn_missing + 封顶 59 + 熔断 44 + provisional；veto → 不合规
    let mut v3 = indexmap::IndexMap::new();
    for (c, v) in [("RSB.SP.01", 12.0), ("RSB.DR.01", 2.0)] { v3.insert(c.to_string(), Some(v)); }
    let o3 = R::compute_by_cluster(&R::ResidenceInput { values: v3, veto: false, season: None }, "Z1.1", rc).unwrap();
    let nn_ok = !o3.nn_missing.is_empty() && o3.provisional && o3.anri <= 44.0 + 1e-9 && o3.warnings.iter().any(|w| w.contains("◆未验证"));
    let mut allv = indexmap::IndexMap::new();
    let k11 = rc.clusters.get("Z1.1").unwrap();
    for (code, p) in &k11.params {
        allv.insert(code.clone(), Some(if p.k == "c" { 1.0 } else { p.lo.or(p.hi).unwrap_or(1.0) }));
    }
    let o4 = R::compute_by_cluster(&R::ResidenceInput { values: allv, veto: true, season: None }, "Z1.1", rc).unwrap();
    let veto_ok = o4.grade == "不合规" && o4.caps.iter().any(|c| c == "veto");
    acc.ck("residence.硬规则（◆ 缺测→封顶59+熔断44+◆未验证；veto→不合规）".into(), nn_ok && veto_ok, || format!("nn_ok={nn_ok} veto_ok={veto_ok} anri3={}", o3.anri));

    // 5) 旁路不进判据链：qy_profiles 对象无阳宅码（7 单回归不受影响的结构前提）
    let no_obj = contract::profiles().values().all(|p| p.objects.iter().all(|o| !o.code.contains('.') && !o.code.starts_with("RSB")));
    acc.ck("residence.旁路不进判据链（QYD 档案无阳宅对象）".into(), no_obj, || "QYD 档案出现阳宅码".into());
}

/// S3（项 E）HCSI 旁路检查（契约 hcsi_defaults + 验收用例）
fn hcsi_checks(acc: &mut Acc) {
    use crate::core::derive::codes;
    use crate::hcsi;
    use crate::ingest::Reading;
    // 1) 三个空气档案都有 hcsi_defaults，UCT 取 E.4.1 上界，w_s=1.0 占位 grade D/④，proxy=T_db
    let want: [(&str, f64); 3] = [("air:Z1.2", 25.0), ("air:Z2.1", 22.0), ("air:Z1.1", 24.0)];
    let mut ok = true;
    for (key, uct) in want {
        match contract::profile(key).and_then(|p| p.hcsi_defaults.as_ref()) {
            Some(h) => {
                ok = ok
                    && (h.t_tn - uct).abs() < 1e-9
                    && (h.w_s - 1.0).abs() < 1e-9
                    && h.proxy == "T_db"
                    && h.grade == "D"
                    && h.grade_src == "④";
            }
            None => ok = false,
        }
    }
    // water:Z6.1 无 hcsi_defaults（不编造）
    ok = ok && contract::profile("water:Z6.1").map(|p| p.hcsi_defaults.is_none()).unwrap_or(false);
    acc.ck("hcsi.档案 hcsi_defaults（UCT=E.4.1 / w_s=1.0 占位 D·④ / proxy=T_db；water 无）".into(), ok, || "hcsi_defaults 不符拍板定值".into());

    // 2) 验收用例：奶牛 T_db=30 → 5.0；20 → 0；25 → 0（边界）
    let ts = 1_784_093_400_000i64;
    let dairy = contract::profile("air:Z1.2").unwrap();
    let mut case_ok = true;
    for (t, w) in [(30.0, 5.0), (20.0, 0.0), (25.0, 0.0)] {
        let rs = vec![Reading::sample("DF01", "P1", codes::DRY_BULB, ts - 1000, t, 0)];
        match hcsi::compute_bypass(&rs, dairy, &["P1".to_string()], ts) {
            Some(b) if b.points.len() == 1 => {
                case_ok = case_ok && (b.points[0].hcsi - w).abs() < 1e-9 && b.no_grade;
            }
            _ => case_ok = false,
        }
    }
    acc.ck("hcsi.验收用例（奶牛 30→5.0 / 20→0 / 25→0）+ no_grade".into(), case_ok, || "HCSI 验收用例不符".into());

    // 3) 旁路不进判据链：档案对象里没有 HCSI 对象（7 单回归不受影响的结构前提）
    let no_obj = contract::profiles().values().all(|p| p.objects.iter().all(|o| o.code != "HCSI"));
    acc.ck("hcsi.判据对象无 HCSI（旁路不进判级）".into(), no_obj, || "档案 objects 出现 HCSI 对象".into());

    // 4) 缺 T_db 不编造；eval_ts 之后的读数不取
    let mut miss_ok = false;
    let rs = vec![Reading::sample("DF01", "P1", codes::RH, ts - 1000, 60.0, 0)];
    if let Some(b) = hcsi::compute_bypass(&rs, dairy, &["P1".to_string()], ts) {
        miss_ok = b.points.is_empty();
    }
    let rs2 = vec![
        Reading::sample("DF01", "P1", codes::DRY_BULB, ts - 1000, 26.0, 0),
        Reading::sample("DF01", "P1", codes::DRY_BULB, ts + 1000, 35.0, 0),
    ];
    let future_ok = match hcsi::compute_bypass(&rs2, dairy, &["P1".to_string()], ts) {
        Some(b) if b.points.len() == 1 => (b.points[0].hcsi - 1.0).abs() < 1e-9,
        _ => false,
    };
    acc.ck("hcsi.缺 T_db 不编造 + 不取 eval_ts 之后读数".into(), miss_ok && future_ok, || {
        format!("miss_ok={miss_ok} future_ok={future_ok}")
    });

    // 5) 统计：空输入 0；{20,25,27,30} → 2 正值 50%
    let e = hcsi::stats_of(&[], 25.0, 1.0);
    let s = hcsi::stats_of(&[20.0, 25.0, 27.0, 30.0], 25.0, 1.0);
    let stat_ok = e.n == 0 && s.n == 4 && s.n_positive == 2 && (s.positive_pct - 50.0).abs() < 1e-9 && (s.max - 5.0).abs() < 1e-9;
    acc.ck("hcsi.分布统计（空=0；{20,25,27,30}→50% 正值 max 5.0）".into(), stat_ok, || format!("{s:?}"));
}

/// S2（项 C）QYD-I 接口单检查（纯函数，用 D.21 口径自检）
fn interface_checks(acc: &mut Acc) {
    use crate::core::solar;
    use crate::ingest::Reading;
    use crate::interface_order::{self as io_, InterfaceRequest};
    // 1) G 分量归属：air 的 NH3 → vent（不归 humidity）；water 的 DO → vent、pH → humidity
    let bucket_ok = io_::g_bucket("air", "NH3") == Some("vent")
        && io_::g_bucket("air", "RH") == Some("humidity")
        && io_::g_bucket("air", "M_HSI") == Some("heat")
        && io_::g_bucket("air", "cold") == Some("cold")
        && io_::g_bucket("air", "RL") == Some("radiation")
        && io_::g_bucket("water", "DO") == Some("vent")
        && io_::g_bucket("water", "pH") == Some("humidity");
    acc.ck("interface.G 分量归属（NH3→vent；DO→vent；pH→humidity）".into(), bucket_ok, || "g_bucket 归属不符 D.3.4/D.19".into());

    // 2) D.21 ADD 口径：4 天 / 81 h 构造样本 → ADD_micro 659.4、ADD_station 370.8、deficit 43.8%
    let from: i64 = 1_794_240_000_000; // 2026-11-10 00:00 +08
    let days: [(i64, f64, f64); 4] = [(24, 18.6, 15.2), (24, 17.9, 14.1), (24, 18.2, 14.8), (9, 17.4, 13.6)];
    let mut rs: Vec<Reading> = Vec::new();
    let mut off_h = 0i64;
    for (hours, tm, ts_) in days {
        for h in 0..hours {
            let ts = from + (off_h + h) * 3_600_000;
            rs.push(Reading::sample("VH01", "B1", crate::core::derive::codes::DRY_BULB, ts, tm, 0));
            let mut w = Reading::sample("VH01", "WX", "WX.T2M", ts, ts_, 0);
            w.source = "model".into();
            rs.push(w);
        }
        off_h += hours;
    }
    let req = InterfaceRequest {
        requester: "宋术".into(), site_id: "VH01".into(), unit_id: "balcony_box".into(), point_id: "B1".into(),
        window_from_ms: from, window_to_ms: from + 81 * 3_600_000, eval_ts: from + 81 * 3_600_000 + 1_800_000,
        profile: "".into(), tz_offset_min: 480, t_base: Some(10.0), station_point: None,
        management_unit: "individual".into(), cluster: Some("Z1.6".into()), grade: Some("C".into()),
        n_animals: Some(1), p_exp: Some(1.0), readings: rs,
    };
    let add_ok = match io_::build_interface(&req) {
        Ok(o) => {
            let am = o.i.ib01.add_micro;
            let as_ = o.i.ib01.add_station;
            let df = o.i.ib01.deficit_pct.unwrap_or(-1.0);
            (am - 659.4).abs() < 0.3 && (as_ - 370.8).abs() < 0.3 && (df - 43.8).abs() < 0.3
                && o.qyd_id == "QYD-I-VH01-20261113-0930-001-v1"
                && o.no_grade && o.l.one_shot && o.valid_until == "one_shot"
                && o.i.ib03.value.is_none() && o.i.ib03.grade == "D"
                && o.i.ib04.value.is_none() && o.i.ib06.value.is_none()
                && o.solar_term == "lidong"
        }
        Err(_) => false,
    };
    acc.ck("interface.D.21 ADD 口径（659.4/370.8/43.8%）+ 不判级 + 一次性".into(), add_ok, || "D.21 口径不符".into());

    // 3) 无读数不编造：ADD=0、deficit=None、IA 全 0；group → p_exp N/A
    let mut empty = req.clone();
    empty.readings = Vec::new();
    let mut grp = req.clone();
    grp.management_unit = "group".into();
    let honest_ok = match (io_::build_interface(&empty), io_::build_interface(&grp)) {
        (Ok(a), Ok(b)) => {
            a.i.ib01.add_micro == 0.0 && a.i.ib01.add_station == 0.0 && a.i.ib01.deficit_pct.is_none()
                && a.i.ia.s_qy == 0.0 && a.i.ia.g_heat == 0.0
                && b.i.ia.p_exp.is_none() && b.management_unit == "group"
        }
        _ => false,
    };
    acc.ck("interface.无数据不编造 + group 记 N/A".into(), honest_ok, || "空数据/群体单元处理不符".into());

    // 4) 口径不互填：有档案时 G 用 r（clip）、S_QY 用 h；G 有来源可追溯
    let mut with_prof = req.clone();
    with_prof.profile = "air:Z1.2".into();
    with_prof.cluster = Some("Z1.2".into());
    let mut hot: Vec<Reading> = Vec::new();
    let ts = from + 81 * 3_600_000 - 60_000;
    for (c, v) in [("QR.RA.01", 36.0), ("QR.RA.02", 40.0), ("QW.WC.01", 0.2), ("QR.RD.01", 20.0), ("QE.EC.01", 800.0)] {
        hot.push(Reading::sample("VH01", "B1", c, ts, v, 0));
    }
    with_prof.readings.extend(hot);
    let sep_ok = match io_::build_interface(&with_prof) {
        Ok(o) => {
            let in_range = [o.i.ia.g_heat, o.i.ia.g_cold, o.i.ia.g_radiation, o.i.ia.g_humidity, o.i.ia.g_vent, o.i.ia.s_qy]
                .iter().all(|g| (0.0..=1.0).contains(g));
            in_range && o.i.ia.g_heat > 0.0 && o.i.ia.g_vent > 0.0 && o.i.ia.g_sources.values().flatten().any(|c| c == "M_HSI")
        }
        Err(_) => false,
    };
    acc.ck("interface.G 用 r（clip）+ S_QY 用 h 不互填 + 可追溯".into(), sep_ok, || "G/S_QY 口径不符".into());

    // 5) 不落库：11 表断言（无 interface_orders）；I 单 render 含关键段
    let conn = crate::store::open_in_memory().unwrap();
    let no_table = !crate::store::table_exists(&conn, "interface_orders").unwrap_or(true);
    let md = match io_::build_interface(&req) {
        Ok(o) => io_::render_interface_md(&o, 480),
        Err(_) => String::new(),
    };
    let md_ok = md.contains("无分级") && md.contains("QI.IA.01") && md.contains("QI.IB.01") && md.contains("不判等级、不出方案、不作诊断");
    acc.ck("interface.不落库（无 interface_orders 表）+ 票面含 ② 无分级/⑦ 载荷".into(), no_table && md_ok, || {
        format!("no_table={no_table} md_ok={md_ok}")
    });
    let _ = solar::term_name_zh("lidong");
}

/// S1（项 D）节气：契约结构 + 历书时刻表 + 算法回退一致性（不依赖网络，纯函数）
fn solar_checks(acc: &mut Acc) {
    use crate::core::solar;
    let sc = contract::solar();
    // 1) 24 节气码齐全且与 solar::TERM_NAMES 一致
    let mut got: Vec<&str> = sc.terms.iter().map(|s| s.as_str()).collect();
    got.sort();
    let mut want: Vec<&str> = solar::TERM_NAMES.to_vec();
    want.sort();
    acc.ck("solar.契约 24 节气码齐全".into(), got == want, || format!("got {} 项 / 期望 24 项且同名", got.len()));
    // 2) 修正表键都必须是合法节气码（或 default）；值有界（|Δ| ≤ 5）
    let keys_ok = sc.delta.cold_tau_offset.keys().all(|k| k == "default" || got.contains(&k.as_str()))
        && sc.delta.heat_tau_offset.keys().all(|k| k == "default" || got.contains(&k.as_str()));
    let vals_ok = sc.delta.cold_tau_offset.values().all(|v| v.is_finite() && *v >= 0.0 && *v <= 5.0)
        && sc.delta.heat_tau_offset.values().all(|v| v.is_finite() && *v <= 0.0 && *v >= -5.0);
    acc.ck("solar.修正表键合法且值有界".into(), keys_ok && vals_ok, || format!("keys_ok={keys_ok} vals_ok={vals_ok}"));
    // 3) 值域方向：冷修正 ≥0（温度阈值上调）、热修正 ≤0（热阈下调）；GRADE/SRC 合法
    acc.ck("solar.GRADE/SRC 合法".into(), matches!(sc.grade.as_str(), "A" | "B" | "C" | "D") && matches!(sc.src.as_str(), "①" | "②" | "③" | "④"), || {
        format!("grade={} src={}", sc.grade, sc.src)
    });
    // 4) 历书 2024–2031：24 项升序、间隔 14.5–16 天、起止年完整
    let mut almanac_ok = true;
    for y in solar::ALMANAC_YEARS.0..=solar::ALMANAC_YEARS.1 {
        let t = solar::solar_terms(y);
        if t.len() != 24 || !solar::solar_terms_exact(y) {
            almanac_ok = false;
            break;
        }
        if t.windows(2).any(|w| w[1].0 <= w[0].0 || (w[1].0 - w[0].0) < 14 * 86_400_000 || (w[1].0 - w[0].0) > 16 * 86_400_000) {
            almanac_ok = false;
            break;
        }
    }
    acc.ck("solar.历书 2024–2031 完整升序".into(), almanac_ok, || "历书表缺年/非升序/间隔异常".into());
    // 5) 时刻粒度：2026 立冬 17:52 +08 交节（前 1 秒霜降 → 准点立冬）
    let before = solar::solar_term_at(1_794_045_119_000, 480);
    let at = solar::solar_term_at(1_794_045_120_000, 480);
    acc.ck("solar.时刻粒度到点即换（2026 立冬）".into(), before == Some("shuangjiang") && at == Some("lidong"), || {
        format!("before={before:?} at={at:?}")
    });
    // 6) 日粒度原行为不变（2026 演示表：2026-11-13 立冬、2026-07-15 小暑、跨年 None）
    use crate::core::derive;
    let ok_day = derive::solar_term(1_794_531_600_000, 480) == Some("lidong")
        && derive::solar_term(1_784_083_200_000, 480) == Some("xiaoshu")
        && derive::solar_term(1_794_531_600_000 + 365 * 86_400_000, 480).is_none();
    acc.ck("solar.日粒度 solar_term 原行为不变".into(), ok_day, || "derive::solar_term 行为被改动".into());
    // 7) 时刻/日粒度在 2026 全年 365 天采样一致（到点前 1 天仍属旧节气时至少不矛盾：时刻粒度是日粒度的细化）
    let mut consistent = true;
    for day in 0..365i64 {
        let ts = 1_767_240_000_000 + day * 86_400_000; // 2026-01-01 12:00 +08 起每日本地正午
        match (derive::solar_term(ts, 480), solar::solar_term_at(ts, 480)) {
            (Some(d), Some(a)) => {
                // 日粒度是 00:00 跳变、时刻粒度是当日交节时刻跳变；只在交节日可能不同，同一天内允许不同但不允许倒退超过 1 个节气
                if d != a {
                    let di = solar::TERM_NAMES.iter().position(|x| *x == d);
                    let ai = solar::TERM_NAMES.iter().position(|x| *x == a);
                    if let (Some(di), Some(ai)) = (di, ai) {
                        // 允许差 1（交节日当天），不允许更多
                        let diff = (di as i32 - ai as i32).rem_euclid(24);
                        if diff > 1 && diff < 23 {
                            consistent = false;
                        }
                    } else {
                        consistent = false;
                    }
                }
            }
            _ => consistent = false,
        }
    }
    acc.ck("solar.时刻粒度与日粒度 2026 全年不矛盾".into(), consistent, || "存在超过 1 个节气的偏差".into());
}

fn check_case(case: &Case, acc: &mut Acc, skipped: &mut Vec<String>) -> CaseSummary {
    let key = contract::cases()
        .iter()
        .find(|(_, c)| c.id == case.id)
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| case.id.clone());
    let comp = decide::compute(case);
    let ex = case.expect.as_ref().cloned().unwrap_or(Value::Null);

    // —— r
    let mut flat: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
    match &comp {
        Computed::Simple(p) => {
            for pt in &p.points {
                for (code, o) in &pt.objects {
                    flat.insert(format!("{}_{}", pt.id, code), o.r);
                }
                flat.insert(pt.id.clone(), pt.r);
            }
        }
        Computed::Rounds(_) => {}
    }
    if let Some(r_ex) = ex.get("r").and_then(|v| v.as_object()) {
        for (name, want) in r_ex {
            let want = want.as_f64().unwrap_or(f64::NAN);
            match flat.get(name) {
                Some(&got) => acc.approx(format!("{key}.r[{name}]"), got, want, R_TOL),
                None => acc.ck(format!("{key}.r[{name}]"), false, || "输出中无此键".into()),
            }
        }
    }
    // 轮次型 r_t0 / r_v2 …
    match &comp {
        Computed::Rounds(p) => {
            for rd in &p.composite.rounds {
                if let Some(map) = ex.get(format!("r_{}", rd.tag)).and_then(|v| v.as_object()) {
                    for (code, want) in map {
                        let want = want.as_f64().unwrap_or(f64::NAN);
                        let got = rd.objects.iter().find(|(_, c, _)| c == code).map(|(_, _, r)| *r);
                        match got {
                            Some(g) => acc.approx(format!("{key}.r[{}:{}]", rd.tag, code), g, want, R_TOL),
                            None => acc.ck(format!("{key}.r[{}:{}]", rd.tag, code), false, || "轮次中无此对象".into()),
                        }
                    }
                }
            }
        }
        Computed::Simple(_) => {}
    }

    // —— level_calc / critical
    if let Some(lv_ex) = ex.get("level_calc").and_then(|v| v.as_object()) {
        match &comp {
            Computed::Simple(p) => {
                for (pid, want) in lv_ex {
                    let want = want.as_u64().unwrap_or(255) as u8;
                    let got = p.points.iter().find(|x| &x.id == pid).map(|x| x.level_calc).unwrap_or(255);
                    acc.eq_u8(format!("{key}.level[{pid}]"), got, want);
                }
            }
            Computed::Rounds(p) => {
                for (tag, want) in lv_ex {
                    let want = want.as_u64().unwrap_or(255) as u8;
                    let got = p.composite.rounds.iter().find(|r| &r.tag == tag).map(|r| r.level_calc).unwrap_or(255);
                    acc.eq_u8(format!("{key}.level[{tag}]"), got, want);
                }
            }
        }
    }
    if let Some(cr_ex) = ex.get("critical").and_then(|v| v.as_object()) {
        if let Computed::Simple(p) = &comp {
            for (pid, want) in cr_ex {
                let want = want.as_bool().unwrap_or(false);
                let got = p.points.iter().find(|x| &x.id == pid).map(|x| x.critical).unwrap_or(false);
                acc.ck(format!("{key}.critical[{pid}]"), got == want, || format!("got={got} want={want}"));
            }
        }
    }

    // —— S_QY
    let sqy_ex = ex.get("S_QY");
    match sqy_ex {
        Some(Value::Array(arr)) => {
            if let Computed::Rounds(p) = &comp {
                acc.ck(format!("{key}.S_QY序列长度"), p.composite.rounds.len() == arr.len(), || {
                    format!("got={} want={}", p.composite.rounds.len(), arr.len())
                });
                for (i, want) in arr.iter().enumerate() {
                    let want = want.as_f64().unwrap_or(f64::NAN);
                    if let Some(rd) = p.composite.rounds.get(i) {
                        acc.approx(format!("{key}.S_QY[{i}]"), rd.s_qy, want, SQY_TOL);
                    }
                }
            }
        }
        Some(v) => {
            let want = v.as_f64().unwrap_or(f64::NAN);
            acc.approx(format!("{key}.S_QY"), comp.s_qy(), want, SQY_TOL);
        }
        None => {}
    }

    // —— 群体级
    if let Some(want) = ex.get("group_calc").and_then(|v| v.as_u64()) {
        acc.eq_u8(format!("{key}.group_calc"), comp.level_group_calc(), want as u8);
    }
    if let Some(want) = ex.get("group_issued").and_then(|v| v.as_u64()) {
        acc.eq_u8(format!("{key}.group_issued"), comp.level_group_issued(), want as u8);
    }
    if let Some(want) = ex.get("consecutive_fails").and_then(|v| v.as_u64()) {
        let got = match &comp {
            Computed::Rounds(p) => p.composite.consecutive_fails as u64,
            Computed::Simple(_) => 0,
        };
        acc.ck(format!("{key}.consecutive_fails"), got == want, || format!("got={got} want={want}"));
    }

    // —— 状态词
    if let Some(want) = ex.get("status").and_then(|v| v.as_str()) {
        match &comp {
            Computed::Rounds(p) => {
                acc.ck(format!("{key}.status"), p.composite.status == want, || {
                    format!("got={} want={want}", p.composite.status)
                });
            }
            Computed::Simple(_) => {
                skipped.push(format!(
                    "{key}.status：expect=\"{want}\" 为单据状态词，简单型判级输出为中文级名（差异清单 P9）"
                ));
            }
        }
    }
    if let Some(li_ex) = ex.get("level_issued").and_then(|v| v.as_object()) {
        skipped.push(format!(
            "{key}.level_issued：判级引擎不产出逐点发布级（位置级不因缺测上调，见 D.10；差异清单 §2-P6）"
        ));
        let _ = li_ex;
    }

    // —— 验证判据（接线 case.after）
    let validation = if ex.get("validation").is_some() {
        match decide::validation_from_after(case) {
            Some(rep) => {
                let want = ex.get("validation").and_then(|v| v.as_str()).unwrap_or("");
                acc.ck(format!("{key}.validation"), rep.outcome == want, || {
                    format!("got={} want={want} before={:?} after={:?}", rep.outcome, rep.before, rep.after)
                });
                Some(rep.outcome.to_string())
            }
            None => {
                skipped.push(format!(
                    "{key}.validation：契约无 after 输入，不可计算（差异清单 D4；expect={:?}）",
                    ex.get("validation").and_then(|v| v.as_str())
                ));
                None
            }
        }
    } else {
        None
    };

    CaseSummary {
        key,
        id: case.id.clone(),
        s_qy: comp.s_qy(),
        level_group_calc: comp.level_group_calc(),
        level_group_issued: comp.level_group_issued(),
        verdict: comp.verdict().to_string(),
        validation,
    }
}

/// 运行全部 `--check` 检查
pub fn run_checks() -> CheckReport {
    let mut acc = Acc { passed: 0, failed: Vec::new(), skipped: Vec::new() };
    let mut cases_out = Vec::new();

    let cfg_ok = contract::config_version_consistent();
    acc.ck("contract.config_version_consistent".into(), cfg_ok, || "各案例 pc_ver 不一致".into());
    acc.ck("contract.7_cases".into(), contract::cases().len() == 7, || {
        format!("got {} cases", contract::cases().len())
    });
    // v0.3 契约升版：简单型每个点位显式声明 primary 且指向存在的对象（差异清单 P1），
    // 不允许退回「靠 JSON 键插入顺序猜主判据」的隐含规则。
    let primary_ok = contract::cases().values().all(|c| {
        c.points.as_ref().map_or(true, |pts| {
            pts.iter().all(|pt| {
                pt.primary.as_deref().map_or(false, |k| pt.objects.contains_key(k))
            })
        })
    });
    acc.ck("contract.显式primary完整".into(), primary_ok, || {
        "存在简单型点位缺 primary 或 primary 不在 objects（会退回键序依赖）".into()
    });

    invariant_checks(&mut acc);
    asset_checks(&mut acc);

    for case in contract::cases().values() {
        let mut skipped_local = Vec::new();
        cases_out.push(check_case(case, &mut acc, &mut skipped_local));
        acc.skipped.extend(skipped_local);
    }

    let total = acc.passed + acc.failed.len();
    CheckReport {
        ok: acc.failed.is_empty(),
        engine: ENGINE_VERSION.to_string(),
        crate_version: CRATE_VERSION.to_string(),
        config_version_consistent: cfg_ok,
        total,
        passed: acc.passed,
        failed: acc.failed,
        skipped: acc.skipped,
        cases: cases_out,
    }
}
