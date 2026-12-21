//! ingest 层：统一读数契约（§2.6）+ 双时钟 / 时钟跳变（§4）+ 幂等键（§6.2）
//!
//! 骨架实现的是纯逻辑部分（Reading 契约、reading_id、ClockTracker）；
//! HTTP / Modbus / MQTT / Open-Meteo 等 I/O 驱动在 `web`（POST /events）与后续版本接入。

use serde::{Deserialize, Serialize};

/// 统一读数契约（§2.6）。所有来源归一成一条 Reading，是 ingest 与 derive 的唯一接口。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Reading {
    /// 幂等键 `site|point|code|ts|clock_epoch`
    pub reading_id: String,
    /// UTC epoch ms，来自读数自身时间戳（非处理时刻）
    pub ts: i64,
    pub site_id: String,
    pub unit_id: String,
    pub point_id: String,
    /// air / water / substrate / nest
    pub medium: String,
    /// 观测量代码（QR.RA.01 干球温度 / QR.RA.02 RH / QW.WC.01 风速 / QR.RD.x 气体 / QR.RE.x 水质 …）
    pub code: String,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sigma: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// sensor / model / hybrid
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pc_ver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// individual / group → p_exp 群体降级
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management_unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n_animals: Option<u32>,
    /// 节气：由 ts + site 时区换算后落盘（B1，不读系统时钟）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solar_term: Option<String>,
    /// 时钟跳变时递增（见 ClockTracker）
    #[serde(default)]
    pub clock_epoch: u32,
    /// v0.2：采集点 chrony 时钟偏移（ms）；超阈值的读数标降级、不进判据（§4）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_offset_ms: Option<i64>,
}

fn default_source() -> String {
    "sensor".to_string()
}

/// 幂等键：`site|point|code|ts|clock_epoch`
pub fn make_reading_id(site: &str, point: &str, code: &str, ts: i64, clock_epoch: u32) -> String {
    format!("{site}|{point}|{code}|{ts}|{clock_epoch}")
}

impl Reading {
    /// 按契约生成 reading_id 的便捷构造（测试 / 演示用）
    pub fn sample(site: &str, point: &str, code: &str, ts: i64, value: f64, epoch: u32) -> Self {
        Reading {
            reading_id: make_reading_id(site, point, code, ts, epoch),
            ts,
            site_id: site.to_string(),
            unit_id: String::new(),
            point_id: point.to_string(),
            medium: "air".to_string(),
            code: code.to_string(),
            value,
            sigma: None,
            unit: None,
            source: "sensor".to_string(),
            pc_ver: None,
            cluster: None,
            stage: None,
            state: None,
            purpose: None,
            management_unit: None,
            n_animals: None,
            solar_term: None,
            clock_epoch: epoch,
            clock_offset_ms: None,
        }
    }
}

/// 双时钟观察结果（§4）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClockVerdict {
    Normal,
    /// wall 时间倒退超阈值 → 记 clock_step 事件、epoch+1、开新采样窗口
    ClockStep { from: i64, to: i64, new_epoch: u32 },
    /// 迟到读数：照常入账，留痕 lateness，不推进水位线
    Late { lag_ms: i64 },
}

/// 双时钟 + 水位线（纯逻辑，可回放；T3 / T4）
///
/// * wall clock（ts）：业务时间戳
/// * monotonic：水位线 `watermark_ts` 单调不减
/// * `clock_offset_ms = wall − mono` 启动时记录一次
/// * 配置约定 `grace_ms < step_threshold_ms`：乱序迟到（倒退在阈值内、滞后超 grace）记 Late，
///   倒退超阈值才记 ClockStep（T4 / T3）
#[derive(Debug, Clone)]
pub struct ClockTracker {
    pub last_wall_ts: i64,
    pub watermark_ts: i64,
    pub clock_offset_ms: i64,
    pub clock_epoch: u32,
    pub step_threshold_ms: i64,
    pub grace_ms: i64,
    offset_recorded: bool,
}

impl ClockTracker {
    pub fn new(step_threshold_ms: i64, grace_ms: i64) -> Self {
        ClockTracker {
            last_wall_ts: 0,
            watermark_ts: 0,
            clock_offset_ms: 0,
            clock_epoch: 0,
            step_threshold_ms,
            grace_ms,
            offset_recorded: false,
        }
    }

    /// 观察一条读数的时间戳。`mono_ms` 为调用方传入的单调时钟读数（不隐式读时钟，B1）。
    pub fn observe(&mut self, ts: i64, mono_ms: i64) -> ClockVerdict {
        if !self.offset_recorded {
            self.clock_offset_ms = ts - mono_ms;
            self.offset_recorded = true;
        }
        let stepped = self.last_wall_ts != 0 && ts < self.last_wall_ts - self.step_threshold_ms;
        let late = self.watermark_ts != 0 && ts < self.watermark_ts - self.grace_ms;

        if stepped {
            let from = self.last_wall_ts;
            self.clock_epoch += 1;
            self.last_wall_ts = ts; // 新窗口从回拨后的时刻重新起算
            if ts > self.watermark_ts {
                self.watermark_ts = ts;
            }
            return ClockVerdict::ClockStep { from, to: ts, new_epoch: self.clock_epoch };
        }

        if ts > self.last_wall_ts {
            self.last_wall_ts = ts;
        }
        if late {
            // 迟到读数不推进水位线（水位线单调不减），但照常入账
            return ClockVerdict::Late { lag_ms: self.watermark_ts - ts };
        }
        if ts > self.watermark_ts {
            self.watermark_ts = ts;
        }
        ClockVerdict::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_id_shape() {
        assert_eq!(make_reading_id("DF01", "P1", "QR.RA.01", 1765699200000, 0), "DF01|P1|QR.RA.01|1765699200000|0");
    }

    #[test]
    fn t3_clock_rollback_increments_epoch_and_keeps_readings() {
        let mut ck = ClockTracker::new(5_000, 2_000);
        assert_eq!(ck.observe(100_000, 0), ClockVerdict::Normal);
        assert_eq!(ck.observe(101_000, 1_000), ClockVerdict::Normal);
        assert_eq!(ck.watermark_ts, 101_000);
        // 校时回拨 60s
        let v = ck.observe(41_000, 2_000);
        assert_eq!(v, ClockVerdict::ClockStep { from: 101_000, to: 41_000, new_epoch: 1 });
        assert_eq!(ck.clock_epoch, 1);
        // 水位线单调不减
        assert_eq!(ck.watermark_ts, 101_000);
        // 新窗口里的读数：epoch 变了，幂等键不碰撞；时间戳小于水位线 → 记迟到但不丢
        let v2 = ck.observe(42_000, 3_000);
        assert_eq!(v2, ClockVerdict::Late { lag_ms: 59_000 });
        assert_eq!(make_reading_id("DF01", "P1", "QR.RA.01", 42_000, ck.clock_epoch), "DF01|P1|QR.RA.01|42000|1");
        // 小抖动（阈值内）不算跳变
        assert_eq!(ck.observe(40_000, 4_000), ClockVerdict::Late { lag_ms: 61_000 });
    }

    #[test]
    fn t4_late_reading_does_not_advance_watermark() {
        // 约定 grace_ms < step_threshold_ms：乱序迟到不会被误判成时钟跳变
        let mut ck = ClockTracker::new(30_000, 5_000);
        assert_eq!(ck.observe(100_000, 0), ClockVerdict::Normal);
        assert_eq!(ck.observe(120_000, 1_000), ClockVerdict::Normal);
        let v = ck.observe(110_000, 2_000); // 迟到 10s > grace 5s，但倒退 10s < 阈值 30s → Late
        assert_eq!(v, ClockVerdict::Late { lag_ms: 10_000 });
        assert_eq!(ck.watermark_ts, 120_000); // 水位线不动
        // 再来的新读数正常推进
        assert_eq!(ck.observe(130_000, 3_000), ClockVerdict::Normal);
        assert_eq!(ck.watermark_ts, 130_000);
        assert_eq!(ck.clock_offset_ms, 100_000);
        // 倒退超阈值（30s）才判时钟跳变
        assert!(matches!(ck.observe(90_000, 4_000), ClockVerdict::ClockStep { new_epoch: 1, .. }));
    }
}
