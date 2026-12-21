//! auto_env — 气阳环境自动化线 v0.2
//!
//! 分层（设计稿 §5 / §7.4）：
//!   core/    纯函数、无 I/O、不读时钟（B1）—— theory / decide / derive / trend / suggest / device_health
//!   contract 编译期内嵌数据契约（qy_config / qy_cases / qy_profiles / qy_effects / qy_actuators）
//!   ingest   读数契约 + 双时钟 + 幂等键
//!   store    SQLite 11 表（append-only）+ 冷库归档 + limit_freq + 配置版本
//!   state    A4 双轨 + D.7.1 状态机（有状态，与 core 分离）
//!   pipeline 收数→derive→decide→state→suggest→落库（生效配置 / limit_freq / 影子指令）
//!   flywheel 反馈飞轮：偏差样本→候选配置→回放对比→人工导入（T8）
//!   effect_check 指令-效果核验：影子指令预测 vs 后续实测（§7.6，旁证不替代 D.7.2）
//!   actuate  控制接口（v0.2 仅影子模式：只记不发）
//!   config   现场配置：内置默认 + config.toml 覆盖（最小 TOML 子集）
//!   render   票面 md + payload JSON
//!   notify   webhook 分级推送（http://；https 需反代）
//!   web      静态看板 + SSE + POST /events + 候选配置导入人工闸（std TcpListener）
//!   check    `--check` CI 关卡
//!   upgrade  版本升级接口（预留框架：版本采集 + 迁移注册表 + 计划/执行；当前 no-op）

pub mod actuate;
pub mod check;
pub mod chrony;
pub mod coap;
pub mod config;
pub mod contract;
pub mod core;
pub mod device;
pub mod effect_check;
pub mod flywheel;
pub mod hcsi;
pub mod ingest;
pub mod interface_order;
pub mod ledger;
pub mod mqtt;
pub mod notify;
pub mod pipeline;
pub mod render;
pub mod residence_io;
pub mod state;
pub mod store;
pub mod upgrade;
pub mod weather;
pub mod web;

/// 引擎版本（与回归基准票面 `引擎 v3.2-qy` 对齐）
pub const ENGINE_VERSION: &str = "v3.2-qy";
/// crate 版本
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
