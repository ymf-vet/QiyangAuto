//! coap：CoAP ingestor（UDP，受限设备直连，§2.5 v0.2 可选）
//!
//! RFC 7252 最小子集：CON / NON 的 POST 到 `/events`（payload = 与 HTTP POST /events 相同的
//! Reading JSON 单条或数组），回带相同 Token 的 ACK（2.04 Changed）；不实现 Block / 重传 /
//! 观察。绑定 `udp_addr`（如 127.0.0.1:5683）后每条报文送进同一个 `ingest_fn` 回调，
//! 由 `serve` 复用 HTTP 的「入库 + 管线判级 + 推送 + 广播」逻辑。

use std::net::UdpSocket;
use std::sync::Arc;

pub const COAP_PORT: u16 = 5683;

/// 解析后的 CoAP 请求
#[derive(Debug, Clone, PartialEq)]
pub struct CoapRequest {
    pub version: u8,
    pub msg_type: u8,
    pub code: u8,
    pub message_id: u16,
    pub token: Vec<u8>,
    pub options: Vec<(u16, Vec<u8>)>,
    pub payload: Vec<u8>,
}

impl CoapRequest {
    /// 是否为 POST（0x02）或 PUT（0x03）
    pub fn is_write(&self) -> bool {
        self.code == 0x02 || self.code == 0x03
    }
    /// 取 Uri-Path 选项（option number 11）拼接成的路径，如 "/events"
    pub fn uri_path(&self) -> String {
        let segs: Vec<String> = self
            .options
            .iter()
            .filter(|(n, _)| *n == 11)
            .map(|(_, v)| String::from_utf8_lossy(v).to_string())
            .collect();
        format!("/{}", segs.join("/"))
    }
}

/// 解析 CoAP 报文；返回 None 表示格式非法
pub fn parse_request(bytes: &[u8]) -> Option<CoapRequest> {
    if bytes.len() < 4 {
        return None;
    }
    let b0 = bytes[0];
    let version = b0 >> 6;
    if version != 1 {
        return None;
    }
    let msg_type = (b0 >> 4) & 0x03;
    let tkl = (b0 & 0x0f) as usize;
    if tkl > 8 || bytes.len() < 4 + tkl {
        return None;
    }
    let code = bytes[1];
    let message_id = ((bytes[2] as u16) << 8) | bytes[3] as u16;
    let token = bytes[4..4 + tkl].to_vec();
    let mut pos = 4 + tkl;
    let mut options: Vec<(u16, Vec<u8>)> = Vec::new();
    let mut prev_opt = 0u16;
    let mut payload = Vec::new();
    while pos < bytes.len() {
        let byte = bytes[pos];
        if byte == 0xff {
            payload = bytes[pos + 1..].to_vec();
            break;
        }
        pos += 1;
        let mut delta = (byte >> 4) as u16;
        let mut len = (byte & 0x0f) as usize;
        if delta == 13 {
            delta = *bytes.get(pos)? as u16 + 13;
            pos += 1;
        } else if delta == 14 {
            delta = (((*bytes.get(pos)? as u16) << 8) | *bytes.get(pos + 1)? as u16) + 269;
            pos += 2;
        }
        if len == 13 {
            len = *bytes.get(pos)? as usize + 13;
            pos += 1;
        } else if len == 14 {
            len = (((*bytes.get(pos)? as usize) << 8) | *bytes.get(pos + 1)? as usize) + 269;
            pos += 2;
        }
        let opt_no = prev_opt + delta;
        let val = bytes.get(pos..pos + len)?.to_vec();
        pos += len;
        options.push((opt_no, val));
        prev_opt = opt_no;
    }
    Some(CoapRequest { version, msg_type, code, message_id, token, options, payload })
}

fn encode_opt_delta_len(delta: u16, len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let d_nib = if delta < 13 {
        delta as u8
    } else if delta < 269 {
        13
    } else {
        14
    };
    let l_nib = if len < 13 {
        len as u8
    } else if len < 269 {
        13
    } else {
        14
    };
    out.push((d_nib << 4) | l_nib);
    if d_nib == 13 {
        out.push((delta - 13) as u8);
    } else if d_nib == 14 {
        out.extend_from_slice(&(delta - 269).to_be_bytes());
    }
    if l_nib == 13 {
        out.push((len - 13) as u8);
    } else if l_nib == 14 {
        out.extend_from_slice(&((len - 269) as u16).to_be_bytes());
    }
    out
}

/// 编码一条响应（ACK 或 NON；code 如 2.04 = 0x44）；note: `encode_opt_delta_len` 保留给带选项的响应/请求扩展用
#[allow(dead_code)]
fn _keep_opt_helper() { let _ = encode_opt_delta_len(11, 6); }

/// 编码一条响应（ACK 或 NON；code 如 2.04 = 0x44）
pub fn encode_response(msg_type: u8, code: u8, message_id: u16, token: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0x40 | ((msg_type & 0x03) << 4) | ((token.len() as u8) & 0x0f));
    out.push(code);
    out.extend_from_slice(&message_id.to_be_bytes());
    out.extend_from_slice(token);
    out
}

/// 请求的响应 msg_type：CON → ACK(2)，NON → NON(1)
fn response_type(req: &CoapRequest) -> u8 {
    if req.msg_type == 0 {
        2
    } else {
        1
    }
}

/// 阻塞运行 UDP 服务；`on_payload(payload_bytes) -> Result<usize, String>` 返回入库条数
pub fn serve_udp<F>(addr: &str, on_payload: F) -> std::io::Result<()>
where
    F: Fn(&[u8]) -> Result<usize, String> + Send + Sync + 'static,
{
    let socket = UdpSocket::bind(addr)?;
    let socket = Arc::new(socket);
    let f = Arc::new(on_payload);
    let mut buf = [0u8; 4096];
    loop {
        let Ok((n, peer)) = socket.recv_from(&mut buf) else { continue };
        let data = &buf[..n];
        match parse_request(data) {
            Some(req) if req.is_write() && req.uri_path() == "/events" => {
                match f(&req.payload) {
                    Ok(_count) => {
                        let resp = encode_response(response_type(&req), 0x44, req.message_id, &req.token);
                        let _ = socket.send_to(&resp, peer);
                    }
                    Err(_) => {
                        let resp = encode_response(response_type(&req), 0x80, req.message_id, &req.token); // 4.00
                        let _ = socket.send_to(&resp, peer);
                    }
                }
            }
            Some(req) => {
                let resp = encode_response(response_type(&req), 0x84, req.message_id, &req.token); // 4.04
                let _ = socket.send_to(&resp, peer);
            }
            None => {}
        }
    }
}

/// 客户端侧（测试/mock 设备用）：构造 POST /events 请求
pub fn encode_post_events(message_id: u16, token: &[u8], payload: &[u8], confirmable: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0x40 | if confirmable { 0x00 } else { 0x10 } | ((token.len() as u8) & 0x0f));
    out.push(0x02); // POST
    out.extend_from_slice(&message_id.to_be_bytes());
    out.extend_from_slice(token);
    // option 11 (Uri-Path) = "events"：delta 11, len 6 → 单字节
    out.push((11 << 4) | 6);
    out.extend_from_slice(b"events");
    out.push(0xff);
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coap_roundtrip_post_events_and_options() {
        let frame = encode_post_events(0x1234, b"tok", br#"{"value":1}"#, true);
        let req = parse_request(&frame).unwrap();
        assert_eq!((req.version, req.msg_type, req.code), (1, 0, 2));
        assert_eq!(req.message_id, 0x1234);
        assert_eq!(req.token, b"tok".to_vec());
        assert_eq!(req.uri_path(), "/events");
        assert!(req.is_write());
        assert_eq!(req.payload, br#"{"value":1}"#.to_vec());
        // 响应：ACK + 2.04 + 回带 token
        let resp = encode_response(2, 0x44, req.message_id, &req.token);
        assert_eq!(resp, vec![0x63, 0x44, 0x12, 0x34, b't', b'o', b'k']); // ver1 + T=ACK(2) + TKL=3
        // 非 CON 请求 → 响应用 NON
        let non = parse_request(&encode_post_events(1, b"", b"x", false)).unwrap();
        assert_eq!(non.msg_type, 1);
    }

    #[test]
    fn coap_bad_version_and_long_option() {
        assert!(parse_request(&[0x00, 0x02, 0x00, 0x01]).is_none()); // version 0
        assert!(parse_request(&[0x40, 0x02]).is_none()); // 太短
        // 长选项：delta 13（Uri-Path=11 不够，这里用另一条选项编号 20 → 需要 delta 20 → nibble 13 + ext 7）
        let mut frame = vec![0x40, 0x02, 0x00, 0x01, (13 << 4) | 1, 20 - 13, b'x'];
        let req = parse_request(&frame).unwrap();
        assert_eq!(req.options, vec![(20, b"x".to_vec())]);
        frame.push(0xff);
        assert_eq!(parse_request(&frame).unwrap().payload, Vec::<u8>::new());
    }

    #[test]
    fn coap_udp_service_answers_ping_and_posts() {
        use std::sync::mpsc;
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = sock.local_addr().unwrap().to_string();
        drop(sock);
        let addr_for_thread = addr.clone();
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let _ = serve_udp(&addr_for_thread, move |payload| {
                let _ = tx.send(payload.to_vec());
                Ok(1)
            });
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
        let frame = encode_post_events(7, b"ab", br#"[{"a":1}]"#, true);
        client.send_to(&frame, &addr).unwrap();
        let mut buf = [0u8; 64];
        let (n, _) = client.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[0x62, 0x44, 0x00, 0x07, b'a', b'b']); // ver1 + T=ACK(2) + TKL=2
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), br#"[{"a":1}]"#.to_vec());
        // 未知路径 → 4.04
        let bad = {
            let mut f = vec![0x40, 0x02, 0x00, 0x09];
            f.push((11 << 4) | 3);
            f.extend_from_slice(b"foo");
            f
        };
        client.send_to(&bad, &addr).unwrap();
        let (n, _) = client.recv_from(&mut buf).unwrap();
        assert_eq!(buf[1], 0x84);
        assert!(n >= 4);
    }
}
