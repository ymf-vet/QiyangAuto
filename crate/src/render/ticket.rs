//! 票面渲染（D.12 票面 → Markdown）
//!
//! `参考实现/render_md.py` 缺失（差异清单 §3-13），本模块按 7 份 `回归基准/qyd_*.md` 反推规则。

use crate::core::decide::{Computed, MeasureOut, PointOut, RoundOut};
use crate::core::num::{fmt_py, r4};
use crate::core::theory as T;
use crate::ENGINE_VERSION;

pub fn type_name(kind: &str) -> &str {
    match kind {
        "M" => "监测单",
        "W" => "预警单",
        "A" => "处置单",
        "I" => "接口单",
        "R" => "回顾单",
        other => other,
    }
}

/// 判据对象代码 → 票面中文名（`cold` / `grad` 基准里未翻译，原样输出；差异清单 D8）
pub fn obj_display(code: &str) -> &str {
    match code {
        "M_HSI" => "M-HSI(热)",
        "NH3" => "氨气",
        "RH" => "相对湿度",
        "wind" => "风速",
        "RL" => "辐射热负荷",
        "dust" => "粉尘",
        "DO" => "溶解氧",
        "flow" => "水流速",
        "NH3N" => "非离子氨",
        "pH" => "pH",
        "Tw" => "水温",
        other => other,
    }
}

fn level_sym_with_critical(level_calc: u8, critical: bool) -> String {
    if critical {
        "★3*".to_string()
    } else {
        T::level_symbol(level_calc).to_string()
    }
}

fn measure_rows(out: &mut String, measures: &[MeasureOut], with_note: bool) {
    if with_note {
        out.push_str("| 代码 | 措施 | 作用象 | 约束 |\n|---|---|---|---|\n");
        for m in measures {
            out.push_str(&format!("| {} | {} | {} | {} |\n", m.code, m.name, m.quadrant, m.note));
        }
    } else {
        out.push_str("| 代码 | 措施 | 作用象 |\n|---|---|---|\n");
        for m in measures {
            out.push_str(&format!("| {} | {} | {} |\n", m.code, m.name, m.quadrant));
        }
    }
}

/// 渲染票面（返回 Markdown，含末尾换行）
pub fn render_md(computed: &Computed) -> String {
    match computed {
        Computed::Simple(p) => render_simple(p),
        Computed::Rounds(p) => render_rounds(p),
    }
}

fn render_simple(p: &crate::core::decide::SimplePayload) -> String {
    let mut s = String::new();
    let m = &p.meta;
    let tn = type_name(&m.kind);

    s.push_str(&format!("# 气阳单 QYD · {}\n\n", m.id));
    s.push_str(&format!("> {} ｜ {} ｜ 引擎 {} ｜ 《喻马分气阳》D.12 票面\n\n", tn, m.cluster, ENGINE_VERSION));

    // ① 票头
    s.push_str("## ① 票头\n\n| 字段 | 内容 |\n|---|---|\n");
    s.push_str(&format!("| 单号 | `{}` |\n", m.id));
    s.push_str(&format!("| 形态/介质 | {} ｜ {} |\n", tn, m.medium));
    let n = m.n_animals.map(|n| n.to_string()).unwrap_or_else(|| "—".to_string());
    s.push_str(&format!("| 场地/簇 | {} ｜ {} ｜ {} 头 |\n", m.site, m.cluster, n));
    s.push_str(&format!("| 案件 | {} |\n", m.subject));
    s.push_str(&format!(
        "| 置信/版本 | {} ｜ {} ｜ p_exp={} |\n",
        m.grade.as_deref().unwrap_or("—"),
        m.pc_ver.as_deref().unwrap_or("—"),
        fmt_py(m.p_exp.unwrap_or(0.0))
    ));

    // ② 结论
    let c = &p.composite;
    let basis = if c.issue_rules.is_empty() { "按计算级" } else { "有据调整" };
    s.push_str(&format!(
        "\n## ② 一句话结论\n\n**群体发布级 {}（{}）｜ S_QY={:.3} ｜ {}**\n",
        c.level_group_symbol,
        T::level_name(c.level_group_issued),
        c.s_qy,
        basis
    ));

    // ③④ 判据分级
    s.push_str("\n## ③④ 现场速览与判据分级\n\n| 位置 | 判据 | r | 级 | 危急 |\n|---|---|---|---|---|\n");
    for pt in &p.points {
        for (code, o) in &pt.objects {
            s.push_str(&format!(
                "| {} | {} | {:+.2} | {} | {} |\n",
                pt.id,
                obj_display(code),
                o.r,
                level_sym_with_critical(o.level_calc, o.critical),
                if o.critical { "是" } else { "—" }
            ));
        }
    }
    s.push_str(&format!(
        "\n群体级：calc={} / issued={} ｜ S_QY={:.3} ｜ p_exp={}\n",
        T::level_symbol(c.level_group_calc),
        c.level_group_symbol,
        c.s_qy,
        fmt_py(m.p_exp.unwrap_or(0.0))
    ));
    if !c.issue_rules.is_empty() {
        s.push_str("\n发布级调整：\n");
        for r in &c.issue_rules {
            s.push_str(&format!("- {}：{}（{}，delta={:+}）\n", r.rule_id, r.reason, r.evidence, r.delta));
        }
    }

    // ⑤ 措施
    if !p.measures.is_empty() {
        s.push_str("\n## ⑤ 处置方案\n\n");
        measure_rows(&mut s, &p.measures, true);
    }

    // ⑧ 签署与提示
    s.push_str("\n## ⑧ 签署与提示\n\n");
    s.push_str("- 等级符号：○0 ◐1 ▲2 ■3 ★3*；B 型双侧按最近边界取带符号距离。\n");
    s.push_str("- M-HSI 口径：T_eq + 0.36·T_dp + 41.2 + ΔT_wind − ΔT_shade；遮阳项不重复计入。\n");
    s.push_str("- A4：关单后环境等级仍按 D.4.2 观察两周期方可下调。\n");
    s
}

fn render_rounds(p: &crate::core::decide::RoundsPayload) -> String {
    let mut s = String::new();
    let m = &p.meta;
    let tn = type_name(&m.kind);
    let c = &p.composite;

    s.push_str(&format!("# 气阳单 QYD · {}（升级链）\n\n", m.id));
    s.push_str(&format!("> {} ｜ {} ｜ 引擎 {}\n\n", tn, m.cluster, ENGINE_VERSION));

    // ① 票头
    s.push_str("## ① 票头\n\n| 字段 | 内容 |\n|---|---|\n");
    s.push_str(&format!("| 单号 | `{}` |\n", m.id));
    let n = m.n_animals.map(|n| n.to_string()).unwrap_or_else(|| "—".to_string());
    s.push_str(&format!("| 场地 | {} ｜ {} ｜ {} 头 |\n", m.site, m.cluster, n));
    s.push_str(&format!("| 案件 | {} |\n", m.subject));
    s.push_str(&format!("| 状态 | **{}**（连续 {} 次未达标） |\n", c.status, c.consecutive_fails));

    // ④ 逐轮
    s.push_str("\n## ④ 判据与分级（逐轮）\n\n| 时点 | 各对象 r | 最差 r | 级 | S_QY | 判定 |\n|---|---|---|---|---|---|\n");
    for rd in &c.rounds {
        s.push_str(&format!("| {} |\n", round_cells(rd)));
    }

    // 说明（由数据推导；模板对应基准票面）
    if let Some(note) = rounds_note(c) {
        s.push_str(&format!("\n> {note}\n"));
    }

    // ⑤ 方案
    let ver = id_version_suffix(&m.id);
    s.push_str(&format!("\n## ⑤ 方案（{ver}）\n\n"));
    measure_rows(&mut s, &p.measures, false);

    // ⑧ 教学点
    s.push_str("\n## ⑧ 教学点\n\n");
    s.push_str("「等级下降」≠「部分达标」，还须位置级 ≤2。退热、补液、用药归 Φ₁/Φ₂，本单只维持环境并转交。\n");
    s
}

fn round_cells(rd: &RoundOut) -> String {
    let objs: Vec<String> = rd
        .objects
        .iter()
        .map(|(_, code, r)| format!("{}={}", obj_display(code), fmt_py(*r)))
        .collect();
    let verdict = match rd.outcome.as_deref() {
        None => "初判",
        Some(o) => o,
    };
    format!(
        "{} | {} | {} | {} | {:.2} | {}",
        rd.tag,
        objs.join("、"),
        fmt_py(rd.r_worst),
        level_sym_with_critical(rd.level_calc, rd.critical),
        rd.s_qy,
        verdict
    )
}

/// 升级链说明：由数据推导（末轮 ★3*→■3 且位置级仍 3、连续未达标 ≥2）
fn rounds_note(c: &crate::core::decide::RoundsComposite) -> Option<String> {
    let last = c.rounds.last()?;
    if c.consecutive_fails == 0 {
        return None;
    }
    let prev_crit = c.rounds.len() >= 2 && c.rounds[c.rounds.len() - 2].critical;
    let times = if c.consecutive_fails == 2 { "两".to_string() } else { c.consecutive_fails.to_string() };
    if prev_crit && !last.critical && last.level_calc == 3 {
        return Some(format!(
            "{} 等级降 1 级但位置级 {} > 2 → 未达标；连续{}次 → 转交兽医与场长复核。",
            last.tag, last.level_calc, times
        ));
    }
    Some(format!("连续{}次未达标 → 转交兽医与场长复核。", times))
}

/// 单号尾部的版本段（`…-v3` → `v3`）
fn id_version_suffix(id: &str) -> String {
    match id.rsplit('-').next() {
        Some(v) if v.starts_with('v') && v.len() > 1 && v[1..].chars().all(|c| c.is_ascii_digit()) => v.to_string(),
        _ => "v1".to_string(),
    }
}

/// 判据对象明细行（供调试 / 看板使用）
pub fn point_brief(pt: &PointOut) -> String {
    format!("{} r={:+.4} {}", pt.id, r4(pt.r), pt.level_symbol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names() {
        assert_eq!(obj_display("M_HSI"), "M-HSI(热)");
        assert_eq!(obj_display("cold"), "cold"); // 基准未翻译
        assert_eq!(obj_display("grad"), "grad");
        assert_eq!(type_name("A"), "处置单");
        assert_eq!(id_version_suffix("QYD-A-BR02-20260808-1400-002-v3"), "v3");
        assert_eq!(id_version_suffix("QYD-A-DF01-20260715-1330-001-v1"), "v1");
    }
}
