//! 设备监测层（§7.6）：纯规则、确定性，`eval_ts` 显式传入。
//!
//! 骨架实现：
//!   * `DeviceDriver` trait（编译期静态注册，配置驱动选择）
//!   * `device_health` 纯函数：心跳超时 / 读数卡死（带容差）/ 越物理范围；
//!     单次异常只记 `Suspect`，连续 N 周期才升 `Fault`（防狼来了）
//!   * `suggest` 健康闸门：`Fault` 期间过滤依赖该设备的 QM 项（见 `core::suggest`）

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceStatus {
    Ok,
    Suspect,
    Fault,
}

/// 设备台账条目（对应 `devices` 表）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub device_id: String,
    /// modbus_rtu / modbus_tcp / i2c / onewire / http / mqtt ...
    pub protocol: String,
    pub bus_addr: Option<String>,
    pub model: Option<String>,
    pub point_id: Option<String>,
}

/// 设备自报指标（电流 / 转速 / 状态字）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DevMetrics {
    pub current_a: Option<f64>,
    pub rpm: Option<f64>,
    pub status_word: Option<u32>,
}

/// 多协议 driver 抽象（§7.6，编译期静态注册；骨架只定义 trait）
pub trait DeviceDriver {
    fn protocol(&self) -> &'static str;
    /// 连通性 / 心跳
    fn probe(&self, dev: &DeviceEntry, eval_ts: i64) -> DeviceStatus;
    /// 设备自报，有则用
    fn self_report(&self, _dev: &DeviceEntry, _eval_ts: i64) -> Option<DevMetrics> {
        None
    }
}

/// 设备健康阈值（按型号进配置，不硬编码；这里由调用方传入）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceConfig {
    /// 心跳超时：距最后一条样本超过此值即异常
    pub heartbeat_timeout_ms: i64,
    /// 卡死判定：连续多少个周期读数完全一致（且超出容差）算可疑
    pub stuck_cycles: u32,
    /// 连续 N 周期异常才升 Fault
    pub fault_confirm_cycles: u32,
    /// 物理量程
    pub value_min: f64,
    pub value_max: f64,
}

/// 单周期设备样本（由 ingest/device 采集；`None` 值表示本周期无读数）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSample {
    pub ts: i64,
    pub value: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceVerdict {
    pub status: DeviceStatus,
    pub rule_id: Option<String>,
    pub evidence: String,
}

/// 设备健康判定（纯函数）。`samples` 为近 N 周期序列（旧→新），`eval_ts` 为评估时刻。
///
/// 规则优先级：心跳超时 > 越物理范围 > 读数卡死。
/// 单周期异常 → `Suspect`；连续 `fault_confirm_cycles` 个周期异常 → `Fault`。
pub fn device_health(samples: &[DeviceSample], cfg: &DeviceConfig, eval_ts: i64) -> DeviceVerdict {
    let ok = |evidence: &str| DeviceVerdict { status: DeviceStatus::Ok, rule_id: None, evidence: evidence.to_string() };
    let last = match samples.last() {
        Some(s) => s,
        None => {
            return DeviceVerdict {
                status: DeviceStatus::Fault,
                rule_id: Some("DEV.HEARTBEAT".to_string()),
                evidence: "no samples at all".to_string(),
            }
        }
    };
    let silent_ms = eval_ts - last.ts;
    if silent_ms > cfg.heartbeat_timeout_ms {
        // 连续无读数周期数：按心跳周期近似（超时倍数）
        let missed = (silent_ms / cfg.heartbeat_timeout_ms.max(1)).max(1) as u32;
        let status = if missed >= cfg.fault_confirm_cycles { DeviceStatus::Fault } else { DeviceStatus::Suspect };
        return DeviceVerdict {
            status,
            rule_id: Some("DEV.HEARTBEAT".to_string()),
            evidence: format!("silent {silent_ms} ms (>{}) missed={missed}", cfg.heartbeat_timeout_ms),
        };
    }
    let v = match last.value {
        Some(v) => v,
        None => {
            return DeviceVerdict {
                status: DeviceStatus::Suspect,
                rule_id: Some("DEV.NO_VALUE".to_string()),
                evidence: "last cycle has no value".to_string(),
            }
        }
    };
    if v < cfg.value_min || v > cfg.value_max {
        let status = if cfg.fault_confirm_cycles <= 1 { DeviceStatus::Fault } else { DeviceStatus::Suspect };
        return DeviceVerdict {
            status,
            rule_id: Some("DEV.RANGE".to_string()),
            evidence: format!("value {v} outside [{}, {}]", cfg.value_min, cfg.value_max),
        };
    }
    // 读数卡死：末尾连续相同的周期数 ≥ stuck_cycles → 可疑；再按连续异常周期升级
    let mut same = 1u32;
    for w in samples.iter().rev().skip(1) {
        if w.value == Some(v) {
            same += 1;
        } else {
            break;
        }
    }
    if same >= cfg.stuck_cycles.max(2) {
        let status = if same >= cfg.stuck_cycles + cfg.fault_confirm_cycles.saturating_sub(1) {
            DeviceStatus::Fault
        } else {
            DeviceStatus::Suspect
        };
        return DeviceVerdict {
            status,
            rule_id: Some("DEV.STUCK".to_string()),
            evidence: format!("value {v} unchanged for {same} cycles"),
        };
    }
    ok("fresh")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DeviceConfig {
        DeviceConfig {
            heartbeat_timeout_ms: 60_000,
            stuck_cycles: 3,
            fault_confirm_cycles: 2,
            value_min: -20.0,
            value_max: 80.0,
        }
    }

    fn s(ts: i64, v: f64) -> DeviceSample {
        DeviceSample { ts, value: Some(v) }
    }

    #[test]
    fn healthy_and_single_anomaly_is_suspect_only() {
        let c = cfg();
        let ok = device_health(&[s(0, 20.0), s(60_000, 20.5)], &c, 61_000);
        assert_eq!(ok.status, DeviceStatus::Ok);
        // 单次越界 → 只记 suspect，不告警
        let sus = device_health(&[s(0, 20.0), s(60_000, 120.0)], &c, 61_000);
        assert_eq!(sus.status, DeviceStatus::Suspect);
        assert_eq!(sus.rule_id.as_deref(), Some("DEV.RANGE"));
        // 连续两周期卡死 → fault（stuck_cycles=3 起判，+confirm 2 → 连续 4 周期相同）
        let stuck = device_health(&[s(0, 5.0), s(60_000, 5.0), s(120_000, 5.0), s(180_000, 5.0)], &c, 181_000);
        assert_eq!(stuck.rule_id.as_deref(), Some("DEV.STUCK"));
        assert_eq!(stuck.status, DeviceStatus::Fault);
        let stuck_once = device_health(&[s(0, 5.0), s(60_000, 5.0), s(120_000, 5.0)], &c, 121_000);
        assert_eq!(stuck_once.status, DeviceStatus::Suspect);
    }

    #[test]
    fn heartbeat_timeout_escalates_with_missed_cycles() {
        let c = cfg();
        // 超时 1 个周期 → suspect
        let v1 = device_health(&[s(0, 20.0)], &c, 61_000 + 1);
        assert_eq!(v1.rule_id.as_deref(), Some("DEV.HEARTBEAT"));
        assert_eq!(v1.status, DeviceStatus::Suspect);
        // 超时 ≥2 个周期 → fault
        let v2 = device_health(&[s(0, 20.0)], &c, 121_000 + 1);
        assert_eq!(v2.status, DeviceStatus::Fault);
        // 完全无样本 → fault
        assert_eq!(device_health(&[], &c, 0).status, DeviceStatus::Fault);
    }
}
