//! 单据生命周期（§9）：D.7.1 状态机 + A4 双轨闭环（有状态层，与 `core` 纯函数分离）
//!
//! 本线可达状态子集（设计稿 §9.2）：
//!   `DRAFT → APPROVED → IN_PROGRESS → COMPLETED → VERIFIED → CLOSED`（危急直通 APPROVED）
//!   `IN_PROGRESS → FAILED / ROLLED_BACK / ESCALATED`；`VERIFIED → ESCALATED`；`FAILED → ESCALATED`
//! `PENDING_APPROVAL / REJECTED / CANCELLED` 只属于协作线人工处置单，本线不可达，故不建模。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TicketState {
    Draft,
    Approved,
    InProgress,
    Completed,
    Verified,
    Closed,
    Escalated,
    RolledBack,
    Failed,
}

impl TicketState {
    pub fn as_str(&self) -> &'static str {
        match self {
            TicketState::Draft => "DRAFT",
            TicketState::Approved => "APPROVED",
            TicketState::InProgress => "IN_PROGRESS",
            TicketState::Completed => "COMPLETED",
            TicketState::Verified => "VERIFIED",
            TicketState::Closed => "CLOSED",
            TicketState::Escalated => "ESCALATED",
            TicketState::RolledBack => "ROLLED_BACK",
            TicketState::Failed => "FAILED",
        }
    }

    pub fn parse(s: &str) -> Option<TicketState> {
        Some(match s {
            "DRAFT" => TicketState::Draft,
            "APPROVED" => TicketState::Approved,
            "IN_PROGRESS" => TicketState::InProgress,
            "COMPLETED" => TicketState::Completed,
            "VERIFIED" => TicketState::Verified,
            "CLOSED" => TicketState::Closed,
            "ESCALATED" => TicketState::Escalated,
            "ROLLED_BACK" => TicketState::RolledBack,
            "FAILED" => TicketState::Failed,
            _ => return None,
        })
    }

    /// 合法迁移表（D.7.1，本线可达子集）
    pub fn can_transition(&self, to: TicketState) -> bool {
        use TicketState::*;
        matches!(
            (self, to),
            (Draft, Approved)
                | (Approved, InProgress)
                | (InProgress, Completed)
                | (InProgress, Failed)
                | (InProgress, RolledBack)
                | (InProgress, Escalated)
                | (Completed, Verified)
                | (Verified, Closed)
                | (Verified, Escalated)
                | (Failed, Escalated)
        )
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, TicketState::Closed | TicketState::Escalated | TicketState::RolledBack)
    }
}

/// 迁移
pub fn transition(from: TicketState, to: TicketState) -> Result<TicketState, String> {
    if from.can_transition(to) {
        Ok(to)
    } else {
        Err(format!("非法迁移: {} → {}", from.as_str(), to.as_str()))
    }
}

/// 自动单初始状态（§9.2 确定性规则）：
/// 危急（critical 或发布级 ≥2）→ `APPROVED`（自动，危急直通事后补签）；其余 → `DRAFT`（监测单）
pub fn initial_state(level_issued: u8, critical: bool) -> TicketState {
    if critical || level_issued >= 2 {
        TicketState::Approved
    } else {
        TicketState::Draft
    }
}

/// 单据类型映射（§9.4）：发布级/危急 → QYD-A 处置单 / QYD-W 预警单 / QYD-M 监测单
pub fn doc_type_for(level_issued: u8, critical: bool) -> &'static str {
    if critical || level_issued >= 3 {
        "A"
    } else if level_issued == 2 {
        "W"
    } else {
        "M"
    }
}

/// A4 双轨：V.outcome 判单据闭环，A.level_issued 判环境降级（须连续两周期）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Track {
    /// 单轨：普通单据
    Single,
    /// 环境降级跟踪：关单后转监测单跟踪
    EnvDowngradeFollowup,
}

impl Track {
    pub fn as_str(&self) -> &'static str {
        match self {
            Track::Single => "single",
            Track::EnvDowngradeFollowup => "env_downgrade_followup",
        }
    }
}

/// 复测验证后推进状态（确定性规则，§9.3）
///
/// * pass    → VERIFIED（进入关单流程）
/// * partial → 留在 IN_PROGRESS（追加措施、保持一个复测周期）
/// * fail    → 连续失败 +1；达到阈值 → ESCALATED，否则留在 IN_PROGRESS
pub fn apply_validation(
    _state: TicketState,
    outcome: &str,
    consecutive_fails: u32,
    threshold: u32,
) -> (TicketState, u32) {
    match outcome {
        "pass" => (TicketState::Verified, consecutive_fails),
        "partial" => (TicketState::InProgress, consecutive_fails),
        _ => {
            let fails = consecutive_fails + 1;
            if fails >= threshold {
                (TicketState::Escalated, fails)
            } else {
                (TicketState::InProgress, fails)
            }
        }
    }
}

/// A4：关单后环境等级跟踪器——连续 `required_cycles` 个周期环境发布级 ≤1 才允许下调（D.4.2）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvDowngrade {
    /// 关单时的环境发布级
    pub closed_level: u8,
    /// 已观察到的"仍处低位"周期数
    pub cycles_below: u8,
    /// 需要连续观察的周期数（契约 `close_observation_cycles` = 2）
    pub required_cycles: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvAction {
    /// 还在计数，未达两周期
    Counting { observed: u8, required: u8 },
    /// 连续两周期已满足 → 允许下调环境等级
    Downgrade,
    /// 中途反弹 → 计数清零，重新观察
    Reset,
}

impl EnvDowngrade {
    pub fn new(closed_level: u8, required_cycles: u8) -> Self {
        EnvDowngrade { closed_level, cycles_below: 0, required_cycles: required_cycles.max(1) }
    }

    /// 每个复测周期调用一次：传入当前环境发布级
    pub fn observe(&mut self, env_level_issued: u8) -> EnvAction {
        if env_level_issued <= 1 {
            self.cycles_below = self.cycles_below.saturating_add(1);
            if self.cycles_below >= self.required_cycles {
                EnvAction::Downgrade
            } else {
                EnvAction::Counting { observed: self.cycles_below, required: self.required_cycles }
            }
        } else {
            self.cycles_below = 0;
            EnvAction::Reset
        }
    }
}

/// 决策记录（对应 `decisions` 表；append-only）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecisionRecord {
    pub decision_id: String,
    pub qyd_id: String,
    pub ts: i64,
    pub eval_ts: i64,
    pub state: TicketState,
    pub track: Track,
    pub parent_id: Option<String>,
    pub child_ids: Vec<String>,
    pub rule_id: Option<String>,
    pub level_calc: u8,
    pub level_group_issued: u8,
    pub s_qy: f64,
    pub input_fingerprint: String,
    pub payload: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract;

    #[test]
    fn legal_and_illegal_transitions() {
        use TicketState::*;
        // 正常闭环（危急直通 APPROVED）
        let path = [Draft, Approved, InProgress, Completed, Verified, Closed];
        for w in path.windows(2) {
            assert!(transition(w[0], w[1]).is_ok());
        }
        assert!(Closed.is_terminal());
        assert!(Escalated.is_terminal());
        // 不可达状态不在枚举里；非法跳转被拒
        assert!(transition(Draft, Closed).is_err());
        assert!(transition(Approved, Completed).is_err());
        assert!(transition(Closed, InProgress).is_err());
        assert_eq!(transition(Draft, Closed).unwrap_err(), "非法迁移: DRAFT → CLOSED");
        // 每条迁移两端都在合法集合内
        for &from in &[Draft, Approved, InProgress, Completed, Verified, Closed, Escalated, RolledBack, Failed] {
            for &to in &[Draft, Approved, InProgress, Completed, Verified, Closed, Escalated, RolledBack, Failed] {
                if from.can_transition(to) {
                    assert!(!from.is_terminal(), "terminal state {from:?} must not transition");
                }
            }
        }
    }

    #[test]
    fn t7_validation_drives_state_machine() {
        let th = contract::config().validation.consecutive_fails_to_handover; // 2
        // pass → VERIFIED → CLOSED
        let (st, f) = apply_validation(TicketState::InProgress, "pass", 0, th);
        assert_eq!(st, TicketState::Verified);
        assert_eq!(f, 0);
        assert!(transition(st, TicketState::Closed).is_ok());
        // partial → 留 IN_PROGRESS 追加措施
        let (st, _) = apply_validation(TicketState::InProgress, "partial", 1, th);
        assert_eq!(st, TicketState::InProgress);
        // fail 一次 → 仍 IN_PROGRESS；连续两次 → ESCALATED
        let (st, f) = apply_validation(TicketState::InProgress, "fail", 0, th);
        assert_eq!((st, f), (TicketState::InProgress, 1));
        let (st, f) = apply_validation(TicketState::InProgress, "fail", 1, th);
        assert_eq!((st, f), (TicketState::Escalated, 2));
        assert!(st.is_terminal());
    }

    #[test]
    fn a4_close_is_not_downgrade_two_cycles_required() {
        let req = contract::config().validation.close_observation_cycles as u8; // 2
        assert_eq!(req, 2);
        let mut g = EnvDowngrade::new(3, req);
        // 第一周期仍在低位：只计数，不降级
        assert_eq!(g.observe(1), EnvAction::Counting { observed: 1, required: 2 });
        // 第二周期仍在低位：才允许下调
        assert_eq!(g.observe(0), EnvAction::Downgrade);
        // 中途反弹：计数清零
        let mut g2 = EnvDowngrade::new(3, req);
        assert_eq!(g2.observe(1), EnvAction::Counting { observed: 1, required: 2 });
        assert_eq!(g2.observe(2), EnvAction::Reset);
        assert_eq!(g2.cycles_below, 0);
        assert_eq!(g2.observe(1), EnvAction::Counting { observed: 1, required: 2 });
    }
}
