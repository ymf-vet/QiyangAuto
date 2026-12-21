//! notify：分级推送（§8.2）
//!
//! 分级：○0/◐1 不打扰；▲2 推看板；■3/★3* 立即推手机。
//! * `DryRunNotifier`：只记内存 outbox 不发（默认保守配置）
//! * `WebhookNotifier`：把 `{"channel":"dashboard|phone","suggest":{…}}` POST 到 webhook URL。
//!   v0.1 仅支持 `http://`（std TcpStream 实现，不引 TLS 依赖）；`https://` 端点需本地反代，
//!   返回明确错误而不是静默失败。反代脚本：可参考 `examples/https_proxy.py`（stdlib-only，
//!   `--format wecom` 可把 `{channel,suggest}` 转企微群机器人 text 消息）。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

use crate::core::suggest::Suggest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushChannel {
    /// 不打扰
    None,
    /// 推看板
    Dashboard,
    /// 立即推手机
    Phone,
}

impl PushChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            PushChannel::None => "none",
            PushChannel::Dashboard => "dashboard",
            PushChannel::Phone => "phone",
        }
    }
}

/// 按发布级选推送通道
pub fn channel_for(level_issued: u8) -> PushChannel {
    match level_issued {
        0 | 1 => PushChannel::None,
        2 => PushChannel::Dashboard,
        _ => PushChannel::Phone,
    }
}

pub trait Notifier: Send + Sync {
    fn send(&self, s: &Suggest) -> Result<PushChannel, String>;
}

/// dry-run：只记不发（默认保守配置；验证后转常态自动推）
#[derive(Default)]
pub struct DryRunNotifier {
    pub outbox: Mutex<Vec<Suggest>>,
}

impl Notifier for DryRunNotifier {
    fn send(&self, s: &Suggest) -> Result<PushChannel, String> {
        let ch = channel_for(s.level_group_issued);
        if ch != PushChannel::None {
            self.outbox.lock().map_err(|e| e.to_string())?.push(s.clone());
        }
        Ok(ch)
    }
}

/// 极简 HTTP POST（仅 `http://`）：返回 HTTP 状态码。
/// 限制：不支持 TLS / 重定向 / chunked 响应解析（只看状态行，够 webhook 判断成败）。
pub fn http_post_json(url: &str, body: &str, timeout_ms: u64) -> Result<u16, String> {
    let rest = match url.strip_prefix("http://") {
        Some(r) => r,
        None => {
            if url.starts_with("https://") {
                return Err("https 需本地反代（仅支持 http://，不引 TLS 依赖；本地反代示例：http://127.0.0.1:8788/ → https 上游）".to_string());
            }
            return Err(format!("不支持的 webhook URL: {url}（需要 http://host[:port]/path）"));
        }
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if hostport.is_empty() {
        return Err(format!("webhook URL 缺少主机: {url}"));
    }
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| format!("webhook 端口非法: {p}"))?),
        None => (hostport, 80u16),
    };
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let addr = format!("{host}:{port}");
    let sock = addr
        .to_socket_addrs()
        .map_err(|e| format!("解析 {addr} 失败: {e}"))?
        .next()
        .ok_or_else(|| format!("解析 {addr} 无地址"))?;
    let mut stream = TcpStream::connect_timeout(&sock, timeout).map_err(|e| format!("连接 {addr} 失败: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.as_bytes().len(),
        body
    );
    stream.write_all(req.as_bytes()).map_err(|e| format!("发送失败: {e}"))?;
    let _ = stream.flush();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 64 * 1024 || buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break; // 状态行 + 头已够
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| "webhook 响应无有效状态行".to_string())?;
    Ok(status)
}

/// 真实 webhook 推送（v0.1：仅 http://）
pub struct WebhookNotifier {
    pub url: String,
    pub timeout_ms: u64,
    pub outbox: Mutex<Vec<Suggest>>,
}

impl WebhookNotifier {
    pub fn new(url: &str) -> Self {
        WebhookNotifier { url: url.to_string(), timeout_ms: 2000, outbox: Mutex::new(Vec::new()) }
    }
}

impl Notifier for WebhookNotifier {
    fn send(&self, s: &Suggest) -> Result<PushChannel, String> {
        let ch = channel_for(s.level_group_issued);
        if ch == PushChannel::None {
            return Ok(ch);
        }
        let payload = serde_json::json!({ "channel": ch.as_str(), "suggest": s });
        let body = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        let status = http_post_json(&self.url, &body, self.timeout_ms)?;
        if !(200..300).contains(&status) {
            return Err(format!("webhook 返回 HTTP {status}"));
        }
        self.outbox.lock().map_err(|e| e.to_string())?.push(s.clone());
        Ok(ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract;
    use crate::core::decide;
    use crate::core::suggest::{build_suggest, MeasureContext};
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn channel_by_level() {
        assert_eq!(channel_for(0), PushChannel::None);
        assert_eq!(channel_for(1), PushChannel::None);
        assert_eq!(channel_for(2), PushChannel::Dashboard);
        assert_eq!(channel_for(3), PushChannel::Phone);
        assert_eq!(channel_for(4), PushChannel::Phone);
    }

    #[test]
    fn dry_run_records_only_actionable() {
        let n = DryRunNotifier::default();
        // EX-02 全 0 级 → 不打扰
        let c2 = contract::cases().get("EX-02").unwrap();
        let s2 = build_suggest(&decide::compute(c2), c2, &MeasureContext::air(), "d2", 0, "APPROVED", "single", None);
        assert_eq!(n.send(&s2).unwrap(), PushChannel::None);
        // EX-01 ■3 → 推手机
        let c1 = contract::cases().get("EX-01").unwrap();
        let s1 = build_suggest(&decide::compute(c1), c1, &MeasureContext::air(), "d1", 0, "APPROVED", "single", None);
        assert_eq!(n.send(&s1).unwrap(), PushChannel::Phone);
        assert_eq!(n.outbox.lock().unwrap().len(), 1);
    }

    #[test]
    fn webhook_posts_only_actionable_and_reports_status() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        let server = std::thread::spawn(move || {
            // 只应收到一次 POST（EX-01 Phone）；EX-02 为 0 级不打扰
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    match s.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            let text = String::from_utf8_lossy(&buf);
                            if let Some(p) = text.find("\r\n\r\n") {
                                let head = &text[..p];
                                let cl = head
                                    .lines()
                                    .find_map(|l| l.strip_prefix("Content-Length: ").or_else(|| l.strip_prefix("content-length: ")))
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                                    .unwrap_or(0);
                                if buf.len() >= p + 4 + cl {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let _ = tx.send(text);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });

        let notifier = WebhookNotifier::new(&format!("http://{addr}/hook"));
        // 0 级 → 不打扰，不发请求
        let c2 = contract::cases().get("EX-02").unwrap();
        let s2 = build_suggest(&decide::compute(c2), c2, &MeasureContext::air(), "d2", 0, "DRAFT", "single", None);
        assert_eq!(notifier.send(&s2).unwrap(), PushChannel::None);

        // ■3 → 发请求
        let c1 = contract::cases().get("EX-01").unwrap();
        let s1 = build_suggest(&decide::compute(c1), c1, &MeasureContext::air(), "d1", 0, "APPROVED", "single", None);
        assert_eq!(notifier.send(&s1).unwrap(), PushChannel::Phone);
        assert_eq!(notifier.outbox.lock().unwrap().len(), 1);

        let req = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        server.join().unwrap();
        assert!(req.starts_with("POST /hook HTTP/1.1\r\n"), "{req}");
        assert!(req.contains("\"channel\":\"phone\""), "{req}");
        assert!(req.contains("\"decision_id\":\"d1\""), "{req}");
    }

    #[test]
    fn webhook_rejects_https_with_clear_error() {
        let n = WebhookNotifier::new("https://example.com/hook");
        let c1 = contract::cases().get("EX-01").unwrap();
        let s1 = build_suggest(&decide::compute(c1), c1, &MeasureContext::air(), "d1", 0, "APPROVED", "single", None);
        let err = n.send(&s1).unwrap_err();
        assert!(err.contains("https"), "{err}");
        assert!(n.outbox.lock().unwrap().is_empty());
    }
}
