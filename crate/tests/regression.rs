//! T1 回归：7 单 expect + 14 份回归基准（payload JSON / 票面 md）
//!
//! 基准文件在 `../原材料/回归基准/`（只读引用，不复制）。

use std::path::PathBuf;

use auto_env::check;
use auto_env::contract;
use auto_env::core::decide::{self, Computed};
use auto_env::render::ticket;
use serde_json::Value;

fn baseline_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("原材料").join("回归基准")
}

fn read_baseline(name: &str) -> String {
    let p = baseline_dir().join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("读取基准失败 {}: {e}", p.display()))
}

/// T1 + T2：expect 回归与判据不变量（与 `--check` 同一套检查）
#[test]
fn t1_expect_regression_and_invariants() {
    let report = check::run_checks();
    assert!(report.ok, "检查失败 {} 项:\n{}", report.failed.len(), report.failed.join("\n"));
    assert_eq!(report.total, report.passed);
    assert!(report.total >= 80, "检查项过少: {}", report.total);
    // 不可计算项必须显式列出（不静默通过）；v0.3 补齐 after 后 validation 不再 skipped
    assert!(!report.skipped.iter().any(|s| s.contains("validation")), "validation 不应再因缺 after 被跳过");
    // 7 单全部产出
    assert_eq!(report.cases.len(), 7);
    for c in &report.cases {
        assert!(!c.verdict.is_empty());
    }
    let validation = |k: &str| {
        report.cases.iter().find(|c| c.key == k).unwrap().validation.as_deref()
    };
    assert_eq!(validation("EX-01"), Some("partial"));
    assert_eq!(validation("EX-04"), Some("partial"));
    assert_eq!(validation("EX-05"), Some("pass"));
    assert_eq!(validation("EX-06"), Some("pass"));
}

/// 7 份 payload 基准：去掉 `_verdict` / `_expect` 后与 Rust 输出逐字段相等；`_verdict` 单独比对
#[test]
fn payload_matches_all_7_baselines() {
    for (key, case) in contract::cases() {
        let comp = decide::compute(case);
        let got = serde_json::to_value(&comp).expect("serialize payload");
        let mut want: Value = serde_json::from_str(&read_baseline(&format!("payload_{}.json", case.id.replace('-', "_"))))
            .unwrap_or_else(|e| panic!("{key} baseline json 解析失败: {e}"));
        let obj = want.as_object_mut().expect("baseline 顶层为对象");
        let want_verdict = obj.remove("_verdict").and_then(|v| v.as_str().map(|s| s.to_string()));
        obj.remove("_expect");
        assert_eq!(got, want, "{key} payload 与基准不一致");
        assert_eq!(Some(comp.verdict().to_string()), want_verdict, "{key} _verdict 与基准不一致");
    }
}

/// 7 份票面基准：Markdown 逐字符一致（忽略末尾空白差异）
#[test]
fn ticket_md_matches_all_7_baselines() {
    for (key, case) in contract::cases() {
        let comp = decide::compute(case);
        let got = ticket::render_md(&comp);
        let want = read_baseline(&format!("qyd_{}.md", case.id.replace('-', "_")));
        // 基准文件是 CRLF（Windows 检出）；内容按 LF 比对
        let want = want.replace("\r\n", "\n");
        let (g, w) = (got.trim_end(), want.trim_end());
        if g != w {
            let gl: Vec<&str> = g.lines().collect();
            let wl: Vec<&str> = w.lines().collect();
            let n = gl.len().max(wl.len());
            for i in 0..n {
                let a = gl.get(i).copied().unwrap_or("<EOF>");
                let b = wl.get(i).copied().unwrap_or("<EOF>");
                if a != b {
                    panic!("{key} 票面第 {} 行不一致:\n  got : {a:?}\n  want: {b:?}", i + 1);
                }
            }
            panic!("{key} 票面行数/末尾不一致");
        }
    }
}

/// 主判据依赖对象插入顺序（差异清单 P1）：这三个点位是探针
#[test]
fn primary_object_order_guard() {
    let ex04 = contract::cases().get("EX-04").unwrap();
    // v0.3：主判据由契约显式声明，不再靠 JSON 键插入顺序
    let spec4 = ex04.points.as_ref().unwrap();
    assert_eq!(spec4[0].primary.as_deref(), Some("cold"));
    assert_eq!(spec4[1].primary.as_deref(), Some("NH3"));
    assert_eq!(spec4[3].primary.as_deref(), Some("grad"));
    let Computed::Simple(p4) = decide::compute(ex04) else { panic!() };
    assert_eq!(p4.points[0].level_calc, 3, "EX-04 L1 主判据应为 cold");
    assert_eq!(p4.points[1].level_calc, 3, "EX-04 L2 主判据应为 NH3");
    let ex06 = contract::cases().get("EX-06").unwrap();
    assert_eq!(ex06.points.as_ref().unwrap()[0].primary.as_deref(), Some("dust"));
    let Computed::Simple(p6) = decide::compute(ex06) else { panic!() };
    assert_eq!(p6.points[0].level_calc, 3, "EX-06 E1 主判据应为 dust");
}

/// 验证判据接线（差异清单 D4）
#[test]
fn validation_after_wiring() {
    let get = |k: &str| contract::cases().get(k).unwrap();
    assert_eq!(decide::validation_from_after(get("EX-01")).unwrap().outcome, "partial");
    assert_eq!(decide::validation_from_after(get("EX-05")).unwrap().outcome, "pass");
    // v0.3：EX-04/EX-06 补齐 after，从 skipped 转为 checked
    assert_eq!(decide::validation_from_after(get("EX-04")).unwrap().outcome, "partial");
    assert_eq!(decide::validation_from_after(get("EX-06")).unwrap().outcome, "pass");
}

/// 跨语言容差口径（T1）：r 绝对差 ≤1e-4、S_QY ≤1e-3 —— 用原始精度复核一遍关键值
#[test]
fn tolerance_spot_checks() {
    let get = |k: &str| contract::cases().get(k).unwrap();
    let Computed::Simple(p5) = decide::compute(get("EX-05")) else { panic!() };
    assert!((p5.points[0].objects["NH3N"].r - 0.125).abs() <= 1e-4);
    assert!((p5.composite.s_qy - 0.98).abs() <= 1e-3);
    let Computed::Simple(p4) = decide::compute(get("EX-04")) else { panic!() };
    assert!((p4.points[0].objects["cold"].r - 0.8182).abs() <= 1e-4);
    assert!((p4.composite.s_qy - 0.845).abs() <= 1e-3);
}

/// T5 确定性：同一输入两次运行，payload JSON / 票面 md / 决策记录字节级一致；
/// 同一库重复跑管线幂等（不新增行、同 decision_id、同 payload）。
#[test]
fn t5_determinism_byte_identical_across_runs() {
    use auto_env::core::derive::codes;
    use auto_env::ingest::Reading;
    use auto_env::pipeline::{self, SiteContext};

    // 1) 7 单纯函数：两次 compute → payload 与票面字节级一致（无时钟/无随机/无 HashMap 序漂移）
    for (key, case) in contract::cases() {
        let a = decide::compute(case);
        let b = decide::compute(case);
        let pa = serde_json::to_string(&a).unwrap();
        let pb = serde_json::to_string(&b).unwrap();
        assert_eq!(pa.as_bytes(), pb.as_bytes(), "{key} payload 两次运行不一致");
        let ma = ticket::render_md(&a);
        let mb = ticket::render_md(&b);
        assert_eq!(ma.as_bytes(), mb.as_bytes(), "{key} 票面两次运行不一致");
    }

    // 2) 管线：两份独立库 + 同一批读数 + 同一 eval_ts → 决策号/指纹/等级/payload 字节级一致
    let t_eval: i64 = 1_784_093_400_000; // 2026-07-15 13:30 +08:00
    let ts = t_eval - 60_000;
    let readings = vec![
        Reading::sample("DF01", "P1", codes::DRY_BULB, ts, 30.0, 0),
        Reading::sample("DF01", "P1", codes::RH, ts, 80.0, 0),
        Reading::sample("DF01", "P1", codes::WIND_SPEED, ts, 0.2, 0),
        Reading::sample("DF01", "P1", codes::SOLAR_RAD, ts, 300.0, 0),
        Reading::sample("DF01", "P1", codes::GAS_NH3, ts, 8.0, 0),
    ];
    let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);

    let run_fresh = || {
        let conn = auto_env::store::open_in_memory().unwrap();
        for r in &readings {
            assert!(auto_env::store::insert_reading(&conn, r).unwrap());
        }
        let out = pipeline::run_cycle(&conn, &ctx, t_eval).unwrap();
        (conn, out)
    };
    let (_c1, a) = run_fresh();
    let (_c2, b) = run_fresh();

    assert!(a.inserted && b.inserted, "首次运行应落库");
    assert!(!a.no_data && !b.no_data);
    assert_eq!(a.decision.decision_id, b.decision.decision_id, "decision_id 不确定");
    assert_eq!(a.decision.qyd_id, b.decision.qyd_id, "qyd_id 不确定");
    assert_eq!(a.decision.input_fingerprint, b.decision.input_fingerprint, "指纹不确定");
    assert_eq!(a.decision.level_calc, b.decision.level_calc);
    assert_eq!(a.decision.level_group_issued, b.decision.level_group_issued);
    assert_eq!(a.decision.s_qy.to_bits(), b.decision.s_qy.to_bits(), "S_QY 位级不一致");
    assert_eq!(a.decision.payload.as_bytes(), b.decision.payload.as_bytes(), "payload 字节级不一致");
    // 同库重跑：幂等命中，不新增行，内容仍字节级一致
    let (_c3, c) = {
        let conn = auto_env::store::open_in_memory().unwrap();
        for r in &readings {
            auto_env::store::insert_reading(&conn, r).unwrap();
        }
        let first = pipeline::run_cycle(&conn, &ctx, t_eval).unwrap();
        let second = pipeline::run_cycle(&conn, &ctx, t_eval).unwrap();
        assert!(first.inserted);
        assert!(!second.inserted, "同输入重跑不应重复落库");
        assert_eq!(auto_env::store::count_decisions(&conn).unwrap(), 1);
        assert_eq!(first.decision.decision_id, second.decision.decision_id);
        assert_eq!(first.decision.payload.as_bytes(), second.decision.payload.as_bytes());
        (conn, second)
    };
    assert_eq!(c.decision.payload.as_bytes(), a.decision.payload.as_bytes());
}
