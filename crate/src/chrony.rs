//! chrony：多节点时钟偏移（§4 / §2.5 v0.2）
//!
//! 采集点的 `clock_offset_ms` 由本机 chrony（`chronyc tracking`）给出，作为数据质量字段
//! 随读数落盘；偏移超过阈值（默认 1000 ms）的读数标降级（`clock_offset_ms` 保留、不入判据）。
//! `ChronySource` 允许测试注入固定值；系统无 chrony 时返回 `None`（不阻塞、不猜）。

use std::process::Command;

/// 时钟偏移来源
pub trait ClockSource {
    /// 返回本机时钟偏移（ms，正 = 本机快于参考）；无 chrony 返回 None
    fn offset_ms(&self) -> Option<i64>;
}

/// 真实系统 chrony：解析 `chronyc tracking` 输出
#[derive(Debug, Clone, Default)]
pub struct ChronySource {
    /// 允许覆盖 chronyc 路径（测试用；None → PATH 中查找）
    pub program: Option<String>,
}

impl ChronySource {
    pub fn new() -> Self {
        ChronySource { program: None }
    }
    pub fn with_program(p: &str) -> Self {
        ChronySource { program: Some(p.to_string()) }
    }
}

impl ClockSource for ChronySource {
    fn offset_ms(&self) -> Option<i64> {
        let prog = self.program.clone().unwrap_or_else(|| "chronyc".to_string());
        let out = Command::new(&prog).arg("tracking").output().ok()?;
        if !out.status.success() {
            return None;
        }
        parse_chronyc_tracking(&String::from_utf8_lossy(&out.stdout))
    }
}

/// 解析 `chronyc tracking` 的 `System time : 0.000123456 seconds fast of NTP time`
/// 或 `System time : 0.000123456 seconds slow of NTP time`（slow 为负）
pub fn parse_chronyc_tracking(text: &str) -> Option<i64> {
    for line in text.lines() {
        let l = line.trim();
        if !l.to_lowercase().starts_with("system time") {
            continue;
        }
        let (_, rest) = l.split_once(':')?;
        let rest = rest.trim();
        let mut parts = rest.split_whitespace();
        let secs: f64 = parts.next()?.parse().ok()?;
        let ms = (secs * 1000.0).round() as i64;
        // slow = 本机慢于参考 → 偏移为负；fast = 正
        let is_slow = rest.contains("slow");
        return Some(if is_slow { -ms } else { ms });
    }
    None
}

// ------------------------------------------------------------------ NTP 对时状态（12-21：看板顶栏 NTP 徽章）

/// 本机 NTP 对时状态（`GET /api/time` 用；只读探测，失败不猜、不阻塞）
#[derive(Debug, Clone, Default, serde::Serialize, PartialEq)]
pub struct NtpStatus {
    /// 提供的计时服务：chrony / systemd-timesyncd / none
    pub service: String,
    /// 系统时钟是否已与 NTP 同步（`timedatectl NTPSynchronized`；缺 timedatectl 时退回 chrony Leap status）
    pub synced: bool,
    /// 本机相对 NTP 的偏差（ms，正 = 本机快）；无 chrony 为 None
    pub offset_ms: Option<i64>,
    /// chrony stratum（层级）；无则 None
    pub stratum: Option<u32>,
    /// 参考源（chrony Reference ID 的地址部分）；无则 None
    pub reference: Option<String>,
    /// 失败/降级说明（不编造）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 解析 `chronyc tracking` 的 Stratum 与 Reference ID
pub fn parse_chronyc_meta(text: &str) -> (Option<u32>, Option<String>) {
    let mut stratum = None;
    let mut reference = None;
    for line in text.lines() {
        let l = line.trim();
        let lower = l.to_lowercase();
        if lower.starts_with("stratum") {
            if let Some((_, v)) = l.split_once(':') {
                stratum = v.trim().parse::<u32>().ok();
            }
        } else if lower.starts_with("reference id") {
            if let Some((_, v)) = l.split_once(':') {
                let v = v.trim();
                // 形如 `6FE6BDAE (111.230.189.174)`：取括号里的地址；没有括号取整段
                let r = v
                    .split_once('(')
                    .and_then(|(_, rest)| rest.split_once(')'))
                    .map(|(ip, _)| ip.trim().to_string())
                    .unwrap_or_else(|| v.to_string());
                if !r.is_empty() {
                    reference = Some(r);
                }
            }
        }
    }
    (stratum, reference)
}

/// `Leap status : Normal`（chrony 判断已锁定正常，未插入闰秒）
pub fn parse_chronyc_leap_normal(text: &str) -> bool {
    text.lines().any(|l| {
        let low = l.trim().to_lowercase();
        low.starts_with("leap status") && low.contains("normal")
    })
}

/// 探测本机 NTP 状态：优先 chrony（`chronyc tracking`），其次 `timedatectl show -p NTPSynchronized`。
/// 两者都没有/都失败 → `service:"none", synced:false`（不编造已同步）。
pub fn ntp_status() -> NtpStatus {
    // 1) chrony
    let chrony = Command::new("chronyc").arg("tracking").output().ok();
    if let Some(out) = chrony.as_ref().filter(|o| o.status.success()) {
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let offset = parse_chronyc_tracking(&text);
        let (stratum, reference) = parse_chronyc_meta(&text);
        let leap_ok = parse_chronyc_leap_normal(&text);
        // 2) 系统同步标记：timedatectl NTPSynchronized=yes 为准（chrony 锁定时秒级后即 yes）
        let td = Command::new("timedatectl").args(["show", "-p", "NTPSynchronized", "--value"]).output().ok();
        let synced = match td.as_ref().filter(|o| o.status.success()) {
            Some(o) => String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("yes"),
            None => leap_ok && offset.is_some(),
        };
        return NtpStatus {
            service: "chrony".to_string(),
            synced,
            offset_ms: offset,
            stratum,
            reference,
            detail: if synced { None } else { Some("chrony 在跑但 timedatectl NTPSynchronized != yes（尚未锁定或网络不通）".to_string()) },
        };
    }
    // 3) 无 chrony：退回 timedatectl（systemd-timesyncd 等）
    let td = Command::new("timedatectl").args(["show"]).output().ok().filter(|o| o.status.success());
    if let Some(o) = td {
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        let get = |k: &str| -> Option<String> {
            text.lines().find_map(|l| {
                let (kk, v) = l.split_once('=')?;
                if kk.trim() == k { Some(v.trim().to_string()) } else { None }
            })
        };
        let synced = get("NTPSynchronized").map(|v| v.eq_ignore_ascii_case("yes")).unwrap_or(false);
        let ntp_on = get("NTP").map(|v| v.eq_ignore_ascii_case("yes")).unwrap_or(false);
        return NtpStatus {
            service: if ntp_on { "systemd-timesyncd".to_string() } else { "none".to_string() },
            synced,
            offset_ms: None,
            stratum: None,
            reference: None,
            detail: if synced { None } else { Some("timedatectl 报告未同步（NTP 服务未启或服务器不可达）".to_string()) },
        };
    }
    NtpStatus {
        service: "none".to_string(),
        synced: false,
        offset_ms: None,
        stratum: None,
        reference: None,
        detail: Some("本机无 chronyc 与 timedatectl，无法判断 NTP 同步".to_string()),
    }
}

/// 偏移是否超限（默认阈值 1000 ms；显式传入，不读配置时钟）
pub fn is_clock_out_of_limit(offset_ms: i64, limit_ms: i64) -> bool {
    limit_ms > 0 && offset_ms.abs() > limit_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_chronyc_tracking_fast_and_slow() {
        let fast = "Reference ID    : 1A2B3C4D (ntp.example)\nStratum         : 2\nSystem time     : 0.123456 seconds fast of NTP time\nLast offset     : +0.000000 seconds\n";
        assert_eq!(parse_chronyc_tracking(fast), Some(123));
        let slow = "System time     : 0.050000 seconds slow of NTP time\n";
        assert_eq!(parse_chronyc_tracking(slow), Some(-50));
        assert_eq!(parse_chronyc_tracking("no system time line"), None);
    }

    #[test]
    fn parse_chronyc_meta_and_leap() {
        let t = "Reference ID    : 6FE6BDAE (111.230.189.174)\nStratum         : 3\nLeap status     : Normal\n";
        assert_eq!(parse_chronyc_meta(t), (Some(3), Some("111.230.189.174".to_string())));
        assert!(parse_chronyc_leap_normal(t));
        assert!(!parse_chronyc_leap_normal("Leap status : Not synchronised\n"));
        // 无括号 → 原样；无 Stratum → None
        let t2 = "Reference ID    : ABCD\n";
        assert_eq!(parse_chronyc_meta(t2), (None, Some("ABCD".to_string())));
        assert_eq!(parse_chronyc_meta("nothing"), (None, None));
    }

    #[test]
    fn ntp_status_never_panics_and_reports_service() {
        // 测试机可能无 chrony/timedatectl：只要求不 panic，且字段自洽（synced=false 时不得有 offset 假同步）
        let st = ntp_status();
        assert!(["chrony", "systemd-timesyncd", "none"].contains(&st.service.as_str()), "{st:?}");
        if st.service == "none" {
            assert!(!st.synced);
        }
    }

    #[test]
    fn out_of_limit_boundary() {
        assert!(!is_clock_out_of_limit(1000, 1000));
        assert!(is_clock_out_of_limit(1001, 1000));
        assert!(is_clock_out_of_limit(-1001, 1000));
        assert!(!is_clock_out_of_limit(999, 1000));
        // limit_ms <= 0 表示不判超限
        assert!(!is_clock_out_of_limit(99_999, 0));
    }
}
