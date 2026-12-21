//! upgrade — 版本升级接口（预留框架，v0.2 为 no-op）
//!
//! 目的：把「版本」从散落各处（schema / 契约 / 配置 / crate / engine）收拢为一个可查询、
//! 可执行、可审计的接口，供 CLI 与将来的一键升级脚本调用。当前没有跨版本迁移，
//! 框架保证：同版本 → 明确报告 up_to_date；未知/更高版本 → 明确拒绝，不静默降级。
//!
//! 设计要点：
//! - `VersionState::collect(conn)` 只读采集各组件版本，不改库。
//! - `Migration` 描述一条 from→to 迁移；`MIGRATIONS` 注册表当前为空。
//!   将来加迁移：往 `MIGRATIONS` 加一项并实现 `apply`，无需改调用方。
//! - `plan()` 返回 `UpgradePlan`（是否需要升级、可用迁移、原因）。
//! - `apply()` 按顺序执行适用迁移；每步 append 一条 `meta` 留痕（upgrade_log_*），
//!   幂等：已到目标版本则重复调用无副作用。
//!
//! 注意：契约版本（contract::profiles_version）与配置版本（active_config_version）
//! 是「数据版本」，不由本模块迁移——配置版本由 flywheel 的 append-only config_log 管理，
//! 契约版本随二进制内嵌。本模块只负责 DB schema 与整体升级编排的占位。

use rusqlite::Connection;
use serde_json::json;

use crate::{contract, store, CRATE_VERSION, ENGINE_VERSION};

/// 各组件当前版本（只读采集）
#[derive(Debug, Clone)]
pub struct VersionState {
    pub schema_version: String,
    pub target_schema_version: String,
    pub active_config_version: Option<String>,
    pub contract_version: String,
    pub crate_version: String,
    pub engine_version: String,
}

impl VersionState {
    /// 从库只读采集版本状态；缺 meta 的旧库按 "0" 处理（表示需初始化/迁移）
    pub fn collect(conn: &Connection) -> Self {
        let schema_version = store::get_meta(conn, "schema_version")
            .ok()
            .flatten()
            .unwrap_or_else(|| "0".to_string());
        Self {
            schema_version,
            target_schema_version: store::SCHEMA_VERSION.to_string(),
            active_config_version: store::active_config_version(conn).ok().flatten(),
            contract_version: contract::profiles_version().to_string(),
            crate_version: CRATE_VERSION.to_string(),
            engine_version: ENGINE_VERSION.to_string(),
        }
    }

    /// 是否处于目标版本（schema 对齐即视为 up_to_date；配置/契约版本只报告不阻塞）
    pub fn is_current(&self) -> bool {
        self.schema_version == self.target_schema_version
    }

    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "schema_version": self.schema_version,
            "target_schema_version": self.target_schema_version,
            "active_config_version": self.active_config_version,
            "contract_version": self.contract_version,
            "crate_version": self.crate_version,
            "engine_version": self.engine_version,
            "up_to_date": self.is_current(),
        })
    }
}

/// 一条迁移步骤：从 `from` 到 `to`
#[derive(Debug, Clone)]
pub struct Migration {
    pub from: &'static str,
    pub to: &'static str,
    pub description: &'static str,
    /// 实际执行迁移的函数；保留为函数指针以便未来注册，当前注册表为空
    pub apply: fn(&Connection) -> Result<(), String>,
}

/// 迁移注册表（当前为空：schema v1 即当前版本，无需迁移）
///
/// 将来示例：
///   Migration { from: "1", to: "2", description: "add foo column", apply: |c| { ... } }
pub fn registered_migrations() -> &'static [Migration] {
    &[]
}

/// 升级计划（只读）
#[derive(Debug, Clone)]
pub struct UpgradePlan {
    pub state: VersionState,
    pub needed: bool,
    pub migrations: Vec<(&'static str, &'static str, &'static str)>, // (from,to,desc)
    pub reason: String,
}

/// 生成升级计划：检查当前 schema 版本，匹配可用迁移链
pub fn plan(conn: &Connection) -> UpgradePlan {
    let state = VersionState::collect(conn);
    if state.is_current() {
        return UpgradePlan {
            state,
            needed: false,
            migrations: vec![],
            reason: "schema up_to_date".to_string(),
        };
    }
    // 当前库版本高于目标：拒绝（防止降级损坏）
    let cur_num = state.schema_version.parse::<u32>().unwrap_or(u32::MAX);
    let target_num = state.target_schema_version.parse::<u32>().unwrap_or(0);
    if cur_num > target_num {
        let reason = format!(
            "database schema {} is newer than binary target {}; refusing to downgrade",
            state.schema_version, state.target_schema_version
        );
        return UpgradePlan {
            state,
            needed: false,
            migrations: vec![],
            reason,
        };
    }
    // 在注册表里找一条 from == 当前版本的迁移（单步；多步链留待将来）
    let step = registered_migrations()
        .iter()
        .find(|m| m.from == state.schema_version);
    let (needed, migrations, reason) = match step {
        Some(m) => (
            true,
            vec![(m.from, m.to, m.description)],
            format!("migration available: {} -> {}", m.from, m.to),
        ),
        None => (
            false,
            vec![],
            format!(
                "no migration registered from schema {} to {}",
                state.schema_version, state.target_schema_version
            ),
        ),
    };
    UpgradePlan { state, needed, migrations, reason }
}

impl UpgradePlan {
    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "state": self.state.to_json(),
            "needed": self.needed,
            "migrations": self.migrations.iter().map(|(f,t,d)| json!({"from":f,"to":t,"description":d})).collect::<Vec<_>>(),
            "reason": self.reason,
        })
    }
}

/// 执行升级：按注册表顺序应用迁移，每步写 meta 留痕。
/// 返回执行日志（JSON 数组）。当前无迁移时为空日志、无副作用。
pub fn apply(conn: &Connection) -> Result<serde_json::Value, String> {
    let p = plan(conn);
    if !p.needed {
        return Ok(json!({
            "ok": true,
            "applied": [],
            "reason": p.reason.clone(),
            "state": p.state.to_json(),
        }));
    }
    let mut applied = Vec::new();
    // 单步执行（与 plan 一致：一条 from==当前版本的迁移）
    for m in registered_migrations() {
        if m.from == p.state.schema_version {
            (m.apply)(conn)?;
            store::set_meta(conn, "schema_version", m.to)
                .map_err(|e| format!("set schema_version failed: {e}"))?;
            store::set_meta(
                conn,
                &format!("upgrade_log_{}", m.to),
                &format!("{} -> {} ({})", m.from, m.to, m.description),
            )
            .map_err(|e| format!("write upgrade log failed: {e}"))?;
            applied.push(json!({"from": m.from, "to": m.to, "description": m.description}));
            break;
        }
    }
    let state = VersionState::collect(conn);
    Ok(json!({
        "ok": state.is_current(),
        "applied": applied,
        "state": state.to_json(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_reports_current_schema() {
        let conn = store::open_in_memory().unwrap();
        let s = VersionState::collect(&conn);
        assert_eq!(s.schema_version, "1");
        assert_eq!(s.target_schema_version, "1");
        assert!(s.is_current());
        assert!(!s.contract_version.is_empty());
        assert!(!s.crate_version.is_empty());
        assert_eq!(s.engine_version, "v3.2-qy");
    }

    #[test]
    fn plan_is_noop_when_current() {
        let conn = store::open_in_memory().unwrap();
        let p = plan(&conn);
        assert!(!p.needed);
        assert!(p.migrations.is_empty());
        assert_eq!(p.reason, "schema up_to_date");
    }

    #[test]
    fn apply_is_noop_and_idempotent_when_current() {
        let conn = store::open_in_memory().unwrap();
        let r1 = apply(&conn).unwrap();
        let r2 = apply(&conn).unwrap();
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["applied"].as_array().unwrap().len(), 0);
        assert_eq!(r1, r2);
        assert_eq!(
            store::get_meta(&conn, "schema_version").unwrap().as_deref(),
            Some("1")
        );
    }

    #[test]
    fn plan_refuses_downgrade() {
        let conn = store::open_in_memory().unwrap();
        store::set_meta(&conn, "schema_version", "99").unwrap();
        let p = plan(&conn);
        assert!(!p.needed);
        assert!(p.reason.contains("newer than binary target"));
    }

    #[test]
    fn plan_reports_missing_migration_without_panicking() {
        let conn = store::open_in_memory().unwrap();
        store::set_meta(&conn, "schema_version", "0").unwrap();
        let p = plan(&conn);
        assert!(!p.needed);
        assert!(p.reason.contains("no migration registered"));
    }

    #[test]
    fn json_shape_is_stable() {
        let conn = store::open_in_memory().unwrap();
        let j = plan(&conn).to_json();
        assert!(j.get("state").is_some());
        assert!(j.get("needed").is_some());
        assert!(j.get("migrations").is_some());
        assert!(j.get("reason").is_some());
        assert_eq!(j["state"]["up_to_date"], true);
    }
}
