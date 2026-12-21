//! actuate：控制接口（§8.3）—— v0.2 只开影子模式
//!
//! 影子模式：**只记录「若要控制会发什么指令」，不真发**。控制对象是环境设备（风机、湿帘、
//! 遮阳、加氧泵等），不是动物；`manual_review_required=true` 的单据永不进入真控。
//! 真控（v0.4）前置条件是设备监测层连续可信 + 逐设备人工确认，本模块不提供任何发送路径。

use serde::{Deserialize, Serialize};

use crate::contract;
use crate::core::suggest::Suggest;

/// 一条影子指令（落在 `device_events`，`status = "shadow_cmd"`，`rule_id = QM 码`）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShadowCommand {
    pub qm: String,
    pub device: String,
    pub action: String,
    pub duration_s: Option<u32>,
    /// 恒为 `"shadow"`（v0.2 不开真控）
    pub mode: String,
    /// 恒为 `false`（只记不发）
    pub executed: bool,
    /// 将来进入真控的资格：`manual_review_required=true` 的单据永禁真控
    pub control_eligible: bool,
    pub blocked_reason: Option<String>,
    pub decision_id: String,
    pub qyd_id: String,
    pub ts: i64,
}

/// 由建议生成影子指令清单：每个措施（除 HANDOVER_VET）一条，映射来自 `contract/qy_actuators.json`
pub fn shadow_commands(sg: &Suggest) -> Vec<ShadowCommand> {
    let mut out = Vec::new();
    for qm in &sg.measures {
        if qm == "HANDOVER_VET" {
            continue;
        }
        let (device, action, duration_s) = match contract::actuator(qm) {
            Some(a) => (a.device.clone(), a.action.clone(), a.duration_s),
            None => ("unmapped".to_string(), "manual".to_string(), None),
        };
        let (eligible, reason) = if sg.manual_review_required {
            (false, Some("manual_review_required：永不进入真控（仅影子记录）".to_string()))
        } else {
            (true, None)
        };
        out.push(ShadowCommand {
            qm: qm.clone(),
            device,
            action,
            duration_s,
            mode: "shadow".to_string(),
            executed: false,
            control_eligible: eligible,
            blocked_reason: reason,
            decision_id: sg.decision_id.clone(),
            qyd_id: sg.qyd_id.clone(),
            ts: sg.ts,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn sample_suggest(manual_review: bool, measures: &[&str]) -> Suggest {
        Suggest {
            qyd_id: "QYD-A-DF01-20260715-1330-001-v1".into(),
            decision_id: "QYDEC-DF01-1".into(),
            ts: 1_784_093_400_000,
            site_id: "DF01".into(),
            state: "APPROVED".into(),
            track: "single".into(),
            parent_id: None,
            algorithm_id: "air.mhsi".into(),
            algorithm_version: "1.0.0".into(),
            config_version: "QY-PC-1.0".into(),
            grade: Some("C".into()),
            manual_review_required: manual_review,
            level_calc: 3,
            level_group_issued: 3,
            issue_rules: vec![],
            s_qy: 0.9,
            g: IndexMap::new(),
            triggers: vec![],
            measures: measures.iter().map(|s| s.to_string()).collect(),
            expected: vec![],
            side_check: vec![],
            data_freshness: "fresh".into(),
            boundary: crate::core::suggest::BOUNDARY.to_string(),
        }
    }

    #[test]
    fn shadow_commands_map_measures_and_never_execute() {
        let sg = sample_suggest(false, &["QM02", "QM01", "HANDOVER_VET"]);
        let cmds = shadow_commands(&sg);
        assert_eq!(cmds.len(), 2, "HANDOVER_VET 不发指令");
        assert_eq!(cmds[0].qm, "QM02");
        assert_eq!(cmds[0].device, "fan_stage_2");
        assert_eq!(cmds[0].action, "on");
        assert!(cmds.iter().all(|c| c.mode == "shadow" && !c.executed && c.control_eligible));
        // 全部 QM 措施都有映射（契约完整）
        for (qm, _) in contract::effects() {
            assert!(contract::actuator(qm).is_some(), "{qm} 缺执行器映射");
        }
    }

    #[test]
    fn manual_review_ticket_is_never_control_eligible() {
        let sg = sample_suggest(true, &["QM01"]);
        let cmds = shadow_commands(&sg);
        assert_eq!(cmds.len(), 1);
        assert!(!cmds[0].control_eligible);
        assert!(cmds[0].blocked_reason.as_deref().unwrap().contains("manual_review_required"));
        assert!(!cmds[0].executed);
    }
}
