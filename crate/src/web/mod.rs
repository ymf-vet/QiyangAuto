//! web：静态看板 + POST /events + SSE 长连接 + 决策查询（§10）
//!
//! 最小 HTTP（std::net::TcpListener，不引 Tokio / 前端构建链）。路由：
//!   GET  /                 零构建静态页（内嵌 HTML/JS）
//!   GET  /api/state        最新一条建议/决策 payload（无则 {"status":"no_decisions_yet"}）
//!   GET  /api/time         服务器当前时间（Unix ms + 本地 ISO）+ NTP 对时状态（chrony/timedatectl；失败不编造）
//!   GET  /api/decisions    最近决策列表（?limit=N，默认 20，上限 200）
//!   GET  /events           SSE 长连接：先推最新快照，之后每次新决策实时广播；15s 心跳
//!   POST /events           收读数 JSON（单条或数组）→ 幂等入库；配了管线则自动判级 → 落库/推送/广播
//!   GET  /config           当前生效配置版本 + config_log 最近记录
//!   POST /config/import    人工闸：候选配置回放对比 → 人工确认（confirm=true）→ append 新版本生效
//!   GET  /api/backup       数据库备份状态（库大小/计数/水位线 + 备份目录最近文件）
//!   POST /api/backup       立即在服务器做一份在线备份（SQLite Online Backup API → 单文件快照）
//!   GET  /api/backup/download  下载一份当前库的一致快照（.db 附件）
//!   POST /api/interface    QYD-I 接口单（S2）：一次性只读返回，不判等级、不落库

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::core::suggest::Suggest;
use crate::flywheel::{self, Candidate, DEFAULT_HORIZON_MS};
use crate::ingest::Reading;
use crate::notify::{DryRunNotifier, Notifier, WebhookNotifier};
use crate::pipeline::{self, SiteContext};
use crate::store;

/// `serve` 的运行选项
#[derive(Default, Clone)]
pub struct ServeOptions {
    /// 配了才在 `POST /events` 入库后自动跑判级管线
    pub pipeline: Option<SiteContext>,
    /// 配了就启用 `WebhookNotifier`（`http://...`）；否则 `DryRunNotifier`
    pub webhook: Option<String>,
    /// v0.2：MQTT 订阅（broker 地址，如 127.0.0.1:1883；None 不连）
    pub mqtt_broker: Option<String>,
    /// MQTT 主题根（缺省 `qiyang`）
    pub mqtt_topic_root: Option<String>,
    /// v0.2：CoAP UDP 监听地址（如 0.0.0.0:5683；None 不开）
    pub coap_udp: Option<String>,
    /// v0.2：chrony 偏移超限阈值（ms；0 = 不判；None → 缺省 1000）
    pub clock_limit_ms: Option<i64>,
    /// v0.3：备份目录（`GET /api/backup` 列最近备份、`POST /api/backup` 落盘之处；None → 库同目录 `backups/`）
    pub backup_dir: Option<String>,
}

pub struct AppState {
    pub db: Mutex<Connection>,
    /// 最新一条建议/决策 payload（单行 JSON 字符串），SSE 快照与 /api/state 用
    pub latest: Mutex<Option<String>>,
    /// SSE 订阅者（id → 发送端）
    pub subscribers: Mutex<Vec<(u64, Sender<String>)>>,
    pub next_sub: AtomicU64,
    pub pipeline: Option<SiteContext>,
    pub notifier: Arc<dyn Notifier>,
    /// 库文件路径（备份/下载用）
    pub db_path: String,
    /// 备份目录（None → 缺省 `<db 所在目录>/backups`）
    pub backup_dir: Option<String>,
}

impl AppState {
    pub fn latest_payload(&self) -> Option<String> {
        // 先读库再回落内存：外置 15min tick 进程直接写库的部署里，
        // 内存缓存只在 POST /events（本进程管线）时更新，外部写入后会过期；
        // 以库为准才能让 /api/summary.latest 与 /api/state 跟上看板下方的决策表。
        if let Ok(conn) = self.db.lock() {
            if let Ok(Some(d)) = store::latest_decision(&conn) {
                if let Ok(mut g) = self.latest.lock() {
                    *g = Some(d.payload.clone());
                }
                return Some(d.payload);
            }
        }
        // 库里没有（如纯内存态/尚未落库）→ 用内存缓存（若有）
        if let Ok(g) = self.latest.lock() {
            if let Some(v) = g.clone() {
                return Some(v);
            }
        }
        None
    }

    /// 向全部 SSE 订阅者广播（订阅端已断开的发送失败被忽略，连接线程退出时自行清理）
    pub fn broadcast(&self, msg: &str) {
        if let Ok(subs) = self.subscribers.lock() {
            for (_, tx) in subs.iter() {
                let _ = tx.send(msg.to_string());
            }
        }
    }
}

const INDEX_HTML: &str = include_str!("dashboard.html");

/// 读数指标码 → (中文名, 缺省单位)。未知码原样返回码本身。
pub(crate) fn code_display(code: &str) -> (&'static str, Option<&'static str>) {
    match code {
        crate::core::derive::codes::DRY_BULB => ("干球温度", Some("℃")),
        crate::core::derive::codes::RH => ("相对湿度", Some("%")),
        crate::core::derive::codes::WIND_SPEED => ("风速", Some("m/s")),
        crate::core::derive::codes::SOLAR_RAD => ("太阳辐射", Some("W/m²")),
        crate::core::derive::codes::BLACK_GLOBE => ("黑球温度", Some("℃")),
        crate::core::derive::codes::GAS_NH3 => ("氨气", Some("mg/m³")),
        crate::core::derive::codes::GAS_DUST => ("可吸入粉尘", Some("mg/m³")),
        crate::core::derive::codes::T_EQ => ("等效温度 T_eq", Some("℃")),
        crate::core::derive::codes::T_GRAD => ("温度梯度", Some("℃")),
        crate::core::derive::codes::DO => ("溶解氧", Some("mg/L")),
        crate::core::derive::codes::PH => ("pH", None),
        crate::core::derive::codes::TAN => ("总氨氮 TAN", Some("mg/L")),
        crate::core::derive::codes::T_WATER => ("水温", Some("℃")),
        crate::core::derive::codes::FLOW => ("流速", Some("m/s")),
        "WX.T2M" => ("气象·气温", Some("℃")),
        "WX.RH" => ("气象·相对湿度", Some("%")),
        "WX.WSPD" => ("气象·风速", Some("km/h")),
        "WX.RAD" => ("气象·辐射", Some("W/m²")),
        other => {
            if let Some((name, unit, _, _)) = crate::ledger::code_info(other) {
                (name, Some(unit))
            } else {
                ("", None)
            }
        }
    }
}

/// 打开库、恢复最新 payload、按选项装配 notifier
pub fn build_state(db_path: &str, opts: ServeOptions) -> std::io::Result<Arc<AppState>> {
    let conn = store::open(db_path).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let latest = store::latest_decision(&conn).ok().flatten().map(|d| d.payload);
    let notifier: Arc<dyn Notifier> = match opts.webhook {
        Some(url) => Arc::new(WebhookNotifier::new(&url)),
        None => Arc::new(DryRunNotifier::default()),
    };
    let mut pipeline = opts.pipeline;
    if let (Some(ctx), Some(limit)) = (pipeline.as_mut(), opts.clock_limit_ms) {
        ctx.clock_limit_ms = limit;
    }
    let state = Arc::new(AppState {
        db: Mutex::new(conn),
        latest: Mutex::new(latest),
        subscribers: Mutex::new(Vec::new()),
        next_sub: AtomicU64::new(1),
        pipeline,
        notifier,
        db_path: db_path.to_string(),
        backup_dir: opts.backup_dir.clone(),
    });
    // v0.2：可选的 MQTT 订阅线程（独立连接，收到 PUBLISH → 入库 → 触发管线 → 推送/广播）
    if let Some(broker) = opts.mqtt_broker.clone() {
        let st = Arc::clone(&state);
        let root = opts.mqtt_topic_root.clone().unwrap_or_else(|| crate::mqtt::DEFAULT_TOPIC_ROOT.to_string());
        std::thread::spawn(move || {
            mqtt_loop(st, broker, root);
        });
    }
    Ok(state)
}

/// MQTT 订阅循环（断线 3 s 重连；收到数字/JSON payload → Reading → 同一套入库/判级流程）
fn mqtt_loop(state: Arc<AppState>, broker: String, root: String) {
    use crate::mqtt::{self, MqttClient, Packet};
    loop {
        let mut client = match MqttClient::connect(&broker, "auto_env", 30, Duration::from_secs(5)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[auto_env] mqtt 连接失败 {broker}: {e}（3 s 后重试）");
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        let filter = format!("{root}/+/+/+");
        if let Err(e) = client.subscribe(1, &[filter.as_str()]) {
            eprintln!("[auto_env] mqtt 订阅失败: {e}");
            std::thread::sleep(Duration::from_secs(3));
            continue;
        }
        loop {
            match client.read_packet() {
                Ok(Some(Packet::Publish { topic, payload, packet_id, qos })) => {
                    if qos > 0 {
                        if let Some(pid) = packet_id {
                            let _ = client.puback(pid);
                        }
                    }
                    let recv_ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    match mqtt::topic_to_reading(&topic, &root, &payload, recv_ts, None) {
                        Ok(r) => {
                            let _ = ingest_and_run(&state, &[r]);
                        }
                        Err(e) => eprintln!("[auto_env] mqtt 主题/载荷忽略 {topic}: {e}"),
                    }
                }
                Ok(Some(Packet::PingResp)) | Ok(None) => {
                    let _ = client.ping();
                }
                Ok(Some(Packet::Disconnect)) | Err(_) => break,
                Ok(Some(_)) => {}
            }
        }
    }
}

/// 把读数入库 + 推进水位线 + 触发管线判级 + 推送 + 广播（HTTP POST /events、CoAP、MQTT 共用）
fn ingest_and_run(state: &AppState, readings: &[Reading]) -> Value {
    let mut inserted = 0usize;
    let mut decision_json: Option<Value> = None;
    let mut latest_txt: Option<String> = None;
    let mut to_notify: Option<Suggest> = None;
    let mut pipeline_err: Option<String> = None;
    {
        let Ok(conn) = state.db.lock() else {
            return json!({"error": "db lock poisoned"});
        };
        for r in readings {
            match store::insert_reading(&conn, r) {
                Ok(true) => inserted += 1,
                Ok(false) => {}
                Err(e) => return json!({"error": format!("db: {e}")}),
            }
        }
        if let Some(max_ts) = readings.iter().map(|r| r.ts).max() {
            let _ = store::advance_watermark(&conn, max_ts);
        }
        if let Some(ctx) = &state.pipeline {
            let eval_ts = readings.iter().map(|r| r.ts).max().unwrap_or(0);
            match pipeline::run_cycle(&conn, ctx, eval_ts) {
                Ok(out) => {
                    decision_json = Some(json!({
                        "decision_id": out.decision.decision_id,
                        "qyd_id": out.decision.qyd_id,
                        "state": out.decision.state.as_str(),
                        "level_calc": out.decision.level_calc,
                        "level_group_issued": out.decision.level_group_issued,
                        "s_qy": out.decision.s_qy,
                        "freshness": out.freshness.as_str(),
                        "no_data": out.no_data,
                        "inserted": out.inserted,
                    }));
                    let txt = match &out.suggest {
                        Some(sg) => serde_json::to_string(sg).unwrap_or_else(|_| out.decision.payload.clone()),
                        None => out.decision.payload.clone(),
                    };
                    if let Ok(mut g) = state.latest.lock() {
                        *g = Some(txt.clone());
                    }
                    latest_txt = Some(txt);
                    to_notify = out.suggest.clone();
                }
                Err(e) => pipeline_err = Some(e),
            }
        }
    }
    let mut push = Value::Null;
    if let Some(sg) = &to_notify {
        match state.notifier.send(sg) {
            Ok(ch) => push = json!({ "channel": ch.as_str(), "ok": true }),
            Err(e) => push = json!({ "channel": "error", "ok": false, "error": e }),
        }
    }
    if let Some(txt) = &latest_txt {
        state.broadcast(txt);
    }
    let mut out = json!({ "accepted": readings.len(), "inserted": inserted });
    if let Some(d) = decision_json {
        out["decision"] = d;
    }
    if !push.is_null() {
        out["push"] = push;
    }
    if let Some(e) = pipeline_err {
        out["pipeline_error"] = Value::String(e);
    }
    out
}

/// 最近 N 条读数（按 ts 倒序），供 /api/readings 管理界面实时读数表用
pub fn recent_readings(conn: &Connection, limit: usize, site: Option<&str>) -> rusqlite::Result<Vec<Reading>> {
    let cols = "reading_id, ts, site_id, unit_id, point_id, medium, code, value, sigma, unit, source, pc_ver, cluster, stage, state, purpose, management_unit, n_animals, solar_term, clock_epoch, clock_offset_ms";
    let sql = match site {
        Some(_) => format!("SELECT {cols} FROM readings WHERE site_id=?1 ORDER BY ts DESC, reading_id DESC LIMIT ?2"),
        None => format!("SELECT {cols} FROM readings ORDER BY ts DESC, reading_id DESC LIMIT ?1"),
    };
    let mut stmt = conn.prepare(&sql)?;
    let map_row = |row: &rusqlite::Row| -> rusqlite::Result<Reading> {
        Ok(Reading {
            reading_id: row.get(0)?,
            ts: row.get(1)?,
            site_id: row.get(2)?,
            unit_id: row.get(3)?,
            point_id: row.get(4)?,
            medium: row.get(5)?,
            code: row.get(6)?,
            value: row.get(7)?,
            sigma: row.get(8)?,
            unit: row.get(9)?,
            source: row.get(10)?,
            pc_ver: row.get(11)?,
            cluster: row.get(12)?,
            stage: row.get(13)?,
            state: row.get(14)?,
            purpose: row.get(15)?,
            management_unit: row.get(16)?,
            n_animals: row.get(17)?,
            solar_term: row.get(18)?,
            clock_epoch: row.get(19)?,
            clock_offset_ms: row.get(20)?,
        })
    };
    let rows = match site {
        Some(s) => stmt.query_map(rusqlite::params![s, limit as i64], map_row)?,
        None => stmt.query_map(rusqlite::params![limit as i64], map_row)?,
    };
    rows.collect()
}

fn parse_query_int(query: Option<&str>, key: &str) -> Option<i64> {
    query.and_then(|q| {
        q.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            if k == key {
                v.parse::<i64>().ok()
            } else {
                None
            }
        })
    })
}

fn parse_query_str(query: Option<&str>, key: &str) -> Option<String> {
    query.and_then(|q| {
        q.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            if k == key && !v.is_empty() {
                Some(v.to_string())
            } else {
                None
            }
        })
    })
}

/// 默认选项的 serve（兼容旧签名：只收数，不自动判级）
pub fn serve(addr: &str, db_path: &str) -> std::io::Result<()> {
    serve_with(addr, db_path, ServeOptions::default())
}

/// 带选项的 serve：绑定地址 → 装配状态 → 进入接入循环
pub fn serve_with(addr: &str, db_path: &str, opts: ServeOptions) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    let state = build_state(db_path, opts)?;
    eprintln!("[auto_env] web 看板: http://{addr}/  (db={db_path})");
    serve_listener(listener, state)
}

/// 在已构建好的 AppState 上绑定地址并服务（CLI 用：CoAP 与 HTTP 共用同一 state）
pub fn serve_with_state(addr: &str, state: Arc<AppState>) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("[auto_env] web 看板: http://{addr}/");
    serve_listener(listener, state)
}

/// 供 CoAP/MQTT 等外部入口复用：入库 + 管线 + 推送 + 广播，返回入库条数
pub fn ingest_public(state: &AppState, readings: &[Reading]) -> usize {
    let v = ingest_and_run(state, readings);
    v.get("inserted").and_then(|x| x.as_u64()).unwrap_or(0) as usize
}

/// 在已绑定的 listener 上跑接入循环（测试用：可绑 127.0.0.1:0）
pub fn serve_listener(listener: TcpListener, state: Arc<AppState>) -> std::io::Result<()> {
    for stream in listener.incoming() {
        if let Ok(stream) = stream {
            let st = Arc::clone(&state);
            std::thread::spawn(move || {
                let _ = handle(stream, &st);
            });
        }
    }
    Ok(())
}

fn handle(mut stream: TcpStream, state: &AppState) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    // 读头
    let head_end = loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 64 * 1024 {
            return respond(&mut stream, 431, "text/plain; charset=utf-8", "header too large");
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    let mut content_length: usize = 0;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }

    let (route, query) = match path.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (path, None),
    };

    match (method, route) {
        ("GET", "/") => respond(&mut stream, 200, "text/html; charset=utf-8", INDEX_HTML),
        // v0.3 管理界面：最近读数（实时读数表/曲线）
        ("GET", "/api/readings") => {
            let limit = parse_query_int(query, "limit").unwrap_or(60).clamp(1, 500) as usize;
            let site = parse_query_str(query, "site");
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            let rows = recent_readings(&conn, limit, site.as_deref()).unwrap_or_default();
            let items: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let (name, default_unit) = code_display(&r.code);
                    json!({
                        "ts": r.ts,
                        "site_id": r.site_id,
                        "point_id": r.point_id,
                        "code": r.code,
                        "name": name,
                        "value": r.value,
                        "unit": r.unit.clone().or_else(|| default_unit.map(|s| s.to_string())),
                        "medium": r.medium,
                        "source": r.source,
                    })
                })
                .collect();
            let out = json!({"items": items, "count": items.len(), "site": site});
            respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
        }
        // v0.3 管理界面：库内计数 + 水位线 + 生效配置 + 站点总览
        ("GET", "/api/summary") => {
            // 先用一个作用域读完库（锁内），再释放锁去取 latest（latest_payload 内部会再锁 self.db，不可重入）
            let snapshot = {
                let conn = match state.db.lock() {
                    Ok(c) => c,
                    Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
                };
                let readings = store::count_readings(&conn).unwrap_or(0);
                let decisions = store::count_decisions(&conn).unwrap_or(0);
                let lateness = store::count_lateness(&conn).unwrap_or(0);
                let clock_events = store::count_clock_events(&conn).unwrap_or(0);
                let watermark_ts = store::watermark(&conn).ok().flatten();
                let active_config_version = store::active_config_version(&conn).ok().flatten();
                // 站点总览：按 site_id 分组（最新决策按 payload.site_id 等于 site_id 或以其为前缀）
                let mut sites: Vec<Value> = Vec::new();
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT site_id, COUNT(*) AS n, MAX(ts) AS max_ts FROM readings GROUP BY site_id ORDER BY n DESC",
                ) {
                    if let Ok(rows) = stmt.query_map([], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?))
                    }) {
                        for (sid, n, max_ts) in rows.flatten() {
                            let mut dec_n = 0i64;
                            let mut latest: Option<(String, u8, f64)> = None;
                            if let Ok(mut s2) = conn.prepare(
                                "SELECT qyd_id, level_group_issued, s_qy FROM decisions WHERE json_extract(payload, '$.site_id')=?1 OR json_extract(payload, '$.site_id') LIKE ?2 ORDER BY ts DESC LIMIT 1",
                            ) {
                                if let Ok(r2) = s2.query_row(rusqlite::params![sid, format!("{sid}/%")], |r| {
                                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u8, r.get::<_, f64>(2)?))
                                }) {
                                    latest = Some(r2);
                                }
                            }
                            if let Ok(mut s4) = conn.prepare(
                                "SELECT COUNT(*) FROM decisions WHERE json_extract(payload, '$.site_id')=?1 OR json_extract(payload, '$.site_id') LIKE ?2",
                            ) {
                                dec_n = s4
                                    .query_row(rusqlite::params![sid, format!("{sid}/%")], |r| r.get::<_, i64>(0))
                                    .unwrap_or(0);
                            }
                            let (qyd_id, lv, sqy) = match latest {
                                Some((q, l, s)) => (Some(q), Some(l), Some(s)),
                                None => (None, None, None),
                            };
                            sites.push(json!({
                                "site_id": sid,
                                "readings": n,
                                "decisions": dec_n,
                                "latest_ts": max_ts,
                                "qyd_id": qyd_id,
                                "level_group_issued": lv.unwrap_or(0),
                                "s_qy": sqy,
                            }));
                        }
                    }
                }
                (readings, decisions, lateness, clock_events, watermark_ts, active_config_version, sites)
            };
            let (readings, decisions, lateness, clock_events, watermark_ts, active_config_version, sites) = snapshot;
            let (site_id, profile, points) = match &state.pipeline {
                Some(ctx) => (ctx.site_id().to_string(), Some(ctx.profile.clone()), ctx.points.clone()),
                None => (String::new(), None, Vec::<String>::new()),
            };
            let latest = state.latest_payload().and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let out = json!({
                "site_id": site_id,
                "profile": profile,
                "points": points,
                "counts": {
                    "readings": readings,
                    "decisions": decisions,
                    "lateness": lateness,
                    "clock_events": clock_events,
                },
                "watermark_ts": watermark_ts,
                "active_config_version": active_config_version,
                "sites": sites,
                "latest": latest,
            });
            respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
        }
        // v0.3 管理界面：设备事件（影子指令 / fault）最近 N 条
        ("GET", "/api/devices") => {
            let limit = parse_query_int(query, "limit").unwrap_or(50).clamp(1, 200) as usize;
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            let rows = store::list_device_events(&conn).unwrap_or_default();
            let items: Vec<Value> = rows
                .iter()
                .rev()
                .take(limit)
                .map(|(_, device_id, ts, status, rule_id, evidence)| {
                    json!({"device_id": device_id, "ts": ts, "status": status, "rule_id": rule_id, "evidence": evidence})
                })
                .collect();
            let out = json!({"items": items, "count": items.len()});
            respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
        }
        ("GET", "/api/state") => {
            let body = state.latest_payload().unwrap_or_else(|| r#"{"status":"no_decisions_yet"}"#.to_string());
            respond(&mut stream, 200, "application/json; charset=utf-8", &body)
        }
        // 12-21：服务器时间 + NTP 对时状态（看板顶栏实时时钟 / NTP 徽章）
        ("GET", "/api/time") => {
            let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
            let secs = now_ms.div_euclid(1000);
            let days = secs.div_euclid(86_400);
            let rem = secs.rem_euclid(86_400);
            let (y, m, d) = crate::core::derive::civil_from_days(days);
            let iso_utc = format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60);
            let ntp = crate::chrony::ntp_status();
            let out = json!({
                "now_ms": now_ms,
                "iso_utc": iso_utc,
                "tz_offset_min": state.pipeline.as_ref().map(|c| c.tz_offset_min).unwrap_or(480),
                "ntp": ntp,
            });
            respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
        }
        ("GET", "/api/decisions") => {
            let limit = query
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("limit=")))
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(20)
                .clamp(1, 200);
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            let decisions = store::list_decisions(&conn, limit).unwrap_or_default();
            let items: Vec<Value> = decisions
                .iter()
                .map(|d| {
                    json!({
                        "decision_id": d.decision_id,
                        "qyd_id": d.qyd_id,
                        "ts": d.ts,
                        "eval_ts": d.eval_ts,
                        "state": d.state.as_str(),
                        "track": d.track.as_str(),
                        "parent_id": d.parent_id,
                        "rule_id": d.rule_id,
                        "level_calc": d.level_calc,
                        "level_group_issued": d.level_group_issued,
                        "s_qy": d.s_qy,
                        "input_fingerprint": d.input_fingerprint,
                        "payload": serde_json::from_str::<Value>(&d.payload).unwrap_or(Value::String(d.payload.clone())),
                    })
                })
                .collect();
            let body = serde_json::to_string(&json!({ "decisions": items })).unwrap_or_else(|_| "{}".into());
            respond(&mut stream, 200, "application/json; charset=utf-8", &body)
        }
        ("GET", "/events") => {
            let snapshot = state.latest_payload().unwrap_or_else(|| "{}".to_string());
            write_sse_headers(&mut stream)?;
            let (tx, rx) = mpsc::channel::<String>();
            let id = state.next_sub.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut subs) = state.subscribers.lock() {
                subs.push((id, tx));
            }
            let res = (|| -> std::io::Result<()> {
                stream.write_all(format!("retry: 3000\n\ndata: {}\n\n", snapshot.replace('\n', " ")).as_bytes())?;
                stream.flush()?;
                loop {
                    match rx.recv_timeout(Duration::from_secs(15)) {
                        Ok(msg) => {
                            stream.write_all(format!("data: {}\n\n", msg.replace('\n', " ")).as_bytes())?;
                            stream.flush()?;
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            stream.write_all(b": ping\n\n")?;
                            stream.flush()?;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                Ok(())
            })();
            if let Ok(mut subs) = state.subscribers.lock() {
                subs.retain(|(i, _)| *i != id);
            }
            res
        }
        ("POST", "/events") => {
            let text = String::from_utf8_lossy(&body);
            let readings: Vec<Reading> = match serde_json::from_str::<Value>(&text) {
                Ok(Value::Array(arr)) => {
                    let mut out = Vec::new();
                    for v in arr {
                        match serde_json::from_value::<Reading>(v) {
                            Ok(r) => out.push(r),
                            Err(e) => return respond(&mut stream, 400, "application/json", &format!(r#"{{"error":"bad reading: {e}"}}"#)),
                        }
                    }
                    out
                }
                Ok(v) => match serde_json::from_value::<Reading>(v) {
                    Ok(r) => vec![r],
                    Err(e) => return respond(&mut stream, 400, "application/json", &format!(r#"{{"error":"bad reading: {e}"}}"#)),
                },
                Err(e) => return respond(&mut stream, 400, "application/json", &format!(r#"{{"error":"bad json: {e}"}}"#)),
            };

            let out = ingest_and_run(state, &readings);
            let body = serde_json::to_string(&out).unwrap_or_else(|_| "{}".into());
            respond(&mut stream, 200, "application/json; charset=utf-8", &body)
        }
        ("GET", "/api/ledger") => {
            let site = query
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("site=")))
                .unwrap_or("DF01");
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            let rows = crate::ledger::list(&conn, site).unwrap_or_default();
            let summary = crate::ledger::summary(&conn, site).unwrap_or_default();
            let items: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let info = crate::ledger::code_info(&r.code);
                    json!({"ts": r.ts, "code": r.code, "name": info.map(|x| x.0), "value": r.value, "unit": r.unit, "note": r.purpose})
                })
                .collect();
            let sum: Vec<Value> = summary
                .iter()
                .map(|(code, n, latest, ts)| json!({"code": code, "count": n, "latest": latest, "latest_ts": ts}))
                .collect();
            let out = json!({"site": site, "items": items, "summary": sum});
            respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
        }
        ("GET", "/config") => {
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            let active = store::active_config_version(&conn).ok().flatten();
            let log = store::list_config_log(&conn, 50).unwrap_or_default();
            let log_json: Vec<Value> = log
                .iter()
                .map(|(v, k, val, ts, actor)| {
                    let parsed = if matches!(k.as_str(), "effects" | "changed" | "replay") {
                        serde_json::from_str::<Value>(val).unwrap_or_else(|_| Value::String(val.clone()))
                    } else {
                        Value::String(val.clone())
                    };
                    json!({"version": v, "key": k, "value": parsed, "ts": ts, "actor": actor})
                })
                .collect();
            let source = if active.is_some() { "flywheel" } else { "contract" };
            let out = json!({
                "active_version": active,
                "contract_version": crate::contract::profiles_version(),
                "effects_source": source,
                "config_log": log_json,
            });
            respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
        }
        ("POST", "/config/import") => {
            let text = String::from_utf8_lossy(&body).to_string();
            let v: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => return respond(&mut stream, 400, "application/json; charset=utf-8", &json!({"error": format!("bad json: {e}")}).to_string()),
            };
            let cand_val = v.get("candidate").cloned().unwrap_or_else(|| v.clone());
            let cand: Candidate = match serde_json::from_value(cand_val) {
                Ok(c) => c,
                Err(e) => return respond(&mut stream, 400, "application/json; charset=utf-8", &json!({"error": format!("bad candidate: {e}")}).to_string()),
            };
            let Some(ctx) = &state.pipeline else {
                return respond(
                    &mut stream,
                    400,
                    "application/json; charset=utf-8",
                    r#"{"error":"未配置管线（serve 需 --profile/--site/--points 或 config.toml [pipeline]），无法回放对比"}"#,
                );
            };
            let confirm = v.get("confirm").and_then(|x| x.as_bool()).unwrap_or(false);
            let actor = v.get("actor").and_then(|x| x.as_str()).unwrap_or("web").to_string();
            let horizon_ms = v
                .get("horizon_min")
                .and_then(|x| x.as_i64())
                .map(|m| m.max(1) * 60_000)
                .unwrap_or(DEFAULT_HORIZON_MS);
            let ts = v.get("ts").and_then(|x| x.as_i64()).unwrap_or_else(|| {
                SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
            });
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            // append-only：版本已存在直接 409，不进入回放（避免对已生效版本做无意义对比）
            if let Ok(entries) = store::config_version_entries(&conn, &cand.version) {
                if !entries.is_empty() {
                    let out = json!({"applied": false, "error": format!("配置版本 {} 已存在（append-only 不覆盖旧版本）", cand.version)});
                    return respond(&mut stream, 409, "application/json; charset=utf-8", &out.to_string());
                }
            }
            let replay = match flywheel::replay_candidate(&conn, ctx, &cand, horizon_ms) {
                Ok(r) => r,
                Err(e) => return respond(&mut stream, 400, "application/json; charset=utf-8", &json!({"error": e}).to_string()),
            };
            if !confirm {
                let out = json!({
                    "applied": false,
                    "needs_confirm": true,
                    "replay": replay,
                    "candidate": {
                        "candidate_id": cand.candidate_id,
                        "version": cand.version,
                        "base_version": cand.base_version,
                        "changed": cand.changed,
                    },
                });
                return respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string());
            }
            if !replay.pass {
                let out = json!({"applied": false, "error": "回放未证明贴合度提升，拒绝导入（B5 人工闸）", "replay": replay});
                return respond(&mut stream, 422, "application/json; charset=utf-8", &out.to_string());
            }
            match flywheel::apply_candidate(&conn, &cand, &replay, &actor, ts) {
                Ok(res) => {
                    let out = json!({"applied": true, "result": res, "replay": replay});
                    respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
                }
                Err(e) => {
                    let out = json!({"applied": false, "error": e, "replay": replay});
                    respond(&mut stream, 409, "application/json; charset=utf-8", &out.to_string())
                }
            }
        }
        // v0.3 管理界面：数据库备份（§6 运维）——状态 / 立即备份 / 下载快照
        ("GET", "/api/backup") => {
            let dir = backup_dir_of(state);
            let db_meta = {
                let conn = match state.db.lock() {
                    Ok(c) => c,
                    Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
                };
                json!({
                    "path": state.db_path,
                    "bytes": std::fs::metadata(&state.db_path).map(|m| m.len()).unwrap_or(0),
                    "readings": store::count_readings(&conn).unwrap_or(0),
                    "decisions": store::count_decisions(&conn).unwrap_or(0),
                    "watermark_ts": store::watermark(&conn).ok().flatten(),
                })
            };
            let out = json!({
                "db": db_meta,
                "backup_dir": dir,
                "backups": list_backups(&dir, 20),
                "auto": {"enabled": false, "note": "服务器 cron backup_snapshot.sh 每小时 tgz+export；本机 backup_db.sh 拉取；看板可手动备份/下载"},
                "howto": [
                    "看板：点「立即备份」在服务器落一份一致快照；点「下载当前快照」把 .db 存到本机",
                    "本机脚本：bash backup_db.sh（remote nj|flux / local / pull）→ backups/ 保留 14 份",
                    "命令行：auto_env --backup --db SRC --to DST",
                ],
            });
            respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
        }
        ("POST", "/api/backup") => {
            let dir = backup_dir_of(state);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                return respond(&mut stream, 500, "application/json; charset=utf-8", &json!({"ok": false, "error": format!("创建备份目录失败: {e}")}).to_string());
            }
            let ts = now_utc_compact();
            let stem = std::path::Path::new(&state.db_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("auto_env");
            let dst = format!("{}/{}_{}.db", dir.trim_end_matches(['/', '\\']), stem, ts);
            match store::backup_to(&state.db_path, &dst) {
                Ok(rep) => {
                    let out = json!({"ok": true, "format": "auto_env.backup/v1", "backup": rep, "backups": list_backups(&dir, 20)});
                    respond(&mut stream, 200, "application/json; charset=utf-8", &out.to_string())
                }
                Err(e) => respond(&mut stream, 500, "application/json; charset=utf-8", &json!({"ok": false, "error": e}).to_string()),
            }
        }
        ("GET", "/api/backup/download") => {
            // 一致快照 → 二进制下载（临时文件用完即删）
            let tmp_dir = std::env::temp_dir();
            let tmp = tmp_dir.join(format!("auto_env_dl_{}_{}.db", std::process::id(), now_utc_compact()));
            let tmp_s = tmp.to_string_lossy().to_string();
            let _ = std::fs::remove_file(&tmp);
            match store::backup_to(&state.db_path, &tmp_s) {
                Ok(rep) => {
                    let bytes = std::fs::read(&tmp).unwrap_or_default();
                    let _ = std::fs::remove_file(&tmp);
                    for suffix in ["-wal", "-shm"] {
                        let _ = std::fs::remove_file(format!("{}{}", tmp_s, suffix));
                    }
                    let stem = std::path::Path::new(&state.db_path).file_stem().and_then(|s| s.to_str()).unwrap_or("auto_env");
                    let fname = format!("{}_{}.db", stem, rep.counts.readings);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.sqlite3\r\nContent-Disposition: attachment; filename=\"{}\"\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Backup-Bytes: {}\r\nX-Backup-Readings: {}\r\nX-Backup-Decisions: {}\r\n\r\n",
                        fname,
                        bytes.len(),
                        rep.bytes,
                        rep.counts.readings,
                        rep.counts.decisions
                    );
                    stream.write_all(head.as_bytes())?;
                    stream.write_all(&bytes)?;
                    stream.flush()
                }
                Err(e) => respond(&mut stream, 500, "application/json; charset=utf-8", &json!({"ok": false, "error": e}).to_string()),
            }
        }
        // S2（项 C）：QYD-I 接口单 —— 只读一次性返回，不判等级、不落库（H S M I L）
        ("POST", "/api/interface") => {
            let body_s = String::from_utf8_lossy(&body).to_string();
            let req: crate::interface_order::InterfaceRequest = match serde_json::from_str(&body_s) {
                Ok(r) => r,
                Err(e) => {
                    return respond(
                        &mut stream,
                        400,
                        "application/json; charset=utf-8",
                        &json!({"ok": false, "error": format!("请求 JSON 非法: {e}")}).to_string(),
                    )
                }
            };
            // 若请求里没带 readings：从库按窗口读（site_id 取 '/' 前段）
            let order = if req.readings.is_empty() {
                let conn = match state.db.lock() {
                    Ok(c) => c,
                    Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
                };
                crate::interface_order::build_from_db(&conn, req)
            } else {
                crate::interface_order::build_interface(&req)
            };
            match order {
                Ok(o) => respond(&mut stream, 200, "application/json; charset=utf-8", &serde_json::to_string(&o).unwrap_or_default()),
                Err(e) => respond(&mut stream, 422, "application/json; charset=utf-8", &json!({"ok": false, "error": e}).to_string()),
            }
        }
        // S4（项 A）收口：阳宅 ANRI 旁路 —— 只读计算，不进判级、不落库
        // GET /api/residence?cluster=Z1.1|Z1.2&site=DF01&points=P1&at=TS&season=summer&veto=1
        ("GET", "/api/residence") => {
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            let res_c = crate::contract::residence();
            let cluster = match parse_query_str(query, "cluster")
                .or_else(|| state.pipeline.as_ref().map(|c| c.profile.rsplit(':').next().unwrap_or("").to_string()))
            {
                Some(c) if res_c.clusters.contains_key(&c) => c,
                Some(c) => {
                    return respond(
                        &mut stream,
                        400,
                        "application/json; charset=utf-8",
                        &json!({"ok": false, "error": format!("未知阳宅簇: {c}（可用: Z1.1 马 | Z1.2 牛）")}).to_string(),
                    )
                }
                None => return respond(&mut stream, 400, "application/json; charset=utf-8", r#"{"ok":false,"error":"缺少 cluster（Z1.1 | Z1.2）"}"#),
            };
            let site_full = parse_query_str(query, "site")
                .or_else(|| state.pipeline.as_ref().map(|c| c.site.clone()))
                .unwrap_or_else(|| "DF01".to_string());
            let site_id = site_full.split('/').next().unwrap_or(&site_full).to_string();
            let points: Vec<String> = parse_query_str(query, "points")
                .map(|ps| ps.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
                .or_else(|| state.pipeline.as_ref().map(|c| c.points.clone()))
                .unwrap_or_else(|| vec!["P1".to_string()]);
            let at = parse_query_int(query, "at")
                .or_else(|| store::watermark(&conn).ok().flatten())
                .unwrap_or(0);
            let tz = state.pipeline.as_ref().map(|c| c.tz_offset_min).unwrap_or(480);
            // 季节：显式 season 优先；否则按 eval 时刻的节气推（与 pipeline 旁路口径一致）
            let season = parse_query_str(query, "season").or_else(|| {
                crate::core::solar::solar_term_at(at, tz).map(|t| crate::core::residence::season_of_term(t).to_string())
            });
            let built = crate::residence_io::build_input_from_readings(
                &conn,
                &site_id,
                &points,
                at,
                crate::residence_io::ResidenceSource { season: season.clone() },
            );
            let mut input = built.input;
            input.veto = matches!(parse_query_str(query, "veto").as_deref(), Some("1") | Some("true") | Some("yes"));
            match crate::core::residence::compute_by_cluster(&input, &cluster, res_c) {
                Some(mut out) => {
                    out.note = Some("阳宅旁路（只算不判）：不进 QYD payload、不改判级；静态项来自 medium=residence 读数（residence add）".to_string());
                    let body = json!({
                        "ok": true,
                        "cluster": cluster,
                        "site": site_id,
                        "points": points,
                        "eval_ts": at,
                        "season": season,
                        "n_static": built.n_static,
                        "n_dynamic": built.n_dynamic,
                        "no_grade": true,
                        "note": "阳宅旁路（只算不判）：只读计算，不落库、不进 QYD payload、不改 7 单回归",
                        "residence": out,
                    });
                    respond(&mut stream, 200, "application/json; charset=utf-8", &body.to_string())
                }
                None => respond(
                    &mut stream,
                    400,
                    "application/json; charset=utf-8",
                    &json!({"ok": false, "error": format!("未知阳宅簇: {cluster}")}).to_string(),
                ),
            }
        }
        // S3（项 E）收口：HCSI 旁路 —— 只读统计，只算不判
        // GET /api/hcsi?profile=air:Z1.2&point=P1&at=TS
        ("GET", "/api/hcsi") => {
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return respond(&mut stream, 500, "application/json", r#"{"error":"db lock poisoned"}"#),
            };
            let profile_key = parse_query_str(query, "profile")
                .or_else(|| state.pipeline.as_ref().map(|c| c.profile.clone()))
                .unwrap_or_else(|| "air:Z1.2".to_string());
            let profile = match crate::contract::profile(&profile_key) {
                Some(p) => p,
                None => {
                    return respond(
                        &mut stream,
                        400,
                        "application/json; charset=utf-8",
                        &json!({"ok": false, "error": format!("未知判据档案: {profile_key}")}).to_string(),
                    )
                }
            };
            let Some(hp) = crate::hcsi::params_of(profile) else {
                return respond(
                    &mut stream,
                    422,
                    "application/json; charset=utf-8",
                    &json!({"ok": false, "error": format!("档案 {profile_key} 无 hcsi_defaults（如 water 介质）→ 不计算 HCSI（不编造）")}).to_string(),
                );
            };
            let site_full = parse_query_str(query, "site")
                .or_else(|| state.pipeline.as_ref().map(|c| c.site.clone()))
                .unwrap_or_else(|| "DF01".to_string());
            let site_id = site_full.split('/').next().unwrap_or(&site_full).to_string();
            let at = parse_query_int(query, "at")
                .or_else(|| store::watermark(&conn).ok().flatten())
                .unwrap_or(0);
            let pts: Vec<String> = match parse_query_str(query, "point") {
                Some(p) => vec![p],
                None => state.pipeline.as_ref().map(|c| c.points.clone()).unwrap_or_else(|| vec!["P1".to_string()]),
            };
            // 窗口 7 天（与 CLI `hcsi --db` 缺省窗口一致）
            let from = at - 7 * 86_400_000;
            let readings = store::list_readings_window(&conn, &site_id, from, at).unwrap_or_default();
            let t_values: Vec<f64> = readings
                .iter()
                .filter(|r| r.code == crate::core::derive::codes::DRY_BULB && pts.iter().any(|p| p == &r.point_id))
                .map(|r| r.value)
                .collect();
            let stats = crate::hcsi::stats_of(&t_values, hp.t_tn, hp.w_s);
            let bypass = crate::hcsi::compute_bypass(&readings, profile, &pts, at);
            let body = json!({
                "ok": true,
                "format": "auto_env.hcsi/v1",
                "profile": profile_key,
                "site": site_id,
                "points": pts,
                "eval_ts": at,
                "params": {
                    "proxy": hp.proxy,
                    "t_tn": hp.t_tn,
                    "t_tn_source": "E.4.1 适宜温区上界 UCT",
                    "w_s": hp.w_s,
                    "w_s_note": "原文无数值 → 1.0 占位（待①本场标定）",
                    "grade": hp.grade,
                    "grade_src": hp.grade_src,
                },
                "no_grade": true,
                "note": "HCSI 旁路统计：只算不判、不进判据链、不改 payload；HCSI = max(0, T_db − UCT) × w_s",
                "stats": stats,
                "bypass": bypass,
            });
            respond(&mut stream, 200, "application/json; charset=utf-8", &body.to_string())
        }
        // S5（项 B，B1）收口：光相 GPI 模型 —— 只读计算，degraded，不进判级
        // GET /api/guangxiang?cluster=Z2.1&fixture=d19_1[&v=G01=0.2,...&o=...&a=...&t=...&dcross=&cv=&dphi=&coverage=]
        ("GET", "/api/guangxiang") => {
            use crate::core::guangxiang as G;
            let c = crate::contract::light();
            let cluster = parse_query_str(query, "cluster").unwrap_or_else(|| "Z2.1".to_string());
            if !c.species.contains_key(&cluster) {
                return respond(
                    &mut stream,
                    400,
                    "application/json; charset=utf-8",
                    &json!({"ok": false, "error": format!("未知光相簇: {cluster}（可用: {:?}）", c.species.keys().collect::<Vec<_>>())}).to_string(),
                );
            }
            let mut inp = if matches!(parse_query_str(query, "fixture").as_deref(), Some("d19_1")) || parse_query_str(query, "d19").is_some() {
                match G::input_from_d19_1(c) {
                    Some(mut i) => {
                        i.cluster = cluster.clone();
                        i
                    }
                    None => {
                        return respond(
                            &mut stream,
                            422,
                            "application/json; charset=utf-8",
                            r#"{"ok":false,"error":"qy_light.json 缺 D19_1_FIXTURE"}"#,
                        )
                    }
                }
            } else {
                G::GuangxiangInput { cluster: cluster.clone(), ..Default::default() }
            };
            // 可选分项覆盖：v=G01=0.2,G02=0.4（分项 code=实测值）
            for (flag, slot) in [("v", 0), ("o", 1), ("a", 2), ("t", 3)] {
                if let Some(raw) = parse_query_str(query, flag) {
                    let mut m = indexmap::IndexMap::new();
                    for kv in raw.split(',') {
                        let kv = kv.trim();
                        if kv.is_empty() {
                            continue;
                        }
                        match kv.split_once('=') {
                            Some((k, val)) => match val.parse::<f64>() {
                                Ok(f) => {
                                    m.insert(k.trim().to_string(), f);
                                }
                                Err(_) => {
                                    return respond(
                                        &mut stream,
                                        400,
                                        "application/json; charset=utf-8",
                                        &json!({"ok": false, "error": format!("{flag} 的参数值非法: {kv}")}).to_string(),
                                    )
                                }
                            },
                            None => {
                                return respond(
                                    &mut stream,
                                    400,
                                    "application/json; charset=utf-8",
                                    &json!({"ok": false, "error": format!("{flag} 需要 CODE=VALUE，得到 {kv:?}")}).to_string(),
                                )
                            }
                        }
                    }
                    match slot {
                        0 => inp.v.obs = m,
                        1 => inp.o.obs = m,
                        2 => inp.a.obs = m,
                        _ => inp.t.obs = m,
                    }
                }
            }
            if let Some(raw) = parse_query_str(query, "rho") {
                for kv in raw.split(',') {
                    if let Some((k, val)) = kv.split_once('=') {
                        if let Ok(f) = val.parse::<f64>() {
                            match k.trim() {
                                "V" => inp.v.rho = f,
                                "O" => inp.o.rho = f,
                                "A" => inp.a.rho = f,
                                "T" => inp.t.rho = f,
                                _ => {}
                            }
                        }
                    }
                }
            }
            let num = |q: Option<&str>, key: &str| -> Option<f64> { q.and_then(|s| parse_query_str(Some(s), key)).and_then(|v| v.parse::<f64>().ok()) };
            if let Some(v) = num(query, "dcross").or_else(|| num(query, "d_cross")) {
                inp.d_cross = v;
            }
            if let Some(v) = num(query, "cv").or_else(|| num(query, "cv_intra")) {
                inp.cv_intra = v;
            }
            if let Some(v) = num(query, "dphi") {
                inp.dphi = v;
            }
            if let Some(v) = num(query, "coverage") {
                inp.data_coverage = v;
            }
            match G::compute(&inp, c) {
                Ok(out) => {
                    let body = json!({
                        "ok": true,
                        "format": "auto_env.guangxiang/v1",
                        "cluster": cluster,
                        "degraded": inp.degraded,
                        "no_grade": true,
                        "note": "S5 光相 GPI 模型（B1）：只建模型、degraded、不进判级、不接 pipeline；B2 等 lux/噪声/色温传感器",
                        "guangxiang": out,
                    });
                    respond(&mut stream, 200, "application/json; charset=utf-8", &body.to_string())
                }
                Err(e) => respond(&mut stream, 422, "application/json; charset=utf-8", &json!({"ok": false, "error": e}).to_string()),
            }
        }
        _ => respond(&mut stream, 404, "application/json; charset=utf-8", r#"{"error":"not found"}"#),
    }
}

/// 备份目录：显式配置优先，缺省 `<db 所在目录>/backups`
fn backup_dir_of(state: &AppState) -> String {
    if let Some(d) = &state.backup_dir {
        if !d.is_empty() {
            return d.clone();
        }
    }
    let p = std::path::Path::new(&state.db_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("backups").to_string_lossy().to_string(),
        _ => "backups".to_string(),
    }
}

/// 列备份目录下的 `*.db` 快照（新→旧；name/bytes/mtime_ms）
fn list_backups(dir: &str, limit: usize) -> Vec<Value> {
    let mut items: Vec<(String, u64, u64)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let path = ent.path();
            if path.extension().and_then(|e| e.to_str()) != Some("db") {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
            if name.starts_with('.') {
                continue;
            }
            let meta = match ent.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            items.push((name, meta.len(), mtime_ms));
        }
    }
    items.sort_by(|a, b| b.2.cmp(&a.2).then(b.0.cmp(&a.0)));
    items
        .into_iter()
        .take(limit)
        .map(|(name, bytes, mtime_ms)| json!({"name": name, "bytes": bytes, "mtime_ms": mtime_ms}))
        .collect()
}

/// UTC 紧凑时间戳 `YYYYMMDD_HHMMSS`（不读系统时钟的判据层不受影响，仅用于文件名）
fn now_utc_compact() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = crate::core::derive::civil_from_days(days);
    format!("{y:04}{m:02}{d:02}_{:02}{:02}{:02}", rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn write_sse_headers(stream: &mut TcpStream) -> std::io::Result<()> {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nX-Accel-Buffering: no\r\n\r\n";
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.as_bytes().len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::derive::codes;
    use std::time::Instant;

    const T_EVAL: i64 = 1_784_093_400_000; // 2026-07-15 13:30 +08:00
    const T_R: i64 = T_EVAL - 60_000; // 13:29；POST /events 的 eval_ts = max(reading.ts)
    const HOT_QYD: &str = "QYD-A-DF01-20260715-1329-001-v1";

    fn http(addr: std::net::SocketAddr, method: &str, path: &str, body: &str) -> (u16, String) {
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.as_bytes().len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            match s.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(_) => break,
            }
        }
        let text = String::from_utf8_lossy(&buf).to_string();
        let status = text.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|x| x.parse().ok()).unwrap_or(0);
        let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
        (status, body)
    }

    fn tmp_db(tag: &str) -> String {
        let p = std::env::temp_dir().join(format!("auto_env_test_{}_{}.db", tag, std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", p.display(), suffix));
        }
        p.to_string_lossy().to_string()
    }

    fn hot_readings(ts: i64) -> Vec<Reading> {
        // 干球 30℃ / RH 80% / 风速 0.2 / 辐射 300 / NH3 8 → M-HSI≈79.9（r≈0.79 ■3）、wind r=1.0（■3）
        vec![
            Reading::sample("DF01", "P1", codes::DRY_BULB, ts, 30.0, 0),
            Reading::sample("DF01", "P1", codes::RH, ts, 80.0, 0),
            Reading::sample("DF01", "P1", codes::WIND_SPEED, ts, 0.2, 0),
            Reading::sample("DF01", "P1", codes::SOLAR_RAD, ts, 300.0, 0),
            Reading::sample("DF01", "P1", codes::GAS_NH3, ts, 8.0, 0),
        ]
    }

    #[test]
    fn t10_end_to_end_post_events_decision_dashboard_and_webhook() {
        // —— mock webhook 服务
        let hook = TcpListener::bind("127.0.0.1:0").unwrap();
        let hook_addr = hook.local_addr().unwrap();
        let (hook_tx, hook_rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = hook.accept() {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    match s.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            let text = String::from_utf8_lossy(&buf);
                            if let Some(p) = text.find("\r\n\r\n") {
                                let cl = text[..p]
                                    .lines()
                                    .find_map(|l| l.strip_prefix("Content-Length: "))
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
                let _ = hook_tx.send(String::from_utf8_lossy(&buf).to_string());
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });

        // —— 起服务（带管线 + webhook）
        let db = tmp_db("t10");
        let opts = ServeOptions {
            pipeline: Some(SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"])),
            webhook: Some(format!("http://{hook_addr}/hook")),
        ..Default::default()
            };
        let state = build_state(&db, opts).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });

        // 1) POST /events → 入库 + 判级 + 落库 + webhook + 广播
        let body = serde_json::to_string(&hot_readings(T_R)).unwrap();
        let (st, resp) = http(addr, "POST", "/events", &body);
        assert_eq!(st, 200, "{resp}");
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["accepted"], 5);
        assert_eq!(v["inserted"], 5);
        assert_eq!(v["decision"]["level_group_issued"], 3);
        assert_eq!(v["decision"]["state"], "APPROVED");
        assert_eq!(v["decision"]["no_data"], false);
        assert_eq!(v["decision"]["qyd_id"], HOT_QYD);
        assert_eq!(v["push"]["channel"], "phone");
        assert_eq!(v["push"]["ok"], true);

        // 2) 幂等：重复 POST 同批读数 → inserted 0，决策同 id（INSERT OR IGNORE）
        let (st2, resp2) = http(addr, "POST", "/events", &body);
        assert_eq!(st2, 200);
        let v2: Value = serde_json::from_str(&resp2).unwrap();
        assert_eq!(v2["inserted"], 0);
        assert_eq!(v2["decision"]["inserted"], false);
        assert_eq!(v2["decision"]["decision_id"], v["decision"]["decision_id"]);

        // 3) 看板数据：/api/state 是最新建议（含措施与 expected）；/api/decisions 只有 1 条
        let (st3, state_body) = http(addr, "GET", "/api/state", "");
        assert_eq!(st3, 200);
        let sg: Value = serde_json::from_str(&state_body).unwrap();
        assert_eq!(sg["qyd_id"], HOT_QYD);
        assert_eq!(sg["level_group_issued"], 3);
        assert_eq!(sg["data_freshness"], "fresh");
        assert!(!sg["measures"].as_array().unwrap().is_empty());
        assert!(!sg["expected"].as_array().unwrap().is_empty());
        assert_eq!(sg["boundary"], "环境建议，不作用于动物；非诊断非处方");

        let (st4, dec_body) = http(addr, "GET", "/api/decisions?limit=5", "");
        assert_eq!(st4, 200);
        let dv: Value = serde_json::from_str(&dec_body).unwrap();
        assert_eq!(dv["decisions"].as_array().unwrap().len(), 1);
        assert_eq!(dv["decisions"][0]["qyd_id"], HOT_QYD);

        // 4) webhook 收到推送
        let req = hook_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(req.starts_with("POST /hook HTTP/1.1\r\n"), "{req}");
        assert!(req.contains("\"channel\":\"phone\""), "{req}");

        // 5) 静态看板可访问
        let (st5, html) = http(addr, "GET", "/", "");
        assert_eq!(st5, 200);
        assert!(html.contains("气阳环境自动化线 · 看板"));
        assert!(html.contains("EventSource('/events')"));

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    #[test]
    fn sse_snapshot_and_live_broadcast() {
        let db = tmp_db("sse");
        let opts = ServeOptions {
            pipeline: Some(SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"])),
            webhook: None,
        ..Default::default()
            };
        let state = build_state(&db, opts).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });

        // 先连 SSE（此时无决策 → 快照 "{}"）
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(format!("GET /events HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes()).unwrap();
        let mut acc = String::new();
        let mut tmp = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_secs(5);
        while !acc.contains("data: ") && Instant::now() < deadline {
            match s.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => acc.push_str(&String::from_utf8_lossy(&tmp[..n])),
                Err(_) => break,
            }
        }
        assert!(acc.contains("text/event-stream"), "{acc}");
        assert!(acc.contains("data: {}"), "初始快照: {acc}");

        // POST 读数 → 触发判级 → 广播
        let body = serde_json::to_string(&hot_readings(T_R)).unwrap();
        let (st, _) = http(addr, "POST", "/events", &body);
        assert_eq!(st, 200);

        // SSE 连接应收到包含新 qyd_id 的 data 帧
        let deadline = Instant::now() + Duration::from_secs(5);
        while !acc.contains(HOT_QYD) && Instant::now() < deadline {
            match s.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => acc.push_str(&String::from_utf8_lossy(&tmp[..n])),
                Err(_) => break,
            }
        }
        assert!(acc.contains(HOT_QYD), "SSE 未收到广播: {acc}");

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    #[test]
    fn mqtt_client_receives_publish_and_maps_to_reading() {
        use crate::mqtt::{self, MqttClient, Packet};
        // 本地 mock broker：CONNACK → 收 SUBSCRIBE → SUBACK → 推 1 条 PUBLISH → 收 PUBACK
        let broker = TcpListener::bind("127.0.0.1:0").unwrap();
        let b_addr = broker.local_addr().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let (mut s, _) = broker.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            // CONNECT
            while mqtt::decode_packet(&buf).is_none() {
                let n = s.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
            }
            let (_, used) = mqtt::decode_packet(&buf).unwrap();
            buf.drain(..used);
            s.write_all(&mqtt::encode_connack(false, 0)).unwrap();
            // SUBSCRIBE
            while mqtt::decode_packet(&buf).is_none() {
                let n = s.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
            }
            let (_, used) = mqtt::decode_packet(&buf).unwrap();
            buf.drain(..used);
            s.write_all(&mqtt::encode_suback(1, &[1])).unwrap();
            // PUBLISH（QoS1）
            let payload = br#"{"value":30.5,"ts":1784093340000}"#;
            s.write_all(&mqtt::encode_publish("qiyang/DF01/P1/QR.RA.01", payload, Some(5))).unwrap();
            // 等 PUBACK
            while mqtt::decode_packet(&buf).is_none() {
                let n = s.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
            }
            let (pkt, _) = mqtt::decode_packet(&buf).unwrap();
            let _ = tx.send(format!("{pkt:?}"));
        });

        let mut c = MqttClient::connect(&b_addr.to_string(), "auto_env_test", 30, Duration::from_secs(3)).unwrap();
        c.subscribe(1, &["qiyang/+/+/+"]).unwrap();
        // 读到 PUBLISH（可能先收到 PINGRESP 等，这里循环读）
        let mut got = None;
        for _ in 0..5 {
            match c.read_packet().unwrap() {
                Some(Packet::Publish { topic, payload, packet_id, .. }) => {
                    got = Some((topic, payload, packet_id));
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
        let (topic, payload, pid) = got.expect("未收到 PUBLISH");
        c.puback(pid.unwrap()).unwrap();
        let r = mqtt::topic_to_reading(&topic, "qiyang", &payload, 0, None).unwrap();
        assert_eq!((r.site_id.as_str(), r.point_id.as_str(), r.code.as_str(), r.value, r.ts), ("DF01", "P1", "QR.RA.01", 30.5, 1_784_093_340_000));
        let ack = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(ack.contains("PubAck(5)"), "{ack}");
    }

    #[test]
    fn t8_flywheel_candidate_replay_web_import_and_new_version_takes_effect() {
        let db = tmp_db("t8");
        let opts = ServeOptions {
            pipeline: Some(SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"])),
            webhook: None,
        ..Default::default()
            };
        let state = build_state(&db, opts).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });

        // 5 批读数，每 30 min 一批，干球逐批降 1℃ → 观测变化小于先验预测
        let step: i64 = 30 * 60 * 1000;
        for k in 0..5i64 {
            let ts = T_R + k * step;
            let mut rs = hot_readings(ts);
            rs[0].value = 30.0 - k as f64; // 干球
            let body = serde_json::to_string(&rs).unwrap();
            let (st, resp) = http(addr, "POST", "/events", &body);
            assert_eq!(st, 200, "{resp}");
        }

        // 库外工具：生成候选配置（确定性；也可由 CLI flywheel 产出）
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        let cand = {
            let conn = store::open(&db).unwrap();
            let c = crate::flywheel::build_candidate(&conn, &ctx, step).unwrap();
            assert!(!c.changed.is_empty(), "应拟合出变更: {:?}", c.evidence);
            c
        };

        // 1) 未确认 → 只回放对比，不生效
        let req1 = serde_json::json!({"candidate": cand, "confirm": false, "horizon_min": 30});
        let (st1, r1) = http(addr, "POST", "/config/import", &serde_json::to_string(&req1).unwrap());
        assert_eq!(st1, 200, "{r1}");
        let v1: Value = serde_json::from_str(&r1).unwrap();
        assert_eq!(v1["applied"], false);
        assert_eq!(v1["needs_confirm"], true);
        assert_eq!(v1["replay"]["pass"], true, "{r1}");
        let (_, cfg0) = http(addr, "GET", "/config", "");
        let c0: Value = serde_json::from_str(&cfg0).unwrap();
        assert!(c0["active_version"].is_null(), "未确认不应生效: {cfg0}");

        // 2) 人工确认 → 回放通过 → append 新版本并生效
        let req2 = serde_json::json!({"candidate": cand, "confirm": true, "actor": "tester", "ts": T_EVAL, "horizon_min": 30});
        let (st2, r2) = http(addr, "POST", "/config/import", &serde_json::to_string(&req2).unwrap());
        assert_eq!(st2, 200, "{r2}");
        let v2: Value = serde_json::from_str(&r2).unwrap();
        assert_eq!(v2["applied"], true, "{r2}");
        assert_eq!(v2["result"]["version"], "QY-PC-1.2");
        let (_, cfg1) = http(addr, "GET", "/config", "");
        let c1: Value = serde_json::from_str(&cfg1).unwrap();
        assert_eq!(c1["active_version"], "QY-PC-1.2");
        assert_eq!(c1["effects_source"], "flywheel");
        assert!(!c1["config_log"].as_array().unwrap().is_empty());

        // 3) 后续读数用新版本跑：suggest 带新 config_version，expected 依据说明来自飞轮标定
        let ts_new = T_R + 5 * step;
        let mut rs = hot_readings(ts_new);
        rs[0].value = 25.0;
        let (st3, _) = http(addr, "POST", "/events", &serde_json::to_string(&rs).unwrap());
        assert_eq!(st3, 200);
        let (_, state_body) = http(addr, "GET", "/api/state", "");
        let sg: Value = serde_json::from_str(&state_body).unwrap();
        assert_eq!(sg["config_version"], "QY-PC-1.2", "{state_body}");
        assert!(sg["expected"].as_array().unwrap().iter().all(|e| e["basis"].as_str().unwrap_or("").contains("飞轮标定配置")));

        // 4) 重复导入同版本 → 409（append-only 不覆盖旧版本）
        let req3 = serde_json::json!({"candidate": cand, "confirm": true, "actor": "tester", "ts": T_EVAL + 1, "horizon_min": 30});
        let (st4, r4) = http(addr, "POST", "/config/import", &serde_json::to_string(&req3).unwrap());
        assert_eq!(st4, 409, "{r4}");

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    #[test]
    fn serve_mqtt_thread_ingests_publishes_and_runs_pipeline() {
        use crate::mqtt;
        // mock broker
        let broker = TcpListener::bind("127.0.0.1:0").unwrap();
        let b_addr = broker.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = broker.accept() {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while mqtt::decode_packet(&buf).is_none() {
                    let Ok(n) = s.read(&mut tmp) else { return };
                    if n == 0 { return; }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let (_, used) = mqtt::decode_packet(&buf).unwrap();
                buf.drain(..used);
                let _ = s.write_all(&mqtt::encode_connack(false, 0));
                while mqtt::decode_packet(&buf).is_none() {
                    let Ok(n) = s.read(&mut tmp) else { return };
                    if n == 0 { return; }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let (_, used) = mqtt::decode_packet(&buf).unwrap();
                buf.drain(..used);
                let _ = s.write_all(&mqtt::encode_suback(1, &[1]));
                let ts = T_R;
                for (code, val) in [(codes::DRY_BULB, 30.0), (codes::RH, 80.0), (codes::WIND_SPEED, 0.2), (codes::SOLAR_RAD, 300.0), (codes::GAS_NH3, 8.0)] {
                    let topic = format!("qiyang/DF01/P1/{code}");
                    let payload = format!(r#"{{"value":{val},"ts":{ts}}}"#);
                    let _ = s.write_all(&mqtt::encode_publish(&topic, payload.as_bytes(), Some(7)));
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        let db = tmp_db("mqttserve");
        let opts = ServeOptions {
            pipeline: Some(SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"])),
            mqtt_broker: Some(b_addr),
            mqtt_topic_root: Some("qiyang".into()),
            ..Default::default()
        };
        let state = build_state(&db, opts).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });
        // 等 MQTT 线程入库并跑完管线
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut sg: Option<Value> = None;
        while Instant::now() < deadline {
            let (st, body) = http(addr, "GET", "/api/state", "");
            if st == 200 && !body.contains("no_decisions_yet") {
                sg = serde_json::from_str(&body).ok();
                if sg.as_ref().map(|v| v.get("measures").is_some()).unwrap_or(false) { break; }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let sg = sg.expect("MQTT 入库后应出决策");
        assert_eq!(sg["site_id"], "DF01");
        assert_eq!(sg["config_version"], crate::contract::profiles_version());
        let conn = store::open(&db).unwrap();
        assert_eq!(store::count_readings(&conn).unwrap(), 5);
        assert!(store::count_decisions(&conn).unwrap() >= 1, "MQTT 五条读数陆续到达会各触发一轮，至少 1 条决策");
        drop(conn);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    #[test]
    fn post_events_without_pipeline_only_ingests() {
        let db = tmp_db("ingestonly");
        let state = build_state(&db, ServeOptions::default()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });
        let body = serde_json::to_string(&hot_readings(T_R)).unwrap();
        let (st, resp) = http(addr, "POST", "/events", &body);
        assert_eq!(st, 200);
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["inserted"], 5);
        assert!(v.get("decision").is_none());
        let (_, s) = http(addr, "GET", "/api/state", "");
        assert!(s.contains("no_decisions_yet"), "{s}");
        let (st_cfg, cfg_body) = http(addr, "POST", "/config/import", "{}");
        assert_eq!(st_cfg, 400, "无管线时导入候选配置应 400: {cfg_body}");
        let (st_get, cfg_get) = http(addr, "GET", "/config", "");
        assert_eq!(st_get, 200);
        let cg: Value = serde_json::from_str(&cfg_get).unwrap();
        assert_eq!(cg["effects_source"], "contract");
        assert!(cg["active_version"].is_null());
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    #[test]
    fn dashboard_reads_api_returns_latest_readings_and_names() {
        let db = tmp_db("dashapi");
        let state = build_state(&db, ServeOptions::default()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });
        // 空库：items 为空、不报错
        let (st0, b0) = http(addr, "GET", "/api/readings", "");
        assert_eq!(st0, 200, "{b0}");
        let v0: Value = serde_json::from_str(&b0).unwrap();
        assert_eq!(v0["items"].as_array().unwrap().len(), 0);

        // 送 5 条读数（无管线，只入库）
        let body = serde_json::to_string(&hot_readings(T_R)).unwrap();
        let (st1, _) = http(addr, "POST", "/events", &body);
        assert_eq!(st1, 200);

        let (st2, b2) = http(addr, "GET", "/api/readings?limit=10", "");
        assert_eq!(st2, 200, "{b2}");
        let v2: Value = serde_json::from_str(&b2).unwrap();
        let items = v2["items"].as_array().unwrap();
        assert_eq!(items.len(), 5, "{b2}");
        // 倒序：最新 ts 在前
        assert_eq!(items[0]["ts"], T_R);
        // 中文名 + 缺省单位补齐（Reading::sample 未带 unit）
        let dry = items.iter().find(|x| x["code"] == "QR.RA.01").unwrap();
        assert_eq!(dry["name"], "干球温度");
        assert_eq!(dry["unit"], "℃");
        let rh = items.iter().find(|x| x["code"] == "QR.RA.02").unwrap();
        assert_eq!(rh["name"], "相对湿度");
        assert_eq!(rh["unit"], "%");

        // 站点过滤：不存在的站点 → 空列表
        let (st3, b3) = http(addr, "GET", "/api/readings?site=NOPE", "");
        assert_eq!(st3, 200);
        let v3: Value = serde_json::from_str(&b3).unwrap();
        assert_eq!(v3["items"].as_array().unwrap().len(), 0);
        // 存在的站点（Reading::sample 的 site=DF01）→ 5 条
        let (_, b4) = http(addr, "GET", "/api/readings?site=DF01", "");
        let v4: Value = serde_json::from_str(&b4).unwrap();
        assert_eq!(v4["items"].as_array().unwrap().len(), 5);
        // limit 生效
        let (_, b5) = http(addr, "GET", "/api/readings?limit=2", "");
        let v5: Value = serde_json::from_str(&b5).unwrap();
        assert_eq!(v5["items"].as_array().unwrap().len(), 2);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    #[test]
    fn summary_and_devices_apis_reflect_db_state() {
        let db = tmp_db("dashsum");
        let opts = ServeOptions {
            pipeline: Some(SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"])),
            webhook: None,
            ..Default::default()
        };
        let state = build_state(&db, opts).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });
        // 空库 summary
        let (st0, s0) = http(addr, "GET", "/api/summary", "");
        assert_eq!(st0, 200, "{s0}");
        let v0: Value = serde_json::from_str(&s0).unwrap();
        assert_eq!(v0["counts"]["readings"], 0);
        assert_eq!(v0["counts"]["decisions"], 0);
        assert!(v0["watermark_ts"].is_null());
        assert_eq!(v0["active_config_version"].as_str(), None);
        assert_eq!(v0["site_id"], "DF01");
        assert_eq!(v0["profile"], "air:Z1.2");

        // 送一批热读数 → 入库 + 管线 + 决策
        let body = serde_json::to_string(&hot_readings(T_R)).unwrap();
        let (st1, resp1) = http(addr, "POST", "/events", &body);
        assert_eq!(st1, 200, "{resp1}");
        let (st2, s2) = http(addr, "GET", "/api/summary", "");
        assert_eq!(st2, 200);
        let v2: Value = serde_json::from_str(&s2).unwrap();
        assert_eq!(v2["counts"]["readings"], 5);
        assert_eq!(v2["counts"]["decisions"], 1);
        assert_eq!(v2["watermark_ts"], T_R);
        // 最新决策摘要（渲染横幅用）
        assert_eq!(v2["latest"]["qyd_id"], HOT_QYD);
        assert_eq!(v2["latest"]["level_group_issued"], 3);
        // 站点总览：DF01 有 5 读数、1 决策、发布级 3
        let sites = v2["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 1, "{s2}");
        assert_eq!(sites[0]["site_id"], "DF01");
        assert_eq!(sites[0]["readings"], 5);
        assert_eq!(sites[0]["decisions"], 1);
        assert_eq!(sites[0]["level_group_issued"], 3);
        assert_eq!(sites[0]["qyd_id"], HOT_QYD);

        // 设备事件：空库 → 空
        let (st3, d0) = http(addr, "GET", "/api/devices?limit=10", "");
        assert_eq!(st3, 200, "{d0}");
        let dv0: Value = serde_json::from_str(&d0).unwrap();
        assert!(dv0["items"].is_array());
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    /// 外置 tick（独立进程 15 min 直接写库）→ serve 的 /api/summary.latest 与 /api/state
    /// 必须跟到最新决策（而不是 serve 启动时缓存的旧 payload）；/api/decisions 本来就查库。
    #[test]
    fn summary_latest_and_state_reflect_rows_written_by_external_tick_process() {
        let db = tmp_db("exttick");
        let opts = ServeOptions {
            pipeline: Some(SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"])),
            webhook: None,
            ..Default::default()
        };
        let state = build_state(&db, opts.clone()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });

        // ① serve 起来时库是空的；外部进程（另开连接，模拟 tick.sh）写一批读数 + 跑一轮管线
        let ctx = SiteContext::new("DF01/barn_south", "air:Z1.2", &["P1"]);
        {
            let conn = store::open(&db).unwrap();
            for r in hot_readings(T_R) {
                store::insert_reading(&conn, &r).unwrap();
            }
            let out = crate::pipeline::run_cycle(&conn, &ctx, T_R).unwrap();
            assert!(out.inserted, "外部 tick 应插入新决策");
        }
        // ② 无 POST /events 的情况下，summary.latest / state 应反映刚写入决策（不是 no_decisions_yet）
        let (st, body) = http(addr, "GET", "/api/summary", "");
        assert_eq!(st, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["counts"]["decisions"], 1);
        assert_eq!(v["latest"]["qyd_id"], HOT_QYD, "summary.latest 应是最新决策: {body}");
        assert_eq!(v["latest"]["level_group_issued"], 3);
        let (_, state_body) = http(addr, "GET", "/api/state", "");
        assert!(state_body.contains(HOT_QYD), "/api/state 应返回最新 payload: {state_body}");
        assert!(state_body.contains("level_group_issued"));

        // ③ 再来一轮外部写入（新时刻，读数值不同）→ 两个接口都要跟到第二条
        let t2 = T_R + 15 * 60_000;
        {
            let conn = store::open(&db).unwrap();
            let mut rs = hot_readings(t2);
            rs[0].value = 29.0; // 干球略降，仍热
            for r in &rs {
                store::insert_reading(&conn, r).unwrap();
            }
            let out = crate::pipeline::run_cycle(&conn, &ctx, t2).unwrap();
            assert!(out.inserted, "第二次外部 tick 也应插入");
        }
        let (_, body2) = http(addr, "GET", "/api/summary", "");
        let v2: Value = serde_json::from_str(&body2).unwrap();
        assert_eq!(v2["counts"]["decisions"], 2);
        assert_eq!(v2["latest"]["qyd_id"], "QYD-A-DF01-20260715-1344-001-v1", "{body2}");
        let (_, state_body2) = http(addr, "GET", "/api/state", "");
        assert!(state_body2.contains("QYD-A-DF01-20260715-1344-001-v1"), "{state_body2}");
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    /// 12-21：/api/time 返回服务器时间（ms + ISO）+ NTP 状态（结构自洽；不要求测试机真同步）
    #[test]
    fn api_time_returns_server_clock_and_ntp_status() {
        let db = tmp_db("timeapi");
        let state = build_state(&db, ServeOptions::default()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });
        let (st, body) = http(addr, "GET", "/api/time", "");
        assert_eq!(st, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        let now_ms = v["now_ms"].as_i64().expect("now_ms");
        let sys_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
        assert!((sys_ms - now_ms).abs() < 5000, "now_ms 应接近系统时钟: {now_ms} vs {sys_ms}");
        assert!(v["iso_utc"].as_str().unwrap_or("").ends_with('Z'), "{body}");
        assert_eq!(v["tz_offset_min"], 480);
        let ntp = &v["ntp"];
        assert!(ntp["service"].is_string(), "{body}");
        assert!(ntp["synced"].is_boolean(), "{body}");
        assert!(ntp.get("offset_ms").is_some(), "offset_ms 字段应存在（可 null）: {body}");
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{db}{suffix}"));
        }
    }

    #[test]
    fn dashboard_html_contains_live_management_sections() {
        // 静态看板已升级为实时管理界面：保留原有锚点，新增读数/站点/设备/曲线区
        for needle in [
            "气阳环境自动化线 · 看板",
            "EventSource('/events')",
            "② 实时读数",
            "/api/readings",
            "/api/summary",
            "/api/devices",
            "站点总览",
            "renderLiveChart",
            "影子指令 / 设备事件",
            "判据分级",
            "触发判据",
            "措施（D.6）",
            "候选配置导入",
        ] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少: {needle}");
        }
        // 四象通俗视图（原文 3.1 微气候四象）：风雨雷电卡片 + 措施人话 + 专业视图折叠
        for needle in [
            "sg-xiang",
            "sg-plain",
            "sg-actions",
            "sg-pro",
            "xiang-grid",
            "renderXiang",
            "MEASURE_PLAIN",
            "专业视图",
            "雷",
            "电",
        ] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少四象视图元素: {needle}");
        }
        // 浅色中国水墨风主题（12-16；风雨雷电源自传统，改浅色宣纸底）
        for needle in ["--paper:#f6f1e6", "--ink:#101a22", "--cinnabar:#b23a2b", "浅色中国水墨风", "xiang-ic", "xiang-strip", "gauge", "Songti SC"] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少水墨主题样式: {needle}");
        }
        // 该怎么做（12-16）：动作卡片（编号徽章/做法/时长/代码标签）+ 做完预计
        for needle in ["act-num", "act-sub", "act-code", "act-help", "做完预计", "MEASURE_MIN"] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少动作卡片元素: {needle}");
        }
        // 第一屏可视化四件套（12-16）：等级色条 / S_QY 表盘 / 24h 趋势 / 读数色点 / 图例
        for needle in ["kpi-calc", "sqy-dial", "renderSqyDial", "trend-chart", "renderTrend24h", "dotHtml", "live-legend", "24 小时趋势"] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少可视化元素: {needle}");
        }
        // 实时读数通俗化（12-16）：表头改人话 + 说明行 + 每行意思列
        for needle in ["live-help", "在哪测的", "测了什么", "意思是", "liveMeaning", "pointCn", "SRC_CN"] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少读数通俗化元素: {needle}");
        }
        // 12-21 管理界面增强：实时时钟（YYYY-MM-DD HH:MM:SS）+ NTP 徽章 + 24h 趋势重写
        // （黑双横线分界 12-21 中午按用户意见已去掉：不得再出现 hr2 / double）
        for needle in [
            "hdr-ntp",
            "hdr-tz",
            "pullTime",
            "/api/time",
            "fmtClock",
            "renderTrend24h",
            "devicePixelRatio",
            "trendHover",
            "自适应窗口",
        ] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少 12-21 增强元素: {needle}");
        }
        for banned in ["hr2", "border-top:4px double"] {
            assert!(!INDEX_HTML.contains(banned), "dashboard.html 不应再有黑双横线分界: {banned}");
        }
        // 界面优化：读数过滤/搜索、相对时间、时区标注、决策选中高亮、错误提示框
        for needle in [
            "live-filt",
            "live-q",
            "applyLiveFilter",
            "fmtAgo",
            "tzLabel",
            "errbox",
            "tr.sel",
        ] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少界面优化元素: {needle}");
        }
        // v0.3 数据库备份卡片（12-19）：状态/立即备份/下载入口 + 说明
        for needle in ["⑥ 数据库备份", "btn-backup", "btn-backup-dl", "pullBackup", "doBackup", "fmtBytes", "/api/backup", "download"] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少数据库备份元素: {needle}");
        }
        // ⑧ 厩舍阳宅卡片（12-20 收口）：默认隐藏 + 只读 /api/residence
        for needle in ["⑧ 厩舍阳宅", "card-res", "btn-res", "btn-res-on", "btn-res-off", "pullResidence", "/api/residence", "data-res-cluster", "qy_res_card"] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少阳宅旁路卡片元素: {needle}");
        }
        // 卡片默认关：style 里带 display:none（开状态由 localStorage 控制）
        assert!(INDEX_HTML.contains(r#"id="card-res" style="display:none""#), "阳宅卡默认应隐藏（默认关）");
        // 收口端点出现在 ⑦ 说明
        for needle in ["/api/residence", "/api/hcsi", "/api/guangxiang"] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 说明区缺少端点: {needle}");
        }
        // ⑨ 只读旁路卡（HCSI 热应激 / 光相 GPI）：看板内同风格卡片，只读 /api/hcsi + /api/guangxiang
        for needle in [
            "⑨ 只读旁路",
            "card-bypass",
            "hcsi-out",
            "gx-out",
            "bp-raw",
            "pullHcsi",
            "pullGx",
            "pullBypass",
            "data-hcsi-profile",
            "data-gx-cluster",
            "btn-bp",
        ] {
            assert!(INDEX_HTML.contains(needle), "dashboard.html 缺少只读旁路卡片元素: {needle}");
        }
        // 时间显示已去掉伪秒级（fmtTs 不再用 second 选项）
        assert!(!INDEX_HTML.contains("second:'2-digit'"), "fmtTs 不应再输出秒位");
        // 代码中文名表：API 返回中文名（干球温度 / 风速）
        assert_eq!(code_display("QR.RA.01").0, "干球温度");
        assert_eq!(code_display("QW.WC.01"), ("风速", Some("m/s")));
        assert_eq!(code_display("LG.FEED").0, "采食量");
        assert_eq!(code_display("NO.SUCH.CODE").0, "");
    }

    #[test]
    fn backup_apis_list_create_and_download() {
        let db = tmp_db("backup_api");
        let bkdir = std::env::temp_dir().join(format!("auto_env_bkdir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bkdir);
        let state = build_state(
            &db,
            ServeOptions { backup_dir: Some(bkdir.to_string_lossy().to_string()), ..Default::default() },
        )
        .unwrap();
        // 写一条读数，确保库内有数据
        {
            let conn = state.db.lock().unwrap();
            let r = Reading::sample("DF01", "P1", codes::DRY_BULB, 1_784_093_400_000, 13.8, 0);
            store::insert_reading(&conn, &r).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let st = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if let Ok(s) = stream {
                    let _ = handle(s, &st);
                }
            }
        });
        // 1) GET /api/backup → 状态 + 空备份列表
        let (s0, b0) = http(addr, "GET", "/api/backup", "");
        assert_eq!(s0, 200);
        let v0: Value = serde_json::from_str(&b0).unwrap();
        assert_eq!(v0["db"]["readings"], 1);
        assert!(v0["backups"].as_array().unwrap().is_empty());
        assert_eq!(v0["backup_dir"], bkdir.to_string_lossy().to_string());
        // 2) POST /api/backup → ok + 生成一个 .db 快照文件
        let (s1, b1) = http(addr, "POST", "/api/backup", "");
        assert_eq!(s1, 200, "body={b1}");
        let v1: Value = serde_json::from_str(&b1).unwrap();
        assert_eq!(v1["ok"], true);
        assert_eq!(v1["backup"]["counts"]["readings"], 1);
        assert_eq!(v1["backup"]["integrity_ok"], true);
        let target = v1["backup"]["target"].as_str().unwrap().to_string();
        assert!(std::path::Path::new(&target).exists(), "快照文件应存在: {target}");
        assert_eq!(v1["backups"].as_array().unwrap().len(), 1);
        // 3) GET /api/backup 再查 → 列表含 1 个
        let (s2, b2) = http(addr, "GET", "/api/backup", "");
        assert_eq!(s2, 200);
        let v2: Value = serde_json::from_str(&b2).unwrap();
        assert_eq!(v2["backups"].as_array().unwrap().len(), 1);
        assert_eq!(v2["backups"][0]["bytes"].as_u64().unwrap() > 0, true);
        // 4) GET /api/backup/download → 二进制 SQLite 文件（头 16 字节 "SQLite format 3\0"）
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(b"GET /api/backup/download HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        loop {
            match s.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(_) => break,
            }
        }
        let head_end = find_subslice(&buf, b"\r\n\r\n").expect("响应含头体分隔") + 4;
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        assert!(head.starts_with("HTTP/1.1 200 OK"), "head={}", &head[..head.len().min(80)]);
        assert!(head.contains("attachment"));
        assert!(head.contains("X-Backup-Readings: 1"), "head={head}");
        let body = &buf[head_end..];
        assert!(body.len() >= 100, "下载体过小: {}", body.len());
        assert_eq!(&body[..16], b"SQLite format 3\0");
        // 5) 无 backup_dir 时缺省目录是 <db 目录>/backups
        let st2 = build_state(&db, ServeOptions::default()).unwrap();
        let dflt = backup_dir_of(&st2);
        assert!(dflt.ends_with("backups"), "dflt={dflt}");
        let _ = std::fs::remove_dir_all(&bkdir);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", db, suffix));
        }
    }

    /// S2（项 C）：POST /api/interface —— 只读一次性返回，不判等级、不落库
    #[test]
    fn interface_api_is_read_only_one_shot() {
        let db = tmp_db("iface");
        let state = build_state(&db, ServeOptions::default()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });
        // D.21 型数据：site VH01，B1 干球 18.6，WX.T2M 15.2（各 1 小时 × 2 天，共 2 valid readings + RH）
        let t0: i64 = 1_794_240_000_000; // 2026-11-10 00:00 +08
        let mut rs: Vec<Value> = Vec::new();
        for h in 0..4i64 {
            let ts = t0 + h * 3_600_000;
            rs.push(serde_json::json!({"reading_id": format!("VH01|B1|QR.RA.01|{ts}|0"), "ts": ts, "site_id": "VH01", "unit_id": "balcony_box", "point_id": "B1", "medium": "air", "code": "QR.RA.01", "value": 18.6, "source": "sensor"}));
            rs.push(serde_json::json!({"reading_id": format!("VH01|WX|WX.T2M|{ts}|0"), "ts": ts, "site_id": "VH01", "unit_id": "", "point_id": "WX", "medium": "air", "code": "WX.T2M", "value": 15.2, "source": "model"}));
        }
        let body = serde_json::json!({
            "requester": "宋术", "site_id": "VH01", "unit_id": "balcony_box", "point_id": "B1",
            "window_from_ms": t0, "window_to_ms": t0 + 4 * 3_600_000, "eval_ts": t0 + 5 * 3_600_000,
            "profile": "", "tz_offset_min": 480, "t_base": 10.0, "readings": rs
        });
        let (st, resp) = http(addr, "POST", "/api/interface", &body.to_string());
        assert_eq!(st, 200, "{resp}");
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["type"], "I");
        assert_eq!(v["no_grade"], true);
        assert_eq!(v["valid_until"], "one_shot");
        assert!((v["i"]["ib01"]["add_micro"].as_f64().unwrap() - 8.6 * 4.0).abs() < 0.05, "{}", v["i"]["ib01"]);
        assert!((v["i"]["ib01"]["add_station"].as_f64().unwrap() - 5.2 * 4.0).abs() < 0.05);
        // 不落库：请求前后决定性表与读表都没有新增（没有 interface 表，也没有决策）
        let conn2 = crate::store::open(&db).unwrap();
        assert_eq!(crate::store::count_decisions(&conn2).unwrap(), 0, "interface 不应写 decisions");
        assert_eq!(crate::store::table_exists(&conn2, "interface_orders").unwrap(), false);
        // 无 readings 时从库读（库为空 → 仍 200，ADD 0）
        let body2 = serde_json::json!({
            "requester": "宋术", "site_id": "VH01", "unit_id": "balcony_box", "point_id": "B1",
            "window_from_ms": t0, "window_to_ms": t0 + 4 * 3_600_000, "eval_ts": t0 + 5 * 3_600_000,
            "profile": "", "tz_offset_min": 480
        });
        let (st2, resp2) = http(addr, "POST", "/api/interface", &body2.to_string());
        assert_eq!(st2, 200, "{resp2}");
        let v2: Value = serde_json::from_str(&resp2).unwrap();
        assert_eq!(v2["i"]["ib01"]["add_micro"], 0.0);
        // 非法请求 → 400
        let (st3, _) = http(addr, "POST", "/api/interface", "not json");
        assert_eq!(st3, 400);
        let _ = std::fs::remove_file(&db);
    }

    /// S3/S4/S5 收口：/api/residence、/api/hcsi、/api/guangxiang —— 只读旁路，不落库、不进判级
    #[test]
    fn bypass_apis_residence_hcsi_guangxiang_are_read_only() {
        let db = tmp_db("bypass");
        let state = build_state(&db, ServeOptions::default()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let _ = serve_listener(listener, state);
        });
        let t = T_EVAL;
        // 写：干球 30°C（奶牛 UCT 25 → HCSI=5.0）
        {
            let conn = crate::store::open(&db).unwrap();
            let r = Reading::sample("DF01", "P1", codes::DRY_BULB, t - 1000, 30.0, 0);
            crate::store::insert_reading(&conn, &r).unwrap();
        }
        // —— /api/hcsi：奶牛档案有 hcsi_defaults
        let (st, body) = http(addr, "GET", &format!("/api/hcsi?profile=air:Z1.2&point=P1&at={t}"), "");
        assert_eq!(st, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["no_grade"], true);
        assert_eq!(v["format"], "auto_env.hcsi/v1");
        assert_eq!(v["params"]["t_tn"], 25.0);
        assert_eq!(v["params"]["w_s"], 1.0);
        assert_eq!(v["stats"]["n"], 1);
        assert!((v["stats"]["max"].as_f64().unwrap() - 5.0).abs() < 1e-9, "{body}");
        assert!((v["bypass"]["points"][0]["hcsi"].as_f64().unwrap() - 5.0).abs() < 1e-9, "{body}");
        // 水介质无 hcsi_defaults → 422（不编造）
        let (st, _) = http(addr, "GET", &format!("/api/hcsi?profile=water:Z6.1&point=P1&at={t}"), "");
        assert_eq!(st, 422);
        // 未知档案 → 400
        let (st, _) = http(addr, "GET", &format!("/api/hcsi?profile=air:NOPE&at={t}"), "");
        assert_eq!(st, 400);

        // —— /api/residence：无静态参数 → 缺 ◆ → 告急 + provisional（不编造）
        let (st, body) = http(addr, "GET", &format!("/api/residence?cluster=Z1.1&site=DF01&at={t}"), "");
        assert_eq!(st, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["no_grade"], true);
        assert_eq!(v["cluster"], "Z1.1");
        assert_eq!(v["residence"]["cluster"], "Z1.1");
        assert_eq!(v["residence"]["provisional"], true);
        assert_eq!(v["residence"]["grade"], "告急");
        assert!(!v["residence"]["nn_missing"].as_array().unwrap().is_empty());
        // veto → 不合规
        let (st, body) = http(addr, "GET", &format!("/api/residence?cluster=Z1.1&site=DF01&at={t}&veto=1"), "");
        assert_eq!(st, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["residence"]["grade"], "不合规");
        // 未知簇 → 400
        let (st, _) = http(addr, "GET", &format!("/api/residence?cluster=Z9.9&at={t}"), "");
        assert_eq!(st, 400);

        // —— /api/guangxiang：D.19.1 fixture → GPI≈34.21 暗 / degraded
        let (st, body) = http(addr, "GET", "/api/guangxiang?cluster=Z2.1&fixture=d19_1", "");
        assert_eq!(st, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["no_grade"], true);
        assert_eq!(v["degraded"], true);
        assert!((v["guangxiang"]["gpi"].as_f64().unwrap() - 34.2088).abs() < 0.01, "{body}");
        assert_eq!(v["guangxiang"]["level"], "暗");
        assert_eq!(v["guangxiang"]["degraded"], true);
        // 未知簇 → 400
        let (st, _) = http(addr, "GET", "/api/guangxiang?cluster=Z9.9&fixture=d19_1", "");
        assert_eq!(st, 400);
        // 无观测（非 fixture）→ 200 且全缺相（不编造）
        let (st, body) = http(addr, "GET", "/api/guangxiang?cluster=Z2.1", "");
        assert_eq!(st, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        let dropped = v["guangxiang"]["aspects"].as_object().unwrap().values().all(|a| a["dropped"] == true);
        assert!(dropped, "无观测输入应四相全置空: {body}");

        // 只读：三个端点都不落库（decisions 仍 0；无新表）
        let conn2 = crate::store::open(&db).unwrap();
        assert_eq!(crate::store::count_decisions(&conn2).unwrap(), 0, "旁路 API 不应写 decisions");
        let _ = std::fs::remove_file(&db);
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", db, suffix));
        }
    }
}
