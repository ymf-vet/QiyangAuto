//! weather：Open-Meteo 气象参考项（§2.4 / v0.2 气象融入参考项）
//!
//! 气象 API 是拉取式（poll）不是推流：定时拉 Open-Meteo → 转成统一 `Reading`（`source=model`,
//! `point_id=WX`）→ 落库。**只作边界与参考项，不直接进判据层**（判据只用现场实测 `source=sensor`；
//! 气象模型 RMSE ~1.8℃，只用于看板参考 / 趋势外推背景）。
//!
//! 网络：仍只用 `http://`（std TcpStream，不引 TLS）。Open-Meteo 真实地址是 https，
//! 生产上通过 `--weather-base` 指向本地反代（如 `http://127.0.0.1:8081`），或直接传带参数 URL。
//! 解析函数 `parse_open_meteo` 是纯函数，可离线单测。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

use crate::ingest::Reading;
use crate::store;

pub const WX_POINT: &str = "WX";
pub const CODE_T2M: &str = "WX.T2M";
pub const CODE_RH: &str = "WX.RH";
pub const CODE_WSPD: &str = "WX.WSPD";
pub const CODE_RAD: &str = "WX.RAD";

/// 构造 Open-Meteo 请求 URL（current 字段：temperature_2m / relative_humidity_2m / wind_speed_10m / shortwave_radiation）
///
/// **timezone 固定为 UTC**：Open-Meteo 的 `current.time` 是按请求的 `timezone` 返回的本地钟面时间
/// （无时区后缀），而 `parse_open_meteo` 按 UTC 解释它。若请求 `Asia/Shanghai`，epoch 会整体偏 +8h
/// （12-21 板上内置 weather 线程实测：14:45 的实况写成 22:45 的 ts）。固定请求 UTC 后 epoch 无歧义，
/// 与 fetch_om.sh 的换算一致；`tz` 参数保留只为兼容 config `[weather] tz` / CLI `--tz` 的签名与显示。
pub fn build_url(base: &str, lat: f64, lon: f64, _tz: &str) -> String {
    let base = base.trim_end_matches('/');
    format!(
        "{base}/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,relative_humidity_2m,wind_speed_10m,shortwave_radiation&timezone=UTC"
    )
}

/// 解析 Open-Meteo JSON：
/// `{"current":{"time":"2026-07-15T13:30","temperature_2m":30.1,"relative_humidity_2m":80,"wind_speed_10m":1.2,"shortwave_radiation":300}}`
/// 返回 (epoch_ms（按 UTC 本地时间解释，即 `time` 无时区后缀时按 UTC 处理）, [(code, value)])
pub fn parse_open_meteo(json: &str) -> Result<(i64, Vec<(&'static str, f64)>), String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Open-Meteo JSON 非法: {e}"))?;
    let cur = v.get("current").or_else(|| v.get("current_weather")).ok_or("缺少 current 对象")?;
    let time_s = cur.get("time").and_then(|t| t.as_str()).ok_or("current.time 缺失")?;
    let ts = parse_iso_minute(time_s).ok_or_else(|| format!("current.time 无法解析: {time_s}"))?;
    let mut out = Vec::new();
    for (key, code) in [
        ("temperature_2m", CODE_T2M),
        ("relative_humidity_2m", CODE_RH),
        ("wind_speed_10m", CODE_WSPD),
        ("shortwave_radiation", CODE_RAD),
    ] {
        if let Some(val) = cur.get(key).and_then(|x| x.as_f64()) {
            out.push((code, val));
        }
    }
    if out.is_empty() {
        return Err("current 中没有任何可用气象字段".to_string());
    }
    Ok((ts, out))
}

/// `YYYY-MM-DDTHH:MM[:SS]`（按 UTC）→ epoch ms
pub fn parse_iso_minute(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let m: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    let time = time.trim_end_matches('Z');
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mm: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let days = days_from_civil(y, m as i64, day as i64);
    Some(days * 86_400_000 + (hh * 3600 + mm * 60 + sec) * 1000)
}

/// 公历日期 → 1970-01-01 起天数（Howard Hinnant）
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 把解析结果转成参考气象 Reading（source=model，medium=air，point=WX）
pub fn readings_from_weather(site_id: &str, ts: i64, items: &[(&str, f64)], clock_offset_ms: Option<i64>) -> Vec<Reading> {
    items
        .iter()
        .map(|(code, val)| {
            let mut r = Reading::sample(site_id, WX_POINT, code, ts, *val, 0);
            r.source = "model".to_string();
            r.clock_offset_ms = clock_offset_ms;
            r
        })
        .collect()
}

/// 把气象参考读数写入库（幂等；不动水位线——气象是参考项，不参与主读数时钟）
pub fn store_weather(conn: &rusqlite::Connection, site_id: &str, ts: i64, items: &[(&str, f64)]) -> Result<usize, String> {
    let mut n = 0usize;
    for r in readings_from_weather(site_id, ts, items, None) {
        if store::insert_reading(conn, &r).map_err(|e| e.to_string())? {
            n += 1;
        }
    }
    Ok(n)
}

/// 最小 HTTP GET（仅 `http://`；https 返回明确错误，需本地反代）
pub fn http_get(url: &str, timeout_ms: u64) -> Result<String, String> {
    let rest = match url.strip_prefix("http://") {
        Some(r) => r,
        None => {
            if url.starts_with("https://") {
                return Err("https 需本地反代（v0.2 仅支持 http://，不引 TLS 依赖；如 --weather-base http://127.0.0.1:8081）".to_string());
            }
            return Err(format!("不支持的 URL: {url}（需要 http://host[:port]/path）"));
        }
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| format!("端口非法: {p}"))?),
        None => (hostport, 80u16),
    };
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let sock = format!("{host}:{port}")
        .to_socket_addrs()
        .map_err(|e| format!("解析 {host}:{port} 失败: {e}"))?
        .next()
        .ok_or_else(|| format!("解析 {host}:{port} 无地址"))?;
    let mut stream = TcpStream::connect_timeout(&sock, timeout).map_err(|e| format!("连接失败: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!("GET {path} HTTP/1.1\r\nHost: {hostport}\r\nUser-Agent: auto_env/0.2\r\nAccept: application/json\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| format!("发送失败: {e}"))?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 4 * 1024 * 1024 {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => break,
            Err(e) => return Err(format!("读失败: {e}")),
        }
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {}", text.chars().take(200).collect::<String>()));
    }
    let chunked = text.to_ascii_lowercase().contains("transfer-encoding: chunked");
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or(text);
    // chunked 传输：简易解块（Open-Meteo 常见）
    if chunked {
        return Ok(dechunk(&body));
    }
    Ok(body)
}

fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let Some((len_line, after)) = rest.split_once("\r\n") else { break };
        let Ok(len) = usize::from_str_radix(len_line.trim().split(';').next().unwrap_or(""), 16) else { break };
        if len == 0 {
            break;
        }
        if after.len() < len {
            out.push_str(after);
            break;
        }
        out.push_str(&after[..len]);
        rest = after[len..].strip_prefix("\r\n").unwrap_or(&after[len..]);
    }
    out
}

/// 拉取一次并入库（返回入库条数）
pub fn fetch_and_store(
    conn: &rusqlite::Connection,
    site_id: &str,
    base: &str,
    lat: f64,
    lon: f64,
    tz: &str,
    timeout_ms: u64,
) -> Result<usize, String> {
    let url = build_url(base, lat, lon, tz);
    let body = http_get(&url, timeout_ms)?;
    let (ts, items) = parse_open_meteo(&body)?;
    store_weather(conn, site_id, ts, &items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_url_and_parse_open_meteo() {
        let u = build_url("http://127.0.0.1:8081/", 31.23, 121.47, "Asia/Shanghai");
        // 固定请求 UTC：current.time 为 UTC 钟面时间，与 parse_open_meteo 的 UTC 语义一致（否则偏 +8h）
        assert_eq!(
            u,
            "http://127.0.0.1:8081/v1/forecast?latitude=31.2300&longitude=121.4700&current=temperature_2m,relative_humidity_2m,wind_speed_10m,shortwave_radiation&timezone=UTC"
        );
        assert!(u.ends_with("timezone=UTC"), "非 UTC 时区会让 epoch 偏移: {u}");
        let json = r#"{"latitude":31.23,"longitude":121.47,"current":{"time":"2026-07-15T05:30","interval":900,"temperature_2m":30.1,"relative_humidity_2m":80,"wind_speed_10m":1.2,"shortwave_radiation":300}}"#;
        let (ts, items) = parse_open_meteo(json).unwrap();
        // 2026-07-15T05:30 UTC = 1_784_093_400_000（= 13:30 +08:00）
        assert_eq!(ts, 1_784_093_400_000);
        assert_eq!(
            items,
            vec![(CODE_T2M, 30.1), (CODE_RH, 80.0), (CODE_WSPD, 1.2), (CODE_RAD, 300.0)]
        );
        assert!(parse_open_meteo("{}").is_err());
        assert!(parse_open_meteo(r#"{"current":{"time":"bad","temperature_2m":1}}"#).is_err());
    }

    #[test]
    fn weather_readings_are_model_source_and_idempotent_in_store() {
        let conn = store::open_in_memory().unwrap();
        let ts = 1_784_093_400_000;
        let items = [(CODE_T2M, 30.1), (CODE_RH, 80.0)];
        let n = store_weather(&conn, "DF01", ts, &items).unwrap();
        assert_eq!(n, 2);
        let n2 = store_weather(&conn, "DF01", ts, &items).unwrap();
        assert_eq!(n2, 0, "幂等");
        let rs = store::list_readings(&conn).unwrap();
        assert_eq!(rs.len(), 2);
        assert!(rs.iter().all(|r| r.source == "model" && r.point_id == "WX" && r.site_id == "DF01"));
        // 气象参考读数不进主判据：pipeline 只评估 ctx.points（P1…），WX 不参与
        assert!(store::watermark(&conn).unwrap().is_none(), "气象不推主水位线");
    }

    #[test]
    fn http_get_serves_json_from_local_socket() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut s, &mut buf);
                let body = r#"{"current":{"time":"2026-07-15T05:30","temperature_2m":29.5}}"#;
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).as_bytes());
            }
        });
        let body = http_get(&format!("http://{addr}/v1/forecast"), 3000).unwrap();
        let (ts, items) = parse_open_meteo(&body).unwrap();
        assert_eq!(ts, 1_784_093_400_000);
        assert_eq!(items, vec![(CODE_T2M, 29.5)]);
        // https 明确报错
        assert!(http_get("https://api.open-meteo.com/v1/forecast", 1000).unwrap_err().contains("https"));
    }

    #[test]
    fn dechunk_handles_chunked_body() {
        let body = "5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(dechunk(body), "hello world");
    }
}
