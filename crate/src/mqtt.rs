//! mqtt：MQTT 3.1.1 最小客户端（§2.5 v0.2 多节点汇聚）
//!
//! 只做「订阅收数」所需的最小子集，无 TLS、无 QoS2 重发：
//!   * CONNECT / CONNACK / SUBSCRIBE / SUBACK / PUBLISH(QoS0→0, QoS1→PUBACK) / PINGREQ/PINGRESP / DISCONNECT
//!   * 可变长剩余长度编码；主题通配 + / #
//!   * 主题约定 `qiyang/<site_id>/<point_id>/<code>`（可在 config.toml `[mqtt] topic_root` 改，缺省 `qiyang`）
//!   * payload：数字（`"30.5"`）或 JSON `{"value":30.5,"ts":1784093340000,"epoch":0,"unit":"℃"}`
//!     （ts 缺省用接收时刻；epoch 缺省 0）
//!
//! 本模块分两层：纯函数 `encode_*` / `decode_*` / `topic_to_reading` 可直接单测；
//! `MqttClient` 用 std `TcpStream` 做最小 IO（broker 不可达时返回错误，由调用方决定重连）。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::Value;

use crate::ingest::Reading;

pub const DEFAULT_TOPIC_ROOT: &str = "qiyang";

// ------------------------------------------------------------------ 编解码

pub fn encode_remaining_length(mut len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut byte = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if len == 0 {
            break;
        }
    }
    out
}

pub fn decode_remaining_length(bytes: &[u8], pos: &mut usize) -> Option<usize> {
    let mut mult = 1usize;
    let mut value = 0usize;
    for i in 0..4 {
        let b = *bytes.get(*pos + i)?;
        value += ((b & 0x7f) as usize) * mult;
        if b & 0x80 == 0 {
            *pos += i + 1;
            return Some(value);
        }
        mult *= 128;
    }
    None
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn read_str(buf: &[u8], pos: &mut usize) -> Option<String> {
    let hi = *buf.get(*pos)? as usize;
    let lo = *buf.get(*pos + 1)? as usize;
    let len = hi * 256 + lo;
    *pos += 2;
    let end = *pos + len;
    let s = String::from_utf8(buf.get(*pos..end)?.to_vec()).ok()?;
    *pos = end;
    Some(s)
}

/// CONNECT（clean session = 1，keepalive 秒，无 will）
pub fn encode_connect(client_id: &str, keepalive_s: u16) -> Vec<u8> {
    let mut body = Vec::new();
    push_str(&mut body, "MQTT"); // protocol name
    body.push(4); // protocol level 3.1.1
    body.push(0x02); // clean session
    body.extend_from_slice(&keepalive_s.to_be_bytes());
    push_str(&mut body, client_id);
    let mut out = vec![0x10];
    out.extend_from_slice(&encode_remaining_length(body.len()));
    out.extend_from_slice(&body);
    out
}

/// SUBSCRIBE（packet id + 若干 (filter, qos)；QoS 用 1）
pub fn encode_subscribe(packet_id: u16, filters: &[&str], qos: u8) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&packet_id.to_be_bytes());
    for f in filters {
        push_str(&mut body, f);
        body.push(qos.min(1));
    }
    let mut out = vec![0x82];
    out.extend_from_slice(&encode_remaining_length(body.len()));
    out.extend_from_slice(&body);
    out
}

/// PUBLISH（客户端侧测试/mock 用；QoS 0 或 1，带 packet_id 时 QoS1）
pub fn encode_publish(topic: &str, payload: &[u8], packet_id: Option<u16>) -> Vec<u8> {
    let mut body = Vec::new();
    push_str(&mut body, topic);
    if let Some(id) = packet_id {
        body.extend_from_slice(&id.to_be_bytes());
    }
    body.extend_from_slice(payload);
    let first = 0x30 | if packet_id.is_some() { 0x02 } else { 0x00 };
    let mut out = vec![first];
    out.extend_from_slice(&encode_remaining_length(body.len()));
    out.extend_from_slice(&body);
    out
}

pub fn encode_puback(packet_id: u16) -> Vec<u8> {
    vec![0x40, 0x02, (packet_id >> 8) as u8, (packet_id & 0xff) as u8]
}

pub fn encode_pingreq() -> Vec<u8> {
    vec![0xC0, 0x00]
}

pub fn encode_disconnect() -> Vec<u8> {
    vec![0xE0, 0x00]
}

pub fn encode_connack(session_present: bool, code: u8) -> Vec<u8> {
    vec![0x20, 0x02, session_present as u8, code]
}

pub fn encode_suback(packet_id: u16, granted: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&packet_id.to_be_bytes());
    body.extend_from_slice(granted);
    let mut out = vec![0x90];
    out.extend_from_slice(&encode_remaining_length(body.len()));
    out.extend_from_slice(&body);
    out
}

/// 解析后的一帧（只关心订阅端会收到/发送的几种）
#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    ConnAck { return_code: u8 },
    SubAck { packet_id: u16, granted: Vec<u8> },
    Publish { topic: String, payload: Vec<u8>, packet_id: Option<u16>, qos: u8 },
    PingReq,
    PingResp,
    PubAck(u16),
    Disconnect,
    Other(u8),
}

/// 解析一帧：输入为完整帧（固定头 + 剩余长度字节 + body）；返回 (packet, 消耗字节数)
pub fn decode_packet(bytes: &[u8]) -> Option<(Packet, usize)> {
    let first = *bytes.first()?;
    let mut pos = 1usize;
    let rem = decode_remaining_length(bytes, &mut pos)?;
    let end = pos + rem;
    if bytes.len() < end {
        return None;
    }
    let body = &bytes[pos..end];
    let ptype = first >> 4;
    let pkt = match ptype {
        2 => {
            let rc = *body.get(1)?;
            Packet::ConnAck { return_code: rc }
        }
        3 => {
            let qos = (first >> 1) & 0x03;
            let mut p = 0usize;
            let topic = read_str(body, &mut p)?;
            let packet_id = if qos > 0 {
                let id = ((*body.get(p)? as u16) << 8) | (*body.get(p + 1)? as u16);
                p += 2;
                Some(id)
            } else {
                None
            };
            Packet::Publish { topic, payload: body.get(p..)?.to_vec(), packet_id, qos }
        }
        4 => {
            let id = ((*body.first()? as u16) << 8) | (*body.get(1)? as u16);
            Packet::PubAck(id)
        }
        9 => {
            let id = ((*body.first()? as u16) << 8) | (*body.get(1)? as u16);
            Packet::SubAck { packet_id: id, granted: body.get(2..).unwrap_or(&[]).to_vec() }
        }
        12 => Packet::PingReq,
        13 => Packet::PingResp,
        14 => Packet::Disconnect,
        n => Packet::Other(n),
    };
    Some((pkt, end))
}

/// MQTT 通配匹配：`+` 单层、`#` 末尾多层
pub fn topic_matches(filter: &str, topic: &str) -> bool {
    let f: Vec<&str> = filter.split('/').collect();
    let t: Vec<&str> = topic.split('/').collect();
    let mut i = 0;
    while i < f.len() {
        if f[i] == "#" {
            return i == f.len() - 1;
        }
        if i >= t.len() {
            return false;
        }
        if f[i] != "+" && f[i] != t[i] {
            return false;
        }
        i += 1;
    }
    i == t.len()
}

// ------------------------------------------------------------------ 主题 → Reading

#[derive(Debug, Clone, PartialEq)]
pub struct TopicReading {
    pub site_id: String,
    pub point_id: String,
    pub code: String,
}

/// 解析 `{root}/{site}/{point}/{code}`（root 缺省 `qiyang`）；不匹配返回 None
pub fn parse_topic(topic: &str, root: &str) -> Option<TopicReading> {
    let parts: Vec<&str> = topic.split('/').collect();
    let root_parts: Vec<&str> = root.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < root_parts.len() + 3 {
        return None;
    }
    if parts[..root_parts.len()] != root_parts[..] {
        return None;
    }
    let rest = &parts[root_parts.len()..];
    if rest.len() != 3 || rest.iter().any(|s| s.is_empty()) {
        return None;
    }
    Some(TopicReading { site_id: rest[0].to_string(), point_id: rest[1].to_string(), code: rest[2].to_string() })
}

/// payload → Reading：数字字符串或 JSON `{value, ts?, epoch?, unit?, clock_offset_ms?}`
pub fn topic_to_reading(
    topic: &str,
    root: &str,
    payload: &[u8],
    recv_ts: i64,
    clock_offset_ms: Option<i64>,
) -> Result<Reading, String> {
    let tr = parse_topic(topic, root).ok_or_else(|| format!("主题不符合约定 {{root}}/site/point/code: {topic}"))?;
    let text = String::from_utf8_lossy(payload).trim().to_string();
    let (value, ts, epoch, unit, off) = if text.starts_with('{') {
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("payload JSON 非法: {e}"))?;
        let value = v.get("value").and_then(|x| x.as_f64()).ok_or("payload 缺 value")?;
        let ts = v.get("ts").and_then(|x| x.as_i64()).unwrap_or(recv_ts);
        let epoch = v.get("epoch").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        let unit = v.get("unit").and_then(|x| x.as_str()).map(|s| s.to_string());
        let off = v.get("clock_offset_ms").and_then(|x| x.as_i64()).or(clock_offset_ms);
        (value, ts, epoch, unit, off)
    } else {
        let value: f64 = text.parse().map_err(|_| format!("payload 不是数字也不是 JSON: {text:?}"))?;
        (value, recv_ts, 0u32, None, clock_offset_ms)
    };
    let mut r = Reading::sample(&tr.site_id, &tr.point_id, &tr.code, ts, value, epoch);
    r.unit = unit;
    r.clock_offset_ms = off;
    Ok(r)
}

// ------------------------------------------------------------------ 最小客户端 IO

pub struct MqttClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl MqttClient {
    /// 连接 broker 并完成 CONNECT/CONNACK
    pub fn connect(addr: &str, client_id: &str, keepalive_s: u16, timeout: Duration) -> Result<Self, String> {
        let stream = TcpStream::connect(addr).map_err(|e| format!("连接 broker 失败 {addr}: {e}"))?;
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let mut c = MqttClient { stream, buf: Vec::new() };
        c.write_all(&encode_connect(client_id, keepalive_s))?;
        match c.read_packet()? {
            Some(Packet::ConnAck { return_code: 0 }) => Ok(c),
            Some(Packet::ConnAck { return_code }) => Err(format!("broker 拒绝连接 return_code={return_code}")),
            other => Err(format!("未收到 CONNACK: {other:?}")),
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.stream.write_all(bytes).map_err(|e| format!("写失败: {e}"))?;
        self.stream.flush().map_err(|e| e.to_string())
    }

    pub fn subscribe(&mut self, packet_id: u16, filters: &[&str]) -> Result<(), String> {
        self.write_all(&encode_subscribe(packet_id, filters, 1))?;
        match self.read_packet()? {
            Some(Packet::SubAck { packet_id: pid, .. }) if pid == packet_id => Ok(()),
            other => Err(format!("未收到 SUBACK: {other:?}")),
        }
    }

    /// 读一帧；超时返回 Ok(None)
    pub fn read_packet(&mut self) -> Result<Option<Packet>, String> {
        loop {
            if let Some((pkt, used)) = decode_packet(&self.buf) {
                self.buf.drain(..used);
                return Ok(Some(pkt));
            }
            let mut tmp = [0u8; 4096];
            match self.stream.read(&mut tmp) {
                Ok(0) => return Ok(None),
                Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                    return Ok(None)
                }
                Err(e) => return Err(format!("读失败: {e}")),
            }
        }
    }

    /// 确认 QoS1 发布
    pub fn puback(&mut self, packet_id: u16) -> Result<(), String> {
        self.write_all(&encode_puback(packet_id))
    }

    pub fn ping(&mut self) -> Result<(), String> {
        self.write_all(&encode_pingreq())
    }

    pub fn disconnect(&mut self) {
        let _ = self.write_all(&encode_disconnect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_length_roundtrip_and_bounds() {
        for len in [0usize, 1, 127, 128, 16_383, 16_384, 2_097_151] {
            let enc = encode_remaining_length(len);
            let mut pos = 0;
            assert_eq!(decode_remaining_length(&enc, &mut pos), Some(len), "len={len}");
            assert_eq!(pos, enc.len());
        }
    }

    #[test]
    fn packets_encode_decode_roundtrip() {
        // CONNECT → 固定头 0x10，协议名 MQTT
        let c = encode_connect("auto_env_test", 30);
        assert_eq!(c[0], 0x10);
        assert_eq!(&c[4..8], b"MQTT"); // 固定头(1)+剩余长度(1)+长度(2) 之后是协议名
        // PUBLISH QoS1 → 解码
        let p = encode_publish("qiyang/DF01/P1/QR.RA.01", br#"{"value":30.5}"#, Some(7));
        let (pkt, used) = decode_packet(&p).unwrap();
        assert_eq!(used, p.len());
        assert_eq!(pkt, Packet::Publish { topic: "qiyang/DF01/P1/QR.RA.01".into(), payload: br#"{"value":30.5}"#.into(), packet_id: Some(7), qos: 1 });
        // PUBACK
        let (pkt, _) = decode_packet(&encode_puback(7)).unwrap();
        assert_eq!(pkt, Packet::PubAck(7));
        // SUBACK
        let (pkt, _) = decode_packet(&encode_suback(9, &[1])).unwrap();
        assert_eq!(pkt, Packet::SubAck { packet_id: 9, granted: vec![1] });
        // PINGREQ
        assert_eq!(decode_packet(&encode_pingreq()).unwrap().0, Packet::PingReq);
    }

    #[test]
    fn topic_wildcards() {
        assert!(topic_matches("qiyang/+/+/+", "qiyang/DF01/P1/QR.RA.01"));
        assert!(topic_matches("qiyang/#", "qiyang/DF01/P1/QR.RA.01"));
        assert!(topic_matches("#", "qiyang"));
        assert!(!topic_matches("qiyang/+/+", "qiyang/DF01/P1/QR.RA.01"));
        assert!(!topic_matches("qiyang/DF01/+", "qiyang/DF02/P1/QR.RA.01"));
        assert!(topic_matches("qiyang/#", "qiyang/DF01/+")); // 主题里的 + 是普通字符，不是通配
    }

    #[test]
    fn topic_to_reading_numeric_and_json() {
        let r = topic_to_reading("qiyang/DF01/P1/QR.RA.01", "qiyang", b"30.5", 1_000, Some(12)).unwrap();
        assert_eq!((r.site_id.as_str(), r.point_id.as_str(), r.code.as_str()), ("DF01", "P1", "QR.RA.01"));
        assert_eq!((r.value, r.ts, r.clock_epoch, r.clock_offset_ms), (30.5, 1_000, 0, Some(12)));
        let r2 = topic_to_reading(
            "qiyang/DF02/P2/QT.TA.01",
            "qiyang",
            br#"{"value":28.1,"ts":1784093340000,"epoch":2,"unit":"C","clock_offset_ms":-400}"#,
            1_000,
            None,
        )
        .unwrap();
        assert_eq!((r2.value, r2.ts, r2.clock_epoch), (28.1, 1_784_093_340_000, 2));
        assert_eq!(r2.unit.as_deref(), Some("C"));
        assert_eq!(r2.clock_offset_ms, Some(-400));
        // 自定义 root 与前缀不符
        assert!(topic_to_reading("other/DF01/P1/QR.RA.01", "qiyang", b"1", 0, None).is_err());
        assert!(topic_to_reading("qiyang/DF01/P1/QR.RA.01", "qiyang", b"abc", 0, None).is_err());
        assert!(parse_topic("qiyang/DF01/P1", "qiyang").is_none());
    }
}
