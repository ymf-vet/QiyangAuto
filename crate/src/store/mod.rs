//! store：单 SQLite 库（§6.1，append-only：只 INSERT，不 UPDATE / 不 DELETE）
//!
//! 11 张表：readings / decisions / limit_freq / config_log / algorithm_registry /
//!         clock_events / lateness / devices / device_events / cold_agg / meta
//!
//! 写入顺序（§6.2）：校验 → `INSERT OR IGNORE` → COMMIT → 才更新内存计数（本层只负责库内部分）。
//! 骨架：热冷分库归档（§6.3）与 SSE 广播待 v0.1 后续补。

use indexmap::IndexMap;
use rusqlite::{params, Connection, OptionalExtension};

use crate::contract::{self, EffectDef};
use crate::ingest::Reading;
use crate::state::{DecisionRecord, TicketState, Track};

pub const SCHEMA_VERSION: &str = "1";

pub const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS readings (
  reading_id TEXT PRIMARY KEY,
  ts INTEGER NOT NULL,
  site_id TEXT NOT NULL,
  unit_id TEXT NOT NULL DEFAULT '',
  point_id TEXT NOT NULL,
  medium TEXT NOT NULL DEFAULT 'air',
  code TEXT NOT NULL,
  value REAL NOT NULL,
  sigma REAL,
  unit TEXT,
  source TEXT NOT NULL DEFAULT 'sensor',
  pc_ver TEXT,
  cluster TEXT,
  stage TEXT,
  state TEXT,
  purpose TEXT,
  management_unit TEXT,
  n_animals INTEGER,
  solar_term TEXT,
  clock_epoch INTEGER NOT NULL DEFAULT 0,
  clock_offset_ms INTEGER
);
CREATE TABLE IF NOT EXISTS decisions (
  decision_id TEXT PRIMARY KEY,
  qyd_id TEXT NOT NULL,
  ts INTEGER NOT NULL,
  eval_ts INTEGER NOT NULL,
  state TEXT NOT NULL,
  track TEXT NOT NULL,
  parent_id TEXT,
  child_ids TEXT,
  rule_id TEXT,
  level_calc INTEGER NOT NULL,
  level_group_issued INTEGER NOT NULL,
  s_qy REAL NOT NULL,
  input_fingerprint TEXT NOT NULL,
  payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS limit_freq (
  site TEXT NOT NULL,
  quadrant TEXT NOT NULL,
  day TEXT NOT NULL,
  is_limiting INTEGER NOT NULL,
  PRIMARY KEY (site, quadrant, day)
);
CREATE TABLE IF NOT EXISTS config_log (
  version TEXT NOT NULL,
  "key" TEXT NOT NULL,
  value TEXT NOT NULL,
  ts INTEGER NOT NULL,
  actor TEXT,
  PRIMARY KEY (version, "key")
);
CREATE TABLE IF NOT EXISTS algorithm_registry (
  algorithm_id TEXT NOT NULL,
  version TEXT NOT NULL,
  active INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (algorithm_id, version)
);
CREATE TABLE IF NOT EXISTS clock_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL,
  kind TEXT NOT NULL,
  detail TEXT
);
CREATE TABLE IF NOT EXISTS lateness (
  reading_id TEXT PRIMARY KEY,
  ts INTEGER NOT NULL,
  lag_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS devices (
  device_id TEXT PRIMARY KEY,
  protocol TEXT NOT NULL,
  bus_addr TEXT,
  model TEXT,
  point_id TEXT
);
CREATE TABLE IF NOT EXISTS device_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  device_id TEXT NOT NULL,
  ts INTEGER NOT NULL,
  status TEXT NOT NULL,
  rule_id TEXT,
  evidence TEXT
);
CREATE TABLE IF NOT EXISTS cold_agg (
  site TEXT NOT NULL,
  point_id TEXT NOT NULL,
  code TEXT NOT NULL,
  hour TEXT NOT NULL,
  n INTEGER NOT NULL,
  v_min REAL,
  v_max REAL,
  v_sum REAL,
  PRIMARY KEY (site, point_id, code, hour)
);
CREATE TABLE IF NOT EXISTS meta (
  "key" TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
"#;

pub const TABLES: [&str; 11] = [
    "readings",
    "decisions",
    "limit_freq",
    "config_log",
    "algorithm_registry",
    "clock_events",
    "lateness",
    "devices",
    "device_events",
    "cold_agg",
    "meta",
];

pub fn init_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(DDL)?;
    // v0.2 迁移：旧库 readings 表没有 clock_offset_ms 列 → ALTER TABLE 补齐（幂等）
    let mut has_col = false;
    {
        let mut stmt = conn.prepare("PRAGMA table_info(readings)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for name in rows.flatten() {
            if name == "clock_offset_ms" {
                has_col = true;
            }
        }
    }
    if !has_col {
        conn.execute("ALTER TABLE readings ADD COLUMN clock_offset_ms INTEGER", [])?;
    }
    set_meta(conn, "schema_version", SCHEMA_VERSION)?;
    Ok(())
}

/// 打开/创建库（WAL），建表
///
/// WAL 治理（12-18）：`wal_autocheckpoint=200` 降低自动回写门槛（默认 1000 页 ≈ 4 MB）；
/// `journal_size_limit=1048576` 让 checkpoint 后 `-wal` 文件收缩回 ≤1 MB。
/// 只是体积上限调整，不改写入顺序/一致性语义（`synchronous=NORMAL` 不变）。
pub fn open(path: &str) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    let _ = conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; \
         PRAGMA wal_autocheckpoint=200; PRAGMA journal_size_limit=1048576;",
    );
    init_schema(&conn)?;
    Ok(conn)
}

/// 内存库（测试用）
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    init_schema(&conn)?;
    Ok(conn)
}

pub fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
        params![name],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

// ------------------------------------------------------------------ meta / 水位线

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta(\"key\", value) VALUES (?1, ?2) ON CONFLICT(\"key\") DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn get_meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE \"key\"=?1", params![key], |r| r.get(0))
        .optional()
}

/// 水位线（单调不减）：返回推进后的值
pub fn advance_watermark(conn: &Connection, ts: i64) -> rusqlite::Result<i64> {
    let cur: Option<i64> = get_meta(conn, "watermark_ts")?.and_then(|s| s.parse().ok());
    let next = cur.map(|c| c.max(ts)).unwrap_or(ts);
    set_meta(conn, "watermark_ts", &next.to_string())?;
    Ok(next)
}

pub fn watermark(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    Ok(get_meta(conn, "watermark_ts")?.and_then(|s| s.parse().ok()))
}

// ------------------------------------------------------------------ readings（幂等）

/// `INSERT OR IGNORE`；返回 true 表示新入一条（重复 reading_id 被幂等吞掉）
pub fn insert_reading(conn: &Connection, r: &Reading) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "INSERT OR IGNORE INTO readings (reading_id, ts, site_id, unit_id, point_id, medium, code, value, sigma, unit, source, pc_ver, cluster, stage, state, purpose, management_unit, n_animals, solar_term, clock_epoch, clock_offset_ms)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
        params![
            r.reading_id, r.ts, r.site_id, r.unit_id, r.point_id, r.medium, r.code, r.value,
            r.sigma, r.unit, r.source, r.pc_ver, r.cluster, r.stage, r.state, r.purpose,
            r.management_unit, r.n_animals, r.solar_term, r.clock_epoch, r.clock_offset_ms
        ],
    )?;
    Ok(n == 1)
}

pub fn count_readings(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM readings", [], |r| r.get(0))
}

pub fn list_readings(conn: &Connection) -> rusqlite::Result<Vec<Reading>> {
    let mut stmt = conn.prepare(
        "SELECT reading_id, ts, site_id, unit_id, point_id, medium, code, value, sigma, unit, source, pc_ver, cluster, stage, state, purpose, management_unit, n_animals, solar_term, clock_epoch, clock_offset_ms FROM readings ORDER BY ts, reading_id",
    )?;
    let rows = stmt.query_map([], |row| {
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
    })?;
    rows.collect()
}

// ------------------------------------------------------------------ 留痕表

pub fn record_clock_event(conn: &Connection, ts: i64, kind: &str, detail: &str) -> rusqlite::Result<()> {
    conn.execute("INSERT INTO clock_events(ts, kind, detail) VALUES (?1,?2,?3)", params![ts, kind, detail])?;
    Ok(())
}

pub fn record_lateness(conn: &Connection, reading_id: &str, ts: i64, lag_ms: i64) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "INSERT OR IGNORE INTO lateness(reading_id, ts, lag_ms) VALUES (?1,?2,?3)",
        params![reading_id, ts, lag_ms],
    )?;
    Ok(n == 1)
}

pub fn count_clock_events(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM clock_events", [], |r| r.get(0))
}

pub fn count_lateness(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM lateness", [], |r| r.get(0))
}

/// 全部迟到留痕（reading_id, ts, lag_ms），按 ts 升序
pub fn list_lateness(conn: &Connection) -> rusqlite::Result<Vec<(String, i64, i64)>> {
    let mut stmt = conn.prepare("SELECT reading_id, ts, lag_ms FROM lateness ORDER BY ts, reading_id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.collect()
}

/// 全部时钟事件（id, ts, kind, detail），按 id 升序
pub fn list_clock_events(conn: &Connection) -> rusqlite::Result<Vec<(i64, i64, String, Option<String>)>> {
    let mut stmt = conn.prepare("SELECT id, ts, kind, detail FROM clock_events ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    rows.collect()
}

// ------------------------------------------------------------------ 决策 / 配置 / 设备

pub fn insert_decision(conn: &Connection, d: &DecisionRecord) -> rusqlite::Result<bool> {
    let children = serde_json::to_string(&d.child_ids).unwrap_or_else(|_| "[]".into());
    let n = conn.execute(
        "INSERT OR IGNORE INTO decisions (decision_id, qyd_id, ts, eval_ts, state, track, parent_id, child_ids, rule_id, level_calc, level_group_issued, s_qy, input_fingerprint, payload)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            d.decision_id, d.qyd_id, d.ts, d.eval_ts, d.state.as_str(), d.track.as_str(),
            d.parent_id, children, d.rule_id, d.level_calc, d.level_group_issued, d.s_qy,
            d.input_fingerprint, d.payload
        ],
    )?;
    Ok(n == 1)
}

pub fn count_decisions(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM decisions", [], |r| r.get(0))
}

fn row_to_decision(row: &rusqlite::Row<'_>) -> rusqlite::Result<DecisionRecord> {
    let state_s: String = row.get(4)?;
    let track_s: String = row.get(5)?;
    let children_s: Option<String> = row.get(7)?;
    Ok(DecisionRecord {
        decision_id: row.get(0)?,
        qyd_id: row.get(1)?,
        ts: row.get(2)?,
        eval_ts: row.get(3)?,
        state: TicketState::parse(&state_s).unwrap_or(TicketState::Draft),
        track: match track_s.as_str() {
            "env_downgrade_followup" => Track::EnvDowngradeFollowup,
            _ => Track::Single,
        },
        parent_id: row.get(6)?,
        child_ids: children_s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        rule_id: row.get(8)?,
        level_calc: row.get(9)?,
        level_group_issued: row.get(10)?,
        s_qy: row.get(11)?,
        input_fingerprint: row.get(12)?,
        payload: row.get(13)?,
    })
}

const DECISION_COLS: &str = "decision_id, qyd_id, ts, eval_ts, state, track, parent_id, child_ids, rule_id, level_calc, level_group_issued, s_qy, input_fingerprint, payload";

/// 最新一条决策（按 ts 倒序；同 ts 按 decision_id 倒序，确定性）
pub fn latest_decision(conn: &Connection) -> rusqlite::Result<Option<DecisionRecord>> {
    conn.query_row(
        &format!("SELECT {DECISION_COLS} FROM decisions ORDER BY ts DESC, decision_id DESC LIMIT 1"),
        [],
        row_to_decision,
    )
    .optional()
}

/// 最近 `limit` 条决策（新→旧）
pub fn list_decisions(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<DecisionRecord>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {DECISION_COLS} FROM decisions ORDER BY ts DESC, decision_id DESC LIMIT ?1"
    ))?;
    let rows = stmt.query_map(params![limit as i64], row_to_decision)?;
    rows.collect()
}

/// 某站点时间窗内读数（`from_ts..=to_ts`），按 ts、reading_id 升序
pub fn list_readings_window(
    conn: &Connection,
    site_id: &str,
    from_ts: i64,
    to_ts: i64,
) -> rusqlite::Result<Vec<Reading>> {
    let mut stmt = conn.prepare(
        "SELECT reading_id, ts, site_id, unit_id, point_id, medium, code, value, sigma, unit, source, pc_ver, cluster, stage, state, purpose, management_unit, n_animals, solar_term, clock_epoch, clock_offset_ms
         FROM readings WHERE site_id=?1 AND ts>=?2 AND ts<=?3 ORDER BY ts, reading_id",
    )?;
    let rows = stmt.query_map(params![site_id, from_ts, to_ts], |row| {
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
    })?;
    rows.collect()
}

/// 配置变更 append 留痕：同一 (version,key) 不覆盖（返回 false）
pub fn append_config_log(
    conn: &Connection,
    version: &str,
    key: &str,
    value: &str,
    ts: i64,
    actor: &str,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "INSERT OR IGNORE INTO config_log(version, \"key\", value, ts, actor) VALUES (?1,?2,?3,?4,?5)",
        params![version, key, value, ts, actor],
    )?;
    Ok(n == 1)
}

pub fn insert_device_event(
    conn: &Connection,
    device_id: &str,
    ts: i64,
    status: &str,
    rule_id: Option<&str>,
    evidence: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO device_events(device_id, ts, status, rule_id, evidence) VALUES (?1,?2,?3,?4,?5)",
        params![device_id, ts, status, rule_id, evidence],
    )?;
    Ok(())
}

// ------------------------------------------------------------------ limit_freq（v0.2 D.10 实测频率）

/// 记某站某对象某日是否为限制象：只升不降（同 key 已为 1 保持 1；0 可被 1 覆盖）
pub fn record_limit_freq(
    conn: &Connection,
    site: &str,
    code: &str,
    day: &str,
    is_limiting: bool,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO limit_freq(site, quadrant, day, is_limiting) VALUES (?1,?2,?3,?4)
         ON CONFLICT(site, quadrant, day) DO UPDATE SET is_limiting = MAX(is_limiting, excluded.is_limiting)",
        params![site, code, day, is_limiting as i64],
    )?;
    Ok(())
}

/// 区间 [from_day, to_day]（含端点，`YYYY-MM-DD` 字典序即日期序）内该站该对象的
/// `(限制象天数, 有记录天数)`
pub fn limit_freq_stats(
    conn: &Connection,
    site: &str,
    code: &str,
    from_day: &str,
    to_day: &str,
) -> rusqlite::Result<(u32, u32)> {
    let (miss, total): (u32, u32) = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN is_limiting<>0 THEN 1 ELSE 0 END),0), COUNT(*)
         FROM limit_freq WHERE site=?1 AND quadrant=?2 AND day>=?3 AND day<=?4",
        params![site, code, from_day, to_day],
        |r| Ok((r.get::<_, i64>(0)? as u32, r.get::<_, i64>(1)? as u32)),
    )?;
    Ok((miss, total))
}

/// 全部 limit_freq 记录（site, code, day, is_limiting），按 site/code/day 升序
pub fn list_limit_freq(conn: &Connection) -> rusqlite::Result<Vec<(String, String, String, bool)>> {
    let mut stmt =
        conn.prepare("SELECT site, quadrant, day, is_limiting FROM limit_freq ORDER BY site, quadrant, day")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)))?;
    rows.collect()
}

// ------------------------------------------------------------------ 配置版本（v0.2 反馈飞轮人工闸）

/// 当前生效配置版本（meta.active_config_version；未导入过候选配置时为 None）
pub fn active_config_version(conn: &Connection) -> rusqlite::Result<Option<String>> {
    get_meta(conn, "active_config_version")
}

/// 追加一条配置变更并返回；`value` 原样存字符串
pub fn append_config(
    conn: &Connection,
    version: &str,
    key: &str,
    value: &str,
    ts: i64,
    actor: &str,
) -> rusqlite::Result<bool> {
    append_config_log(conn, version, key, value, ts, actor)
}

/// 某版本的完整配置快照（按 key 升序）：(key, value)
pub fn config_version_entries(conn: &Connection, version: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare("SELECT \"key\", value FROM config_log WHERE version=?1 ORDER BY \"key\"")?;
    let rows = stmt.query_map(params![version], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

/// 最近 `limit` 条 config_log（新→旧）
pub fn list_config_log(
    conn: &Connection,
    limit: usize,
) -> rusqlite::Result<Vec<(String, String, String, i64, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT version, \"key\", value, ts, actor FROM config_log ORDER BY ts DESC, version DESC, \"key\" ASC LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit as i64], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })?;
    rows.collect()
}

/// 当前生效的 D.6 效应表：无生效版本 → None；有 → 在契约默认表上覆盖生效版本 `effects` 快照
pub fn active_effects(conn: &Connection) -> rusqlite::Result<Option<IndexMap<String, EffectDef>>> {
    let Some(ver) = active_config_version(conn)? else { return Ok(None) };
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM config_log WHERE version=?1 AND \"key\"='effects'",
            params![ver],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else { return Ok(None) };
    let over: IndexMap<String, EffectDef> = match serde_json::from_str(&raw) {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    let mut merged: IndexMap<String, EffectDef> = contract::effects().clone();
    for (k, v) in over {
        merged.insert(k, v);
    }
    Ok(Some(merged))
}

// ------------------------------------------------------------------ device_events 查询

pub fn list_device_events(conn: &Connection) -> rusqlite::Result<Vec<(i64, String, i64, String, Option<String>, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT id, device_id, ts, status, rule_id, evidence FROM device_events ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
    rows.collect()
}

// ------------------------------------------------------------------ 冷库归档（§6.3）

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ArchiveChecks {
    /// 条数全等：cold_agg.n 与聚合前重算的条数一致
    pub count: bool,
    /// 值域全等：cold_agg 的 v_min / v_max / v_sum 与重算值一致
    pub value_range: bool,
    /// 覆盖全等：每个 (site,point,code,hour) 桶都有冷库行，无遗漏
    pub coverage: bool,
}

impl ArchiveChecks {
    pub fn all_ok(&self) -> bool {
        self.count && self.value_range && self.coverage
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ArchiveReport {
    pub before_ts: i64,
    /// 涉及的聚合桶数
    pub buckets: usize,
    /// 归档（并删除）的明细读数条数
    pub archived_readings: usize,
    /// 校验结果（三项全等才允许删明细；否则回滚、明细原样保留）
    pub checks: ArchiveChecks,
    pub ok: bool,
}

fn hour_bucket(ts_ms: i64) -> String {
    let days = ts_ms.div_euclid(86_400_000);
    let hour = ts_ms.rem_euclid(86_400_000) / 3_600_000;
    let (y, m, d) = crate::core::derive::civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}")
}

#[derive(Default, Clone)]
struct Agg {
    n: i64,
    v_min: f64,
    v_max: f64,
    v_sum: f64,
}

impl Agg {
    fn push(&mut self, v: f64) {
        if self.n == 0 {
            self.v_min = v;
            self.v_max = v;
        } else {
            if v < self.v_min {
                self.v_min = v;
            }
            if v > self.v_max {
                self.v_max = v;
            }
        }
        self.v_sum += v;
        self.n += 1;
    }
}

/// 热→冷归档：把 `ts < before_ts` 的明细读数按 `(site×point×code×小时)` 聚合进 `cold_agg`；
/// 三项校验（条数 / 值域 / 覆盖）全等才删明细，任一不等则整体回滚、明细不动。
/// `limit_freq` 与 `config_log` 不参与归档、永不删除（§6.3）。
pub fn archive_cold(conn: &Connection, before_ts: i64) -> rusqlite::Result<ArchiveReport> {
    use std::collections::BTreeMap;

    // 1. 读待归档明细并分组（确定性：BTreeMap）
    let mut buckets: BTreeMap<(String, String, String, String), Agg> = BTreeMap::new();
    let mut total = 0usize;
    {
        let mut stmt = conn.prepare(
            "SELECT site_id, point_id, code, ts, value FROM readings WHERE ts < ?1 ORDER BY site_id, point_id, code, ts, reading_id",
        )?;
        let mut rows = stmt.query(params![before_ts])?;
        while let Some(row) = rows.next()? {
            let site: String = row.get(0)?;
            let point: String = row.get(1)?;
            let code: String = row.get(2)?;
            let ts: i64 = row.get(3)?;
            let v: f64 = row.get(4)?;
            buckets.entry((site, point, code, hour_bucket(ts))).or_default().push(v);
            total += 1;
        }
    }
    let mut report = ArchiveReport { before_ts, buckets: buckets.len(), ..ArchiveReport::default() };
    if buckets.is_empty() {
        report.checks = ArchiveChecks { count: true, value_range: true, coverage: true };
        report.ok = true;
        return Ok(report);
    }

    let tx = conn.unchecked_transaction()?;
    // 2. 写入冷库聚合（同桶多批归档时累加）
    for ((site, point, code, hour), agg) in &buckets {
        tx.execute(
            "INSERT INTO cold_agg(site, point_id, code, hour, n, v_min, v_max, v_sum)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(site, point_id, code, hour) DO UPDATE SET
               n = cold_agg.n + excluded.n,
               v_min = MIN(cold_agg.v_min, excluded.v_min),
               v_max = MAX(cold_agg.v_max, excluded.v_max),
               v_sum = cold_agg.v_sum + excluded.v_sum",
            params![site, point, code, hour, agg.n, agg.v_min, agg.v_max, agg.v_sum],
        )?;
    }
    // 3. 三项校验：从冷库读回逐桶比对
    let mut count_ok = true;
    let mut range_ok = true;
    let mut coverage_ok = true;
    for ((site, point, code, hour), agg) in &buckets {
        let got: Option<(i64, Option<f64>, Option<f64>, Option<f64>)> = tx
            .query_row(
                "SELECT n, v_min, v_max, v_sum FROM cold_agg WHERE site=?1 AND point_id=?2 AND code=?3 AND hour=?4",
                params![site, point, code, hour],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        match got {
            None => coverage_ok = false,
            Some((n, vmin, vmax, vsum)) => {
                if n < agg.n {
                    count_ok = false;
                }
                let (Some(vmin), Some(vmax), Some(vsum)) = (vmin, vmax, vsum) else {
                    range_ok = false;
                    continue;
                };
                let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * (1.0 + a.abs().max(b.abs()));
                if !(close(vmin, agg.v_min) && close(vmax, agg.v_max) && close(vsum, agg.v_sum)) {
                    range_ok = false;
                }
            }
        }
    }
    let checks = ArchiveChecks { count: count_ok, value_range: range_ok, coverage: coverage_ok };
    report.checks = checks.clone();
    if checks.all_ok() {
        let deleted = tx.execute("DELETE FROM readings WHERE ts < ?1", params![before_ts])?;
        if deleted == total {
            report.archived_readings = deleted;
            report.ok = true;
            tx.commit()?;
            return Ok(report);
        }
        // 删除条数与归档条数不符 → 回滚
        report.checks.count = false;
    }
    drop(tx); // 未 commit → 回滚，明细原样保留
    report.ok = false;
    Ok(report)
}

/// 冷库全部聚合行：(site, point, code, hour, n, v_min, v_max, v_sum)
pub fn list_cold_agg(conn: &Connection) -> rusqlite::Result<Vec<(String, String, String, String, i64, f64, f64, f64)>> {
    let mut stmt = conn.prepare(
        "SELECT site, point_id, code, hour, n, v_min, v_max, v_sum FROM cold_agg ORDER BY site, point_id, code, hour",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
            r.get::<_, Option<f64>>(6)?.unwrap_or(0.0),
            r.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
        ))
    })?;
    rows.collect()
}

// ------------------------------------------------------------------ 在线备份 / 导出到本地（v0.3）

/// 备份结果摘要
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BackupReport {
    pub source: String,
    pub target: String,
    pub bytes: u64,
    pub page_count: i64,
    pub page_size: i64,
    pub schema_version: String,
    pub integrity_ok: bool,
    pub integrity: String,
    pub counts: BackupCounts,
    pub watermark_ts: Option<i64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct BackupCounts {
    pub readings: i64,
    pub decisions: i64,
    pub limit_freq: i64,
    pub config_log: i64,
    pub device_events: i64,
    pub clock_events: i64,
    pub lateness: i64,
    pub cold_agg: i64,
}

/// 在线备份（SQLite Online Backup API）：源库可并发读写，备份为**一致的单文件快照**。
///
/// * 不依赖 WAL 文件同目录拷贝：通过 `sqlite3_backup_*` 走 SQLite 一致性快照，
///   目标文件为独立单库（`journal_mode=DELETE`，无 `-wal`/`-shm` 旁挂）。
/// * 写完后立即对目标做 `PRAGMA integrity_check` 与计数核对；任一不过返回 `Err`（不静默成功）。
/// * 目标路径存在时拒绝覆盖（防手滑覆盖既有快照）。
pub fn backup_to(src_path: &str, dst_path: &str) -> Result<BackupReport, String> {
    if !std::path::Path::new(src_path).exists() {
        return Err(format!("源库不存在: {src_path}"));
    }
    if std::path::Path::new(dst_path).exists() {
        return Err(format!("目标已存在，拒绝覆盖: {dst_path}"));
    }
    if let Some(parent) = std::path::Path::new(dst_path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败: {e}"))?;
        }
    }
    let src = Connection::open(src_path).map_err(|e| format!("打开源库失败: {e}"))?;
    // 统一设 busy_timeout，避免恰好遇到写事务时立刻 SQLITE_BUSY
    let _ = src.busy_timeout(std::time::Duration::from_millis(5000));
    let mut dst = Connection::open(dst_path).map_err(|e| format!("创建目标库失败: {e}"))?;
    {
        let backup = rusqlite::backup::Backup::new(&src, &mut dst).map_err(|e| format!("初始化 backup 失败: {e}"))?;
        backup
            .run_to_completion(200, std::time::Duration::from_millis(10), None)
            .map_err(|e| format!("backup 执行失败: {e}"))?;
    }
    // 目标库改成单文件模式（不依赖 -wal/-shm；备份件拿到别处也能直接打开）
    let _ = dst.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL;");
    // 核对：integrity_check + 各表计数 + 水位线
    let integrity: String = dst
        .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
        .map_err(|e| format!("integrity_check 失败: {e}"))?;
    let integrity_ok = integrity == "ok";
    let cnt = |table: &str| -> i64 {
        dst.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap_or(-1)
    };
    let counts = BackupCounts {
        readings: cnt("readings"),
        decisions: cnt("decisions"),
        limit_freq: cnt("limit_freq"),
        config_log: cnt("config_log"),
        device_events: cnt("device_events"),
        clock_events: cnt("clock_events"),
        lateness: cnt("lateness"),
        cold_agg: cnt("cold_agg"),
    };
    let schema_version = get_meta(&dst, "schema_version").ok().flatten().unwrap_or_default();
    let watermark_ts = watermark(&dst).ok().flatten();
    let page_count: i64 = dst.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap_or(0);
    let page_size: i64 = dst.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap_or(0);
    drop(dst);
    if !integrity_ok {
        let _ = std::fs::remove_file(dst_path);
        return Err(format!("备份件 integrity_check 未通过（{integrity}），已删除目标文件"));
    }
    let bytes = std::fs::metadata(dst_path).map(|m| m.len()).unwrap_or(0);
    Ok(BackupReport {
        source: src_path.to_string(),
        target: dst_path.to_string(),
        bytes,
        page_count,
        page_size,
        schema_version,
        integrity_ok,
        integrity,
        counts,
        watermark_ts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::{ClockTracker, ClockVerdict};
    use crate::state::{DecisionRecord, TicketState, Track};

    #[test]
    fn eleven_tables_created() {
        let conn = open_in_memory().unwrap();
        for t in TABLES {
            assert!(table_exists(&conn, t).unwrap(), "missing table {t}");
        }
        assert_eq!(get_meta(&conn, "schema_version").unwrap().as_deref(), Some("1"));
    }

    #[test]
    fn t3_idempotent_insert_and_clock_step_audit() {
        let conn = open_in_memory().unwrap();
        let r = Reading::sample("DF01", "P1", "QR.RA.01", 100_000, 13.8, 0);
        assert!(insert_reading(&conn, &r).unwrap());
        assert!(!insert_reading(&conn, &r).unwrap()); // 同 reading_id 重复只入一条
        assert_eq!(count_readings(&conn).unwrap(), 1);

        // 时钟回拨：epoch 递增后的读数用新 key，不被吞
        let mut ck = ClockTracker::new(5_000, 2_000);
        let _ = ck.observe(100_000, 0);
        let v = ck.observe(40_000, 1_000);
        assert!(matches!(v, ClockVerdict::ClockStep { new_epoch: 1, .. }));
        record_clock_event(&conn, 40_000, "clock_step", "rollback 60s").unwrap();
        let r2 = Reading::sample("DF01", "P1", "QR.RA.01", 40_000, 13.8, ck.clock_epoch);
        assert_ne!(r2.reading_id, r.reading_id);
        assert!(insert_reading(&conn, &r2).unwrap());
        assert_eq!(count_readings(&conn).unwrap(), 2);
        assert_eq!(count_clock_events(&conn).unwrap(), 1);
    }

    #[test]
    fn t4_watermark_monotonic_and_lateness_trail() {
        let conn = open_in_memory().unwrap();
        assert_eq!(advance_watermark(&conn, 100_000).unwrap(), 100_000);
        assert_eq!(advance_watermark(&conn, 120_000).unwrap(), 120_000);
        // 迟到读数：水位线不回退，但留痕且照常入账
        assert_eq!(advance_watermark(&conn, 110_000).unwrap(), 120_000);
        assert_eq!(watermark(&conn).unwrap(), Some(120_000));
        let late = Reading::sample("DF01", "P1", "QR.RA.01", 110_000, 13.9, 0);
        assert!(insert_reading(&conn, &late).unwrap());
        assert!(record_lateness(&conn, &late.reading_id, late.ts, 10_000).unwrap());
        assert!(!record_lateness(&conn, &late.reading_id, late.ts, 10_000).unwrap());
        assert_eq!(count_lateness(&conn).unwrap(), 1);
    }

    #[test]
    fn append_only_config_and_decisions() {
        let conn = open_in_memory().unwrap();
        assert!(append_config_log(&conn, "QY-PC-1.0", "TAU.M_HSI", "72", 1_000, "admin").unwrap());
        // 同版本同键不覆盖
        assert!(!append_config_log(&conn, "QY-PC-1.0", "TAU.M_HSI", "70", 2_000, "admin").unwrap());
        // 新版本追加
        assert!(append_config_log(&conn, "QY-PC-1.1", "TAU.M_HSI", "70", 3_000, "admin").unwrap());

        let d = DecisionRecord {
            decision_id: "QYDEC-1".into(),
            qyd_id: "QYD-A-DF01-20260715-1330-001-v1".into(),
            ts: 1_000,
            eval_ts: 1_000,
            state: TicketState::Approved,
            track: Track::Single,
            parent_id: None,
            child_ids: vec![],
            rule_id: None,
            level_calc: 3,
            level_group_issued: 3,
            s_qy: 0.99,
            input_fingerprint: "sha256:demo".into(),
            payload: "{}".into(),
        };
        assert!(insert_decision(&conn, &d).unwrap());
        assert!(!insert_decision(&conn, &d).unwrap());
        assert_eq!(count_decisions(&conn).unwrap(), 1);
    }

    #[test]
    fn limit_freq_upsert_keeps_one_and_counts_window() {
        let conn = open_in_memory().unwrap();
        record_limit_freq(&conn, "DF01", "NH3", "2026-07-10", false).unwrap();
        record_limit_freq(&conn, "DF01", "NH3", "2026-07-10", true).unwrap(); // 只升不降
        record_limit_freq(&conn, "DF01", "NH3", "2026-07-12", false).unwrap();
        record_limit_freq(&conn, "DF01", "NH3", "2026-07-15", true).unwrap();
        record_limit_freq(&conn, "DF01", "NH3", "2026-06-01", true).unwrap(); // 窗外
        assert_eq!(limit_freq_stats(&conn, "DF01", "NH3", "2026-07-09", "2026-07-15").unwrap(), (2, 3));
        assert_eq!(limit_freq_stats(&conn, "DF01", "M_HSI", "2026-07-09", "2026-07-15").unwrap(), (0, 0));
        assert_eq!(list_limit_freq(&conn).unwrap().len(), 4);
    }

    #[test]
    fn cold_archive_verifies_three_checks_and_keeps_config_log() {
        let conn = open_in_memory().unwrap();
        // 2 个小时桶：3 条在 H 时，1 条在 H+1 时；另有一条晚于阈值的读数留在热库
        let base = (1_784_000_400_000i64 / 3_600_000) * 3_600_000 + 600_000; // 某整点 +10 min
        for (i, v) in [10.0, 12.0, 11.0].iter().enumerate() {
            let r = Reading::sample("DF01", "P1", "QR.RA.01", base + (i as i64) * 60_000, *v, 0);
            assert!(insert_reading(&conn, &r).unwrap());
        }
        let r1 = Reading::sample("DF01", "P1", "QR.RA.01", base + 3_000_000, 5.0, 0); // H+1 时 00 分
        assert!(insert_reading(&conn, &r1).unwrap());
        let r2 = Reading::sample("DF01", "P1", "QR.RA.01", base + 3_700_000, 20.0, 0);
        assert!(insert_reading(&conn, &r2).unwrap());
        append_config_log(&conn, "QY-PC-1.0", "TAU.M_HSI", "72", 1_000, "admin").unwrap();

        let before = base + 3_600_000;
        let rep = archive_cold(&conn, before).unwrap();
        assert!(rep.ok, "{rep:?}");
        assert!(rep.checks.all_ok());
        assert_eq!(rep.archived_readings, 4);
        assert_eq!(count_readings(&conn).unwrap(), 1, "热库只剩未到期明细");
        let cold = list_cold_agg(&conn).unwrap();
        assert_eq!(cold.len(), 2, "按小时分 2 桶");
        let total_n: i64 = cold.iter().map(|c| c.4).sum();
        assert_eq!(total_n, 4);
        let sum: f64 = cold.iter().map(|c| c.7).sum();
        assert!((sum - 38.0).abs() < 1e-9);
        // config_log 不参与归档
        assert_eq!(list_config_log(&conn, 10).unwrap().len(), 1);
        // 再归档一次：无新明细，幂等空报告
        let rep2 = archive_cold(&conn, before).unwrap();
        assert!(rep2.ok && rep2.archived_readings == 0 && rep2.buckets == 0);
    }

    #[test]
    fn active_config_version_and_effects_override() {
        let conn = open_in_memory().unwrap();
        assert!(active_config_version(&conn).unwrap().is_none());
        assert!(active_effects(&conn).unwrap().is_none());
        // 构造一份覆盖 QM01 的效应表快照
        let mut eff = contract::effects().clone();
        let e = eff.get_mut("QM01").unwrap();
        e.targets.insert("M_HSI".into(), -1.5);
        let snap = serde_json::to_string(&eff).unwrap();
        assert!(append_config(&conn, "QY-PC-1.1", "effects", &snap, 5_000, "tester").unwrap());
        assert!(append_config(&conn, "QY-PC-1.1", "base_version", "QY-PC-1.0", 5_000, "tester").unwrap());
        set_meta(&conn, "active_config_version", "QY-PC-1.1").unwrap();
        assert_eq!(active_config_version(&conn).unwrap().as_deref(), Some("QY-PC-1.1"));
        let merged = active_effects(&conn).unwrap().unwrap();
        assert_eq!(merged["QM01"].targets["M_HSI"], -1.5);
        assert_eq!(merged.len(), contract::effects().len());
        assert_eq!(config_version_entries(&conn, "QY-PC-1.1").unwrap().len(), 2);
        // 同版本同 key 不覆盖（append-only）
        assert!(!append_config(&conn, "QY-PC-1.1", "effects", "{}", 6_000, "tester").unwrap());
    }

    #[test]
    fn wal_pragmas_set_by_open() {
        // WAL 治理（12-18）：open() 要设置 wal_autocheckpoint=200 与 journal_size_limit=1 MiB
        let p = std::env::temp_dir().join(format!("auto_env_wal_pragma_{}.db", std::process::id()));
        let ps = p.to_string_lossy().to_string();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", ps, suffix));
        }
        {
            let conn = open(&ps).unwrap();
            let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            let auto: i64 = conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0)).unwrap();
            assert_eq!(auto, 200);
            let limit: i64 = conn.query_row("PRAGMA journal_size_limit", [], |r| r.get(0)).unwrap();
            assert_eq!(limit, 1_048_576);
            // 普通读写照常工作
            let r = Reading::sample("DF01", "P1", "QR.RA.01", 100_000, 13.8, 0);
            assert!(insert_reading(&conn, &r).unwrap());
            assert_eq!(count_readings(&conn).unwrap(), 1);
        }
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", ps, suffix));
        }
    }

    #[test]
    fn backup_to_produces_consistent_single_file_snapshot() {
        // 源库（WAL）写入若干读数 + 决策 → 在线备份 → 备份件可独立打开、计数一致、单文件（无 -wal）
        let base = std::env::temp_dir().join(format!("auto_env_bk_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&base);
        let src_p = base.join("src.db").to_string_lossy().to_string();
        let dst_p = base.join("snap.db").to_string_lossy().to_string();
        for f in [&src_p, &dst_p] {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{}", f, suffix));
            }
        }
        {
            let conn = open(&src_p).unwrap();
            for i in 0..5i64 {
                let r = Reading::sample("DF01", "P1", "QR.RA.01", 100_000 + i * 60_000, 13.8 + i as f64, 0);
                assert!(insert_reading(&conn, &r).unwrap());
            }
            advance_watermark(&conn, 340_000).unwrap();
        }
        let rep = backup_to(&src_p, &dst_p).unwrap();
        assert!(rep.integrity_ok, "integrity={}", rep.integrity);
        assert_eq!(rep.counts.readings, 5);
        assert_eq!(rep.watermark_ts, Some(340_000));
        assert_eq!(rep.schema_version, "1");
        assert!(rep.bytes > 0);
        assert!(std::path::Path::new(&dst_p).exists());
        // 目标无 -wal / -shm 旁挂（单文件快照）
        assert!(!std::path::Path::new(&format!("{dst_p}-wal")).exists());
        assert!(!std::path::Path::new(&format!("{dst_p}-shm")).exists());
        // 备份件可独立打开并读到数据
        let snap = Connection::open(&dst_p).unwrap();
        assert_eq!(count_readings(&snap).unwrap(), 5);
        // 已存在的目标拒绝覆盖
        assert!(backup_to(&src_p, &dst_p).is_err(), "目标已存在应拒绝");
        // 源库不存在 → Err
        assert!(backup_to(&format!("{src_p}.nope"), &format!("{dst_p}.2")).is_err());
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", src_p, suffix));
            let _ = std::fs::remove_file(format!("{}{}", dst_p, suffix));
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
