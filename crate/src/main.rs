//! auto_env CLI（§5）
//!
//!   auto_env --check                  CI 关卡：契约 + 判据不变量 + 7 单回归（JSON 输出，非 0 即不过）
//!   auto_env --replay <KEY|ID|all> [--md]   回放：输出 payload JSON（--md 输出票面）
//!   auto_env --export [--db PATH]    导出库内读数 / 决策 / 留痕（JSON，偏差数据格式）
//!   auto_env ingest [--db PATH]      从 stdin 读 JSONL 读数 → 幂等入库
//!   auto_env eval [选项]             对库内读数跑一轮管线：derive→decide→state→suggest→落库（可推送）
//!   auto_env serve [选项]            网页看板 + POST /events（可自动判级）+ SSE 长连接 + 候选配置导入
//!   auto_env flywheel [选项]         反馈飞轮：偏差样本 → 候选配置 candidate JSON（T8）
//!   auto_env --replay-candidate FILE 候选配置回放对比（旧/新 MAE；未过回放关退出码 1）
//!   auto_env config import|show ...  人工闸导入候选配置（回放通过后 append 新版本生效）/ 查看配置版本
//!   auto_env --archive [选项]        热冷分库归档（三项校验全等才删明细）
//!   auto_env --version | --help
//!
//! eval / serve 的管线选项：
//!   --db PATH            SQLite 库（默认 auto_env.db）
//!   --profile K         判据档案键，如 air:Z1.2 / air:Z2.1 / air:Z1.1 / water:Z6.1
//!   --site S             case.site（如 DF01/barn_south；读数 site_id 取 '/' 前段）
//!   --points P1,P2,P3   评估点位
//!   --at TS             eval_ts（UTC epoch ms；缺省取库内水位线；serve 不用）
//!   --grade C           参数综合置信级（默认 C）
//!   --p-exp 1.0         群体暴露比例（默认 1.0）
//!   --n-animals N       动物数
//!   --budget B          D.6 预算（相对单位成本之和；缺省不设上限）
//!   --kappa K           物种 κ_s 覆盖（缺省取档案 species）
//!   --tz MIN            时区偏移分钟（默认 480）
//!   --webhook URL       http:// 推送地址（缺省 dry-run 只记不发）

use std::io::{BufRead, Write};
use std::process::ExitCode;

use auto_env::config::{self, FileConfig};
use auto_env::contract;
use auto_env::core::decide::{self, Computed};
use auto_env::flywheel;
use auto_env::core::suggest::{build_suggest, MeasureContext};
use auto_env::ingest::Reading;
use auto_env::notify::{Notifier, WebhookNotifier};
use auto_env::pipeline::{self, SiteContext};
use auto_env::render::{payload, ticket};
use auto_env::store;
use auto_env::upgrade;
use auto_env::web::{self, ServeOptions};
use auto_env::{CRATE_VERSION, ENGINE_VERSION};

fn usage() -> &'static str {
    "auto_env — 气阳环境自动化线 v0.1\n\
     \n\
     用法:\n\
     \x20 auto_env --check                                    CI 关卡（JSON，非 0 即不过）\n\
     \x20 auto_env --replay <KEY|ID|all> [--md]               回放 payload / 票面\n\
     \x20 auto_env --export [--db PATH]                       导出库内读数 / 决策 / 留痕（偏差数据）\n\
     \x20 auto_env ingest [--db PATH]                         从 stdin 读 JSONL 读数入库（幂等）\n\
     \x20 auto_env eval --profile K --site S --points P1,P2 [--at TS] [--db PATH] [--webhook URL] [--state-dir DIR]\n\
     \x20                                                   跑一轮管线：derive→decide→state→suggest→落库\n\
     \x20 auto_env serve [--addr 127.0.0.1:8787] [--db PATH] [--profile K --site S --points P1,P2] [--webhook URL] [--config PATH]\n\
     \x20             [--mqtt HOST:PORT] [--coap 0.0.0.0:5683] [--clock-limit-ms 1000] [--weather-base URL]\n\
     \x20                                                   看板 + POST /events + SSE + 候选配置导入 + 可选 MQTT/CoAP 收数\n\
     \x20 auto_env flywheel --profile K --site S --points P1 [--db PATH] [--horizon-min 30] [--out FILE]\n\
     \x20                                                   反馈飞轮：偏差样本 → 候选配置 JSON（T8）\n\
     \x20 auto_env effect-check --profile K --site S --points P1 [--db PATH] [--horizon-min 30] [--record]\n\
     \x20                                                   指令-效果核验：预测 vs 后续实测（§7.6；默认只读，--record 才落 device_events）\n\
     \x20 auto_env --replay-candidate FILE --profile K --site S --points P1 [--db PATH] [--horizon-min 30]\n\
     \x20                                                   候选配置回放对比（新 MAE 严格小于旧才通过）\n\
     \x20 auto_env config import --db PATH --file FILE [--actor NAME] [--profile K --site S --points P1] [--horizon-min 30]\n\
     \x20 auto_env config show --db PATH                 查看生效配置版本与 config_log\n\
     \x20 auto_env bulk-eval --db PATH --profile K --site S --points P1 < readings.json  # 一次性大批量入库+逐时刻评估\n\
     \x20 auto_env upgrade --db PATH [--apply]             版本升级接口（预留框架）：默认只读检查版本与可用迁移；--apply 才执行
     \x20 auto_env --backup --db PATH --to FILE [--json]   在线备份 SQLite（一致单文件快照 + integrity_check）\n\
     \x20 auto_env --archive --db PATH [--before TS | --keep-days N]\n\
     \x20                                                   热冷分库归档（三项校验全等才删明细）\n\
     \x20 auto_env ledger add --db PATH --site S --code LG.FEED --value 42.5 --day 2026-07-15 [--note 早班] [--unit kg]\n\
     \x20 auto_env ledger list --db PATH --site S          低频台账/人工巡检记录（现实锚点②③）\n\
     \x20 auto_env solar [--at TS] [--tz 480]               节气查询（时刻粒度）：当前节气 / 起止时刻 / E.5.2 阈值修正\n\
     \x20 auto_env solar --year 2026                         某年 24 节气交节时刻表（历书 2024–2031；表外为算法回退近似）\n\
     \x20 auto_env interface --requester 宋术 --site VH01 --unit balcony_box --point B1 --profile air:Z1.2 \\\n\
     \x20         --from 1794240000000 --to 1794531600000 --at 1794533400000 [--db PATH | --readings FILE] [--t-base 10] [--tz 480] [--md]\n\
     \x20                                                   生成 QYD-I 接口单（一次性·不判等级·不落库；H S M I L）\n\
     \x20 auto_env hcsi --profile air:Z1.2 [--export FILE] [--db PATH --from A --to B] [--point P1] [--out FILE]\n\
     \x20                                                   计算 HCSI 旁路（只算不判）：T_db 代理 + UCT + w_s=1.0 占位；或统计分布\n\
     \x20 auto_env residence --cluster Z1.1|Z1.2 [--db PATH --site S --at TS] [--param CODE=VALUE ...] [--veto] [--season S] [--md]\n\
     \x20                                                   阳宅 ANRI 旁路（只算不判·不进 QYD payload）：h→S→R→R̃→p→Ψ→K_bal→ANRI\n\
     \x20 auto_env residence add --db PATH --site S --code RSB.SP.01 --value 12 [--day YYYY-MM-DD]   写阳宅静态参数（medium=residence）\n\
     \x20 auto_env guangxiang --cluster Z2.1 --d19-1         光相 GPI 模型（S5 B1：D.19.1 蛋鸡算例；degraded、不进判级）\n\
     \x20 auto_env guangxiang --cluster Z2.1 --v GX.VE.01=0.64,... --o ... --a ... --t ... --rho V=0.2 [--dcross 0.42 --cv 0.28 --dphi 0.15]\n\
     \x20                                                   光相 GPI 计算（B1 模型：四相 X → Ψ → K → GPI + CI95）\n\
     \x20 auto_env weather fetch --db PATH --site S --base http://127.0.0.1:8081 --lat 31.23 --lon 121.47 [--tz Asia/Shanghai]\n\
     \x20                                                   拉取 Open-Meteo 气象参考项（source=model，不进判据）\n\
     \x20 auto_env ingest-mqtt --db PATH --broker HOST:PORT --root qiyang --count N\n\
     \x20                                                   从 MQTT broker 订阅 N 条读数入库（缺省 N=1）\n\
     \x20 auto_env device probe|read|fault|list ...       设备 driver 探测 / 总线读数入库 / 记 Fault / 查 device_events\n\
     \x20 auto_env --version | --help\n\
     \n\
     管线选项: --grade C  --grade-policy min|case  --p-exp 1.0  --n-animals N  --budget B  --kappa K  --tz 480  --winter true|false  --config PATH
               --clock-limit-ms 1000  --fallback-weather（气象数据源降级派生：缺 NH3/grad 按 0 跳过、T_eq 回退 T_db）
               --solar-apply true|false（S1 项 D：按 qy_solar.json 叠加节气 Δτ；缺省 false = 只算不叠加）\n\
     配置文件: 缺省读 ./config.toml（不存在不报错）；CLI 选项 > config.toml > 内置默认\n\
     KEY 例：EX-01 … EX-07；ID 例：QYD-A-DF01-20260715-1330-001-v1"
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(|s| s.as_str()).unwrap_or("");
    match first {
        "--check" => cmd_check(),
        "--replay" => cmd_replay(&args),
        "--export" => cmd_export(&args),
        "ingest" => cmd_ingest(&args),
        "device" => cmd_device(&args),
        "eval" => cmd_eval(&args),
        "serve" => cmd_serve(&args),
        "flywheel" => cmd_flywheel(&args),
        "effect-check" => cmd_effect_check(&args),
        "bulk-eval" => cmd_bulk_eval(&args),
        "--replay-candidate" => cmd_replay_candidate(&args),
        "config" => cmd_config(&args),
        "ledger" => cmd_ledger(&args),
        "solar" => cmd_solar(&args),
        "interface" => cmd_interface(&args),
        "hcsi" => cmd_hcsi(&args),
        "residence" => cmd_residence(&args),
        "guangxiang" => cmd_guangxiang(&args),
        "weather" => cmd_weather(&args),
        "ingest-mqtt" => cmd_ingest_mqtt(&args),
        "--archive" => cmd_archive(&args),
        "--backup" => cmd_backup(&args),
        "upgrade" => cmd_upgrade(&args),
        "--version" | "-V" => {
            println!("auto_env {CRATE_VERSION} (engine {ENGINE_VERSION})");
            ExitCode::SUCCESS
        }
        "--help" | "-h" | "" => {
            println!("{}", usage());
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("未知子命令: {other}\n\n{}", usage());
            ExitCode::from(2)
        }
    }
}

fn cmd_check() -> ExitCode {
    let report = auto_env::check::run_checks();
    println!("{}", serde_json::to_string_pretty(&report).expect("report json"));
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn cmd_replay(args: &[String]) -> ExitCode {
    let target = args.get(1).map(|s| s.as_str()).unwrap_or("");
    if target.is_empty() || target.starts_with("--") {
        eprintln!("--replay 需要 <KEY|ID|all>");
        return ExitCode::from(2);
    }
    let md = args.iter().any(|a| a == "--md");
    if target == "all" {
        let mut obj = serde_json::Map::new();
        for (key, case) in contract::cases() {
            let comp = decide::compute(case);
            obj.insert(key.clone(), serde_json::to_value(&comp).expect("json"));
        }
        println!("{}", serde_json::to_string_pretty(&serde_json::Value::Object(obj)).expect("json"));
        return ExitCode::SUCCESS;
    }
    match contract::find_case(target) {
        Some(case) => {
            let comp = decide::compute(case);
            if md {
                print!("{}", ticket::render_md(&comp));
            } else {
                println!("{}", payload::to_pretty(&comp));
            }
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("未找到案例: {target}（可用: {:?}）", contract::case_names());
            ExitCode::from(2)
        }
    }
}

fn cmd_export(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    if !std::path::Path::new(&db).exists() {
        eprintln!("数据库不存在: {db}（先 ingest 或 serve 生成）");
        return ExitCode::from(2);
    }
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    let readings = store::list_readings(&conn).unwrap_or_default();
    let watermark = store::watermark(&conn).ok().flatten();
    let decisions = store::list_decisions(&conn, 10_000).unwrap_or_default();
    let lateness = store::list_lateness(&conn).unwrap_or_default();
    let clock_events = store::list_clock_events(&conn).unwrap_or_default();
    let limit_freq = store::list_limit_freq(&conn).unwrap_or_default();
    let cold_agg = store::list_cold_agg(&conn).unwrap_or_default();
    let device_events = store::list_device_events(&conn).unwrap_or_default();
    let config_log = store::list_config_log(&conn, 10_000).unwrap_or_default();
    let active_config_version = store::active_config_version(&conn).ok().flatten();
    let decisions_json: Vec<serde_json::Value> = decisions
        .iter()
        .map(|d| {
            serde_json::json!({
                "decision_id": d.decision_id,
                "qyd_id": d.qyd_id,
                "ts": d.ts,
                "eval_ts": d.eval_ts,
                "state": d.state.as_str(),
                "track": d.track.as_str(),
                "parent_id": d.parent_id,
                "child_ids": d.child_ids,
                "rule_id": d.rule_id,
                "level_calc": d.level_calc,
                "level_group_issued": d.level_group_issued,
                "s_qy": d.s_qy,
                "input_fingerprint": d.input_fingerprint,
                "payload": serde_json::from_str::<serde_json::Value>(&d.payload).unwrap_or(serde_json::Value::String(d.payload.clone())),
            })
        })
        .collect();
    let lateness_json: Vec<serde_json::Value> = lateness
        .iter()
        .map(|(id, ts, lag)| serde_json::json!({"reading_id": id, "ts": ts, "lag_ms": lag}))
        .collect();
    let clock_json: Vec<serde_json::Value> = clock_events
        .iter()
        .map(|(id, ts, kind, detail)| serde_json::json!({"id": id, "ts": ts, "kind": kind, "detail": detail}))
        .collect();
    let limit_freq_json: Vec<serde_json::Value> = limit_freq
        .iter()
        .map(|(site, code, day, lim)| serde_json::json!({"site": site, "code": code, "day": day, "is_limiting": lim}))
        .collect();
    let cold_json: Vec<serde_json::Value> = cold_agg
        .iter()
        .map(|(site, point, code, hour, n, vmin, vmax, vsum)| {
            serde_json::json!({"site": site, "point_id": point, "code": code, "hour": hour, "n": n, "v_min": vmin, "v_max": vmax, "v_sum": vsum})
        })
        .collect();
    let dev_json: Vec<serde_json::Value> = device_events
        .iter()
        .map(|(id, device, ts, status, rule, evidence)| {
            serde_json::json!({"id": id, "device_id": device, "ts": ts, "status": status, "rule_id": rule, "evidence": evidence})
        })
        .collect();
    let cfg_json: Vec<serde_json::Value> = config_log
        .iter()
        .map(|(version, key, value, ts, actor)| serde_json::json!({"version": version, "key": key, "value": value, "ts": ts, "actor": actor}))
        .collect();
    let out = serde_json::json!({
        "format": "auto_env.export/v2",
        "db": db,
        "schema_version": store::SCHEMA_VERSION,
        "watermark_ts": watermark,
        "active_config_version": active_config_version,
        "counts": {
            "readings": readings.len(),
            "decisions": decisions.len(),
            "lateness": lateness.len(),
            "clock_events": clock_events.len(),
            "limit_freq": limit_freq.len(),
            "cold_agg": cold_agg.len(),
            "device_events": device_events.len(),
            "config_log": config_log.len(),
        },
        "readings": readings,
        "decisions": decisions_json,
        "lateness": lateness_json,
        "clock_events": clock_json,
        "limit_freq": limit_freq_json,
        "cold_agg": cold_json,
        "device_events": dev_json,
        "config_log": cfg_json,
    });
    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
    ExitCode::SUCCESS
}

fn cmd_ingest(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    let use_chrony = args.iter().any(|a| a == "--chrony");
    let local_offset_ms = if use_chrony {
        use auto_env::chrony::ClockSource;
        auto_env::chrony::ChronySource::new().offset_ms()
    } else {
        None
    };
    let stdin = std::io::stdin();
    let mut accepted = 0usize;
    let mut inserted = 0usize;
    let mut errors = Vec::new();
    for (i, line) in stdin.lock().lines().enumerate() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                errors.push(format!("line {}: {e}", i + 1));
                break;
            }
        };
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match serde_json::from_str::<Reading>(t) {
            Ok(mut r) => {
                // v0.2：chrony 本机偏移作为数据质量字段随读数落盘（--chrony 开启；否则保留 payload 自带）
                if use_chrony && r.clock_offset_ms.is_none() {
                    r.clock_offset_ms = local_offset_ms;
                }
                accepted += 1;
                match store::insert_reading(&conn, &r) {
                    Ok(true) => inserted += 1,
                    Ok(false) => {}
                    Err(e) => errors.push(format!("line {}: db {e}", i + 1)),
                }
                let _ = store::advance_watermark(&conn, r.ts);
            }
            Err(e) => errors.push(format!("line {}: {e}", i + 1)),
        }
    }
    let summary = serde_json::json!({"db": db, "accepted": accepted, "inserted": inserted, "errors": errors});
    println!("{}", serde_json::to_string_pretty(&summary).expect("json"));
    if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// 从 CLI 选项 + config.toml 装配 `SiteContext`（优先级：CLI > config.toml）
fn site_context_from_args(args: &[String], cfg: &FileConfig) -> Result<SiteContext, String> {
    let profile = flag_value(args, "--profile")
        .or_else(|| cfg.profile.clone())
        .ok_or("缺少 --profile（如 air:Z1.2）")?;
    let site = flag_value(args, "--site")
        .or_else(|| cfg.site.clone())
        .ok_or("缺少 --site（如 DF01/barn_south）")?;
    let points: Vec<String> = match flag_value(args, "--points") {
        Some(ps) => ps.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        None => cfg.points.clone().unwrap_or_default(),
    };
    if points.is_empty() {
        return Err("缺少 --points（如 P1,P2,P3）".into());
    }
    let point_refs: Vec<&str> = points.iter().map(|s| s.as_str()).collect();
    let mut ctx = SiteContext::new(&site, &profile, &point_refs);
    if let Some(g) = flag_value(args, "--grade").or_else(|| cfg.grade.clone()) {
        ctx.grade = Some(g);
    }
    // D.3.1 取低策略：--grade-policy min（或 config.toml pipeline.grade_policy）；缺省回显单据级
    if let Some(gp) = flag_value(args, "--grade-policy") {
        if gp != "min" && gp != "case" {
            return Err(format!("--grade-policy 非法: {gp}（min|case）"));
        }
        ctx.grade_policy = Some(gp);
    } else if cfg.grade_policy.is_some() {
        ctx.grade_policy = cfg.grade_policy.clone();
    }
    if let Some(v) = flag_value(args, "--p-exp") {
        ctx.p_exp = Some(v.parse::<f64>().map_err(|_| format!("--p-exp 非法: {v}"))?);
    } else if cfg.p_exp.is_some() {
        ctx.p_exp = cfg.p_exp;
    }
    if let Some(v) = flag_value(args, "--n-animals") {
        ctx.n_animals = Some(v.parse::<u32>().map_err(|_| format!("--n-animals 非法: {v}"))?);
    } else if cfg.n_animals.is_some() {
        ctx.n_animals = cfg.n_animals;
    }
    if let Some(v) = flag_value(args, "--budget") {
        ctx.budget = Some(v.parse::<f64>().map_err(|_| format!("--budget 非法: {v}"))?);
    } else if cfg.budget.is_some() {
        ctx.budget = cfg.budget;
    }
    if let Some(v) = flag_value(args, "--kappa") {
        ctx.kappa_s = Some(v.parse::<f64>().map_err(|_| format!("--kappa 非法: {v}"))?);
    } else if cfg.kappa_s.is_some() {
        ctx.kappa_s = cfg.kappa_s;
    }
    if let Some(v) = flag_value(args, "--tz") {
        ctx.tz_offset_min = v.parse::<i32>().map_err(|_| format!("--tz 非法: {v}"))?;
    } else if let Some(tz) = cfg.tz_offset_min {
        ctx.tz_offset_min = tz;
    }
    if let Some(v) = flag_value(args, "--winter") {
        ctx.winter = Some(match v.as_str() {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            _ => return Err(format!("--winter 非法: {v}（true|false）")),
        });
    } else if cfg.winter.is_some() {
        ctx.winter = cfg.winter;
    }
    if let Some(v) = flag_value(args, "--clock-limit-ms") {
        ctx.clock_limit_ms = v.parse::<i64>().map_err(|_| format!("--clock-limit-ms 非法: {v}"))?;
    }
    if args.iter().any(|a| a == "--fallback-weather") {
        ctx.fallback = Some(SiteContext::weather_fallback());
    }
    // S1（项 D）：节气阈值修正叠加（CLI > config.toml；缺省 false）
    if let Some(v) = flag_value(args, "--solar-apply") {
        ctx.solar_apply = Some(match v.as_str() {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            _ => return Err(format!("--solar-apply 非法: {v}（true|false）")),
        });
    } else if let Some(v) = cfg.solar_apply {
        ctx.solar_apply = Some(v);
    }
    // S4（项 A）：阳宅簇码（"Z1.1" 马 / "Z1.2" 牛）；CLI > config [pipeline] residence；缺省 None = 不算阳宅旁路
    if let Some(v) = flag_value(args, "--residence") {
        ctx.residence = Some(v);
    } else if let Some(v) = cfg.residence.clone() {
        ctx.residence = Some(v);
    }
    Ok(ctx)
}

fn cfg_path(args: &[String]) -> String {
    flag_value(args, "--config").unwrap_or_else(|| "config.toml".to_string())
}

fn load_cfg(args: &[String]) -> Result<FileConfig, String> {
    config::load(&cfg_path(args))
}

fn db_path(args: &[String], cfg: &FileConfig) -> String {
    flag_value(args, "--db").or_else(|| cfg.serve_db.clone()).unwrap_or_else(|| "auto_env.db".to_string())
}

fn cmd_eval(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let ctx = match site_context_from_args(args, &cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("eval 参数错误: {e}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    let eval_ts = match flag_value(args, "--at") {
        Some(v) => match v.parse::<i64>() {
            Ok(t) => t,
            Err(_) => {
                eprintln!("--at 非法（需要 UTC epoch ms）: {v}");
                return ExitCode::from(2);
            }
        },
        None => match store::watermark(&conn).ok().flatten() {
            Some(t) => t,
            None => {
                eprintln!("库内没有水位线（无读数）：请先 ingest 或用 --at 指定 eval_ts");
                return ExitCode::from(2);
            }
        },
    };
    let out = match pipeline::run_cycle(&conn, &ctx, eval_ts) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("eval 失败: {e}");
            return ExitCode::from(1);
        }
    };
    let mut push = serde_json::Value::Null;
    if let Some(url) = flag_value(args, "--webhook") {
        if let Some(sg) = &out.suggest {
            let n = WebhookNotifier::new(&url);
            match n.send(sg) {
                Ok(ch) => push = serde_json::json!({"channel": ch.as_str(), "ok": true}),
                Err(e) => push = serde_json::json!({"channel": "error", "ok": false, "error": e}),
            }
        }
    }
    // 状态快照：`--state-dir` 或 `[state] dir` 配了才写 `<dir>/hcsi.json`（S3 收口；只读旁路，不进判据）
    let mut hcsi_state = serde_json::Value::Null;
    if let Some(dir) = flag_value(args, "--state-dir").or_else(|| cfg.state_dir.clone()) {
        if !dir.trim().is_empty() {
            match &out.hcsi {
                Some(h) => match auto_env::hcsi::write_state(&dir, h, out.eval_ts) {
                    Ok(path) => hcsi_state = serde_json::json!({"path": path, "ok": true}),
                    Err(e) => hcsi_state = serde_json::json!({"ok": false, "error": e}),
                },
                None => hcsi_state = serde_json::json!({"ok": false, "skipped": "本轮无 HCSI 旁路（档案无 hcsi_defaults 或 no_data）"}),
            }
        }
    }
    let summary = serde_json::json!({
        "eval_ts": out.eval_ts,
        "no_data": out.no_data,
        "freshness": out.freshness.as_str(),
        "missing_limiting": out.missing_limiting,
        "stale_objects": out.stale_objects,
        "decision": {
            "decision_id": out.decision.decision_id,
            "qyd_id": out.decision.qyd_id,
            "state": out.decision.state.as_str(),
            "level_calc": out.decision.level_calc,
            "level_group_issued": out.decision.level_group_issued,
            "s_qy": out.decision.s_qy,
            "rule_id": out.decision.rule_id,
            "input_fingerprint": out.decision.input_fingerprint,
            "inserted": out.inserted,
        },
        "trend_rule": out.trend_rule,
        "suggest": out.suggest,
        "plan": out.plan,
        "push": push,
        "solar_term": out.solar_term,
        "solar_modifiers": out.solar_modifiers,
        "hcsi": out.hcsi,
        "hcsi_state": hcsi_state,
        "residence": out.residence,
    });
    println!("{}", serde_json::to_string_pretty(&summary).expect("json"));
    ExitCode::SUCCESS
}

fn cmd_serve(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let addr = flag_value(args, "--addr")
        .or_else(|| cfg.serve_addr.clone())
        .unwrap_or_else(|| "127.0.0.1:8787".to_string());
    let db = db_path(args, &cfg);
    let cli_has_pipeline = args.iter().any(|a| a == "--profile" || a == "--site" || a == "--points");
    let cfg_has_pipeline = cfg.profile.is_some();
    let pipeline_ctx = if cli_has_pipeline || cfg_has_pipeline {
        match site_context_from_args(args, &cfg) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("serve 参数错误: {e}");
                return ExitCode::from(2);
            }
        }
    } else {
        None
    };
    let webhook = flag_value(args, "--webhook").or_else(|| cfg.webhook.clone());
    // v0.2：MQTT / CoAP / chrony 选项（CLI > config.toml）
    let mqtt_broker = flag_value(args, "--mqtt").or_else(|| {
        if cfg.mqtt_enabled == Some(true) { cfg.mqtt_broker.clone() } else { None }
    });
    let mqtt_topic_root = cfg.mqtt_topic_root.clone();
    let coap_udp = flag_value(args, "--coap").or_else(|| {
        if cfg.coap_enabled == Some(true) { cfg.coap_udp_addr.clone() } else { None }
    });
    let clock_limit_ms = flag_value(args, "--clock-limit-ms").and_then(|v| v.parse::<i64>().ok()).or(cfg.clock_limit_ms);
    let backup_dir = cfg.backup_dir.clone();
    let opts = ServeOptions { pipeline: pipeline_ctx, webhook, mqtt_broker, mqtt_topic_root, coap_udp: coap_udp.clone(), clock_limit_ms, backup_dir };
    let state = match web::build_state(&db, opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("serve 初始化失败: {e}");
            return ExitCode::from(1);
        }
    };
    // v0.2：CoAP UDP 监听（与 HTTP 共用同一 AppState）
    if let Some(udp) = coap_udp {
        let st = std::sync::Arc::clone(&state);
        let udp_addr = udp.clone();
        std::thread::spawn(move || {
            if let Err(e) = auto_env::coap::serve_udp(&udp_addr, move |payload| {
                let readings: Vec<Reading> = match serde_json::from_slice::<serde_json::Value>(payload) {
                    Ok(serde_json::Value::Array(arr)) => arr.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect(),
                    Ok(v) => serde_json::from_value(v).map(|r: Reading| vec![r]).unwrap_or_default(),
                    Err(_) => Vec::new(),
                };
                if readings.is_empty() {
                    return Err("bad payload".to_string());
                }
                Ok(web::ingest_public(&st, &readings))
            }) {
                eprintln!("[auto_env] CoAP 监听失败 {udp_addr}: {e}");
            }
        });
        eprintln!("[auto_env] CoAP 监听: coap://{udp}/events (POST JSON 读数)");
    }
    // v0.2：Open-Meteo 气象参考项定时拉取（--weather-base 或 config [weather] enabled=true）
    let weather_base = flag_value(args, "--weather-base").or_else(|| {
        if cfg.weather_enabled == Some(true) { cfg.weather_base.clone() } else { None }
    });
    if let Some(base) = weather_base {
        let site_id = pipeline_ctx_id(&state);
        let lat = cfg.weather_lat.unwrap_or(31.23);
        let lon = cfg.weather_lon.unwrap_or(121.47);
        let tz = cfg.weather_tz.clone().unwrap_or_else(|| "Asia/Shanghai".to_string());
        let interval_s = cfg.weather_interval_s.unwrap_or(900).max(10);
        let st = std::sync::Arc::clone(&state);
        eprintln!("[auto_env] weather 定时拉取: base={base} interval={interval_s}s site={site_id}");
        std::thread::spawn(move || loop {
            if let Ok(conn) = st.db.lock() {
                match auto_env::weather::fetch_and_store(&conn, &site_id, &base, lat, lon, &tz, 5000) {
                    Ok(n) => eprintln!("[auto_env] weather 拉取 ok: stored={n}"),
                    Err(e) => eprintln!("[auto_env] weather 拉取失败: {e}"),
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(interval_s));
        });
    }
    if let Err(e) = web::serve_with_state(&addr, state) {
        eprintln!("serve 失败: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// 取 state 里的站点 ID（site 首段；无管线 → "DF01"）
fn pipeline_ctx_id(state: &std::sync::Arc<web::AppState>) -> String {
    state
        .pipeline
        .as_ref()
        .map(|c| c.site_id().to_string())
        .unwrap_or_else(|| "DF01".to_string())
}

/// 高频吞吐模式：直接读 stdin 的读数 JSON 数组（一次性长批量），逐条入库 → 批量 eval（所有点一次评估）
/// 输出：accepted/inserted/evals/elapsed_ms/eps/reads_per_s/evals_per_s/db
fn cmd_bulk_eval(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let ctx = match site_context_from_args(args, &cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bulk-eval 参数错误: {e}");
            return ExitCode::from(2);
        }
    };
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    // 读 stdin 全部（JSON 数组）
    let mut text = String::new();
    if std::io::Read::read_to_string(&mut std::io::stdin(), &mut text).is_err() {
        eprintln!("bulk-eval: 读取 stdin 失败");
        return ExitCode::from(2);
    }
    let rows: Vec<Reading> = match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(serde_json::Value::Array(a)) => a.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect(),
        Ok(v) => serde_json::from_value(v).into_iter().collect(),
        Err(e) => {
            eprintln!("bulk-eval: stdin JSON 非法: {e}");
            return ExitCode::from(2);
        }
    };
    let n_in = rows.len();
    let t0 = std::time::Instant::now();
    // 逐条 INSERT OR IGNORE（一个事务内，模拟收数持久化）
    let _ = conn.execute_batch("BEGIN");
    let mut inserted = 0usize;
    for r in &rows {
        if let Ok(true) = store::insert_reading(&conn, r) {
            inserted += 1;
        }
    }
    let _ = conn.execute_batch("COMMIT");
    if let Some(max_ts) = rows.iter().map(|r| r.ts).max() {
        let _ = store::advance_watermark(&conn, max_ts);
    }
    // 每个不同 ts 时刻做一轮 eval（真实流式节拍），同 ts 组内读数一起入库后评估
    let mut ts_list: Vec<i64> = rows.iter().map(|r| r.ts).collect();
    ts_list.sort_unstable();
    ts_list.dedup();
    let mut evals = 0usize;
    let mut issued_dist: std::collections::BTreeMap<u8, usize> = std::collections::BTreeMap::new();
    // 用 eval_ts + 小步运行：每 ts 一次 run_cycle（LOOKBACK 2h 窗口内）
    for ts in &ts_list {
        match pipeline::run_cycle(&conn, &ctx, *ts) {
            Ok(o) => {
                evals += 1;
                *issued_dist.entry(o.decision.level_group_issued).or_insert(0) += 1;
            }
            Err(_) => {}
        }
    }
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let secs = (elapsed_ms as f64 / 1000.0).max(0.001);
    let out = serde_json::json!({
        "mode": "bulk-eval",
        "db": db,
        "input_readings": n_in,
        "inserted": inserted,
        "evals": evals,
        "elapsed_ms": elapsed_ms,
        "reads_per_s": (n_in as f64 / secs).round(),
        "evals_per_s": (evals as f64 / secs).round(),
        "issued_distribution": issued_dist,
    });
    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
    ExitCode::SUCCESS
}

/// 指令-效果核验（§7.6）：预测 vs 后续实测。默认只读出报告；`--record` 才把结果
/// append 到 device_events（写操作需显式，避免看板/巡检读路径产生副作用）。
fn cmd_effect_check(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let ctx = match site_context_from_args(args, &cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("effect-check 参数错误: {e}");
            return ExitCode::from(2);
        }
    };
    let horizon_min: i64 = flag_value(args, "--horizon-min").and_then(|v| v.parse().ok()).unwrap_or(30);
    if horizon_min <= 0 {
        eprintln!("--horizon-min 必须为正整数");
        return ExitCode::from(2);
    }
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    let checks = match auto_env::effect_check::collect(&conn, &ctx, horizon_min * 60_000) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("核验收集失败: {e}");
            return ExitCode::from(1);
        }
    };
    let rep = auto_env::effect_check::summarize(checks);
    let recorded = if args.iter().any(|a| a == "--record") {
        match auto_env::effect_check::record(&conn, &rep.checks) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("写核验留痕失败: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        0
    };
    let out = serde_json::json!({
        "db": db, "site": ctx.site_id(), "horizon_min": horizon_min,
        "decisions": rep.decisions, "achieved": rep.achieved, "partial": rep.partial,
        "not_achieved": rep.not_achieved, "insufficient": rep.insufficient,
        "recorded": recorded, "checks": rep.checks,
    });
    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
    ExitCode::SUCCESS
}

fn cmd_flywheel(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let ctx = match site_context_from_args(args, &cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("flywheel 参数错误: {e}");
            return ExitCode::from(2);
        }
    };
    let horizon_min: i64 = flag_value(args, "--horizon-min").and_then(|v| v.parse().ok()).unwrap_or(30);
    if horizon_min <= 0 {
        eprintln!("--horizon-min 必须为正整数");
        return ExitCode::from(2);
    }
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    match flywheel::build_candidate(&conn, &ctx, horizon_min * 60_000) {
        Ok(cand) => {
            let txt = serde_json::to_string_pretty(&cand).expect("json");
            if let Some(out) = flag_value(args, "--out") {
                if let Err(e) = std::fs::write(&out, &txt) {
                    eprintln!("写候选配置失败 {out}: {e}");
                    return ExitCode::from(1);
                }
            }
            println!("{txt}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("生成候选配置失败: {e}");
            ExitCode::from(1)
        }
    }
}

fn cmd_replay_candidate(args: &[String]) -> ExitCode {
    let file = match args.get(1) {
        Some(f) if !f.starts_with("--") => f.clone(),
        _ => {
            eprintln!("--replay-candidate 需要候选配置文件路径");
            return ExitCode::from(2);
        }
    };
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let ctx = match site_context_from_args(args, &cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("回放参数错误: {e}");
            return ExitCode::from(2);
        }
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("读取候选配置失败 {file}: {e}");
            return ExitCode::from(2);
        }
    };
    let cand: flywheel::Candidate = match serde_json::from_str(&text) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("候选配置解析失败: {e}");
            return ExitCode::from(2);
        }
    };
    let horizon_ms = flag_value(args, "--horizon-min")
        .and_then(|v| v.parse::<i64>().ok())
        .map(|m| m * 60_000)
        .unwrap_or(cand.created_from.horizon_ms);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    match flywheel::replay_candidate(&conn, &ctx, &cand, horizon_ms) {
        Ok(rep) => {
            println!("{}", serde_json::to_string_pretty(&rep).expect("json"));
            if rep.pass {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("回放失败: {e}");
            ExitCode::from(1)
        }
    }
}

fn cmd_config(args: &[String]) -> ExitCode {
    let sub = args.get(1).map(|s| s.as_str()).unwrap_or("");
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    match sub {
        "show" => {
            let active = store::active_config_version(&conn).ok().flatten();
            let log = store::list_config_log(&conn, 100).unwrap_or_default();
            let log_json: Vec<serde_json::Value> = log
                .iter()
                .map(|(v, k, val, ts, actor)| {
                    let parsed = if matches!(k.as_str(), "effects" | "changed" | "replay") {
                        serde_json::from_str::<serde_json::Value>(val)
                            .unwrap_or(serde_json::Value::String(val.clone()))
                    } else {
                        serde_json::Value::String(val.clone())
                    };
                    serde_json::json!({"version": v, "key": k, "value": parsed, "ts": ts, "actor": actor})
                })
                .collect();
            let source = if active.is_some() { "flywheel" } else { "contract" };
            let out = serde_json::json!({
                "db": db,
                "active_version": active,
                "contract_version": contract::profiles_version(),
                "effects_source": source,
                "config_log": log_json,
            });
            println!("{}", serde_json::to_string_pretty(&out).expect("json"));
            ExitCode::SUCCESS
        }
        "import" => {
            let file = match flag_value(args, "--file") {
                Some(f) => f,
                None => {
                    eprintln!("config import 需要 --file FILE（候选配置 JSON）");
                    return ExitCode::from(2);
                }
            };
            let ctx = match site_context_from_args(args, &cfg) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("config import 参数错误: {e}");
                    return ExitCode::from(2);
                }
            };
            let text = match std::fs::read_to_string(&file) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("读取候选配置失败 {file}: {e}");
                    return ExitCode::from(2);
                }
            };
            let cand: flywheel::Candidate = match serde_json::from_str(&text) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("候选配置解析失败: {e}");
                    return ExitCode::from(2);
                }
            };
            let horizon_ms = flag_value(args, "--horizon-min")
                .and_then(|v| v.parse::<i64>().ok())
                .map(|m| m * 60_000)
                .unwrap_or(cand.created_from.horizon_ms);
            let replay = match flywheel::replay_candidate(&conn, &ctx, &cand, horizon_ms) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("回放失败: {e}");
                    return ExitCode::from(1);
                }
            };
            let dry = args.iter().any(|a| a == "--dry-run");
            if dry || !replay.pass {
                let out = serde_json::json!({
                    "applied": false,
                    "dry_run": dry,
                    "replay": replay,
                    "error": if replay.pass { serde_json::Value::Null } else { serde_json::Value::String("回放未证明贴合度提升，拒绝导入".into()) },
                });
                println!("{}", serde_json::to_string_pretty(&out).expect("json"));
                return if replay.pass { ExitCode::SUCCESS } else { ExitCode::from(1) };
            }
            let actor = flag_value(args, "--actor").unwrap_or_else(|| "cli".to_string());
            let ts = flag_value(args, "--at")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0)
                });
            match flywheel::apply_candidate(&conn, &cand, &replay, &actor, ts) {
                Ok(res) => {
                    let out = serde_json::json!({"applied": true, "result": res, "replay": replay});
                    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("导入失败: {e}");
                    ExitCode::from(1)
                }
            }
        }
        _ => {
            eprintln!("config 子命令: show | import（用法见 --help）");
            ExitCode::from(2)
        }
    }
}

/// 在线备份 SQLite（§6 / 运维）：`--backup --db SRC --to DST [--json]`
/// 打印 JSON 摘要；`--quiet` 只输出一行。退出码非 0 表示失败。
fn cmd_backup(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let src = db_path(args, &cfg);
    let Some(dst) = flag_value(args, "--to") else {
        eprintln!("--backup 需要 --to FILE（目标备份文件路径）\n\n{}", usage());
        return ExitCode::from(2);
    };
    match store::backup_to(&src, &dst) {
        Ok(rep) => {
            if args.iter().any(|a| a == "--quiet") {
                println!("backup ok -> {} ({} bytes, readings={}, decisions={})", rep.target, rep.bytes, rep.counts.readings, rep.counts.decisions);
            } else {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({
                    "format": "auto_env.backup/v1",
                    "ok": true,
                    "backup": rep,
                })).expect("json"));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("backup 失败: {e}");
            ExitCode::from(1)
        }
    }
}

/// 版本升级接口（预留框架）：默认只读检查；--apply 才执行迁移。
fn cmd_upgrade(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    let apply = args.iter().any(|a| a == "--apply");
    let result = if apply {
        upgrade::apply(&conn)
    } else {
        Ok(upgrade::plan(&conn).to_json())
    };
    match result {
        Ok(report) => {
            println!("{}", serde_json::to_string_pretty(&report).expect("json"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("upgrade 失败: {e}");
            ExitCode::from(1)
        }
    }
}

fn cmd_archive(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    let before = match flag_value(args, "--before") {
        Some(v) => match v.parse::<i64>() {
            Ok(t) => t,
            Err(_) => {
                eprintln!("--before 非法（需要 UTC epoch ms）: {v}");
                return ExitCode::from(2);
            }
        },
        None => {
            let keep_days: i64 = flag_value(args, "--keep-days")
                .and_then(|v| v.parse().ok())
                .or(cfg.archive_keep_days)
                .unwrap_or(7);
            match store::watermark(&conn).ok().flatten() {
                Some(wm) => wm - keep_days * 86_400_000,
                None => {
                    eprintln!("库内没有水位线（无读数）：请用 --before 指定归档截止时刻");
                    return ExitCode::from(2);
                }
            }
        }
    };
    match store::archive_cold(&conn, before) {
        Ok(rep) => {
            println!("{}", serde_json::to_string_pretty(&rep).expect("json"));
            if rep.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("归档失败: {e}");
            ExitCode::from(1)
        }
    }
}

/// S1（项 D）：节气查询 / 某年 24 节气表（时刻粒度；JSON 输出）
fn cmd_solar(args: &[String]) -> ExitCode {
    use auto_env::core::solar;
    let tz: i32 = flag_value(args, "--tz").and_then(|v| v.parse().ok()).unwrap_or(480);
    if let Some(y) = flag_value(args, "--year") {
        let year: i32 = match y.parse() {
            Ok(v) => v,
            Err(_) => {
                eprintln!("--year 非法: {y}");
                return ExitCode::from(2);
            }
        };
        let sc = contract::solar();
        let items: Vec<serde_json::Value> = solar::solar_terms(year)
            .into_iter()
            .map(|(ts, name)| {
                let (c, h) = (sc.delta.cold_offset(name), sc.delta.heat_offset(name));
                serde_json::json!({
                    "term": name,
                    "name_zh": solar::term_name_zh(name),
                    "ts": ts,
                    "local": solar::format_local(ts, tz),
                    "cold_tau_offset": c,
                    "heat_tau_offset": h,
                })
            })
            .collect();
        let exact = solar::solar_terms_exact(year);
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "year": year,
                "tz_offset_min": tz,
                "exact": exact,
                "source": if exact { "历书时刻表（ytliu0 气朔表 / GB/T 33661 口径，UTC+8 分钟取整）" } else { "天文算法回退（Meeus 低精度，近似 ±15 min）" },
                "terms": items,
            }))
            .expect("json")
        );
        return ExitCode::SUCCESS;
    }
    // 当前/指定时刻的节气
    let ts = match flag_value(args, "--at") {
        Some(v) => match v.parse::<i64>() {
            Ok(t) => t,
            Err(_) => {
                eprintln!("--at 非法（需要 UTC epoch ms）: {v}");
                return ExitCode::from(2);
            }
        },
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0),
    };
    let Some((name, t0, t1)) = solar::solar_term_span(ts, tz) else {
        eprintln!("无法确定节气（时刻超出支持范围）");
        return ExitCode::from(1);
    };
    let sc = contract::solar();
    let year = solar::format_local(ts, tz)[..4].parse::<i32>().unwrap_or(0);
    let out = serde_json::json!({
        "ts": ts,
        "local": solar::format_local(ts, tz),
        "tz_offset_min": tz,
        "term": name,
        "name_zh": solar::term_name_zh(name),
        "starts_at": t0,
        "starts_local": solar::format_local(t0, tz),
        "ends_at": t1,
        "ends_local": solar::format_local(t1, tz),
        "exact": solar::solar_terms_exact(year),
        "modifiers": {
            "cold_tau_offset": sc.delta.cold_offset(name),
            "heat_tau_offset": sc.delta.heat_offset(name),
            "grade": sc.grade,
            "src": sc.src,
            "note": "E.5.2 演示 ◇D；仅当 [solar] apply=true / --solar-apply true 时才叠加到判据 τ"
        }
    });
    println!("{}", serde_json::to_string_pretty(&out).expect("json"));
    ExitCode::SUCCESS
}

fn cmd_ledger(args: &[String]) -> ExitCode {
    let sub = args.get(1).map(|s| s.as_str()).unwrap_or("");
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    match sub {
        "add" => {
            let site_id = match flag_value(args, "--site") {
                Some(s) => s.split('/').next().unwrap_or(&s).to_string(),
                None => {
                    eprintln!("ledger add 需要 --site");
                    return ExitCode::from(2);
                }
            };
            let code = flag_value(args, "--code").unwrap_or_else(|| "LG.FEED".to_string());
            let value = match flag_value(args, "--value").and_then(|v| v.parse::<f64>().ok()) {
                Some(v) => v,
                None => {
                    eprintln!("ledger add 需要数字 --value");
                    return ExitCode::from(2);
                }
            };
            let day = match flag_value(args, "--day").or_else(|| flag_value(args, "--ts")) {
                Some(d) => d,
                None => {
                    eprintln!("ledger add 需要 --day YYYY-MM-DD（或 --ts epoch ms）");
                    return ExitCode::from(2);
                }
            };
            let inp = auto_env::ledger::LedgerInput {
                site_id,
                code,
                value,
                day,
                unit: flag_value(args, "--unit"),
                note: flag_value(args, "--note"),
                epoch: 0,
                ts: flag_value(args, "--ts").and_then(|v| v.parse::<i64>().ok()),
            };
            match auto_env::ledger::add(&conn, &inp) {
                Ok(new) => {
                    println!("{}", serde_json::json!({"added": new, "input": inp}));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("ledger add 失败: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "list" => {
            let site = flag_value(args, "--site").unwrap_or_else(|| "DF01".to_string());
            let site = site.split('/').next().unwrap_or(&site).to_string();
            let rows = auto_env::ledger::list(&conn, &site).unwrap_or_default();
            let items: Vec<serde_json::Value> = rows
                .iter()
                .map(|r| {
                    let info = auto_env::ledger::code_info(&r.code);
                    serde_json::json!({"ts": r.ts, "code": r.code, "name": info.map(|x| x.0), "value": r.value, "unit": r.unit, "note": r.purpose})
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"db": db, "site": site, "items": items})).expect("json"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("ledger 子命令: add | list（用法见 --help）");
            ExitCode::from(2)
        }
    }
}

/// 气象参考码 → 现场读数码（同一物理量）
fn code_to_panel(wx: &str) -> &'static str {
    match wx {
        auto_env::weather::CODE_T2M => "QR.RA.01",
        auto_env::weather::CODE_RH => "QR.RA.02",
        auto_env::weather::CODE_WSPD => "QW.WC.01",
        auto_env::weather::CODE_RAD => "QE.EC.01",
        _ => "WX.UNKNOWN",
    }
}

/// 解析 `YYYY-MM-DD`（按给定时区的当日 00:00）或 epoch ms；`HH` 后缀（如 2026-11-13T09:00）也接受
fn parse_ts_arg(v: &str, tz_offset_min: i32) -> Option<i64> {
    if let Ok(ms) = v.parse::<i64>() {
        return Some(ms);
    }
    // 2026-11-10 或 2026-11-10T00:00 / 2026-11-10T09:00
    let (date, hm) = match v.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (v, None),
    };
    let ms = auto_env::ledger::day_to_ts(date)?;
    match hm {
        None => Some(ms - (tz_offset_min as i64) * 60_000), // 本地 00:00 → UTC ms
        Some(t) => {
            let (hh, mm) = t.split_once(':').unwrap_or((t, "0"));
            let hh: i64 = hh.parse().ok()?;
            let mm: i64 = mm.parse().ok()?;
            Some(ms + hh * 3_600_000 + mm * 60_000 - (tz_offset_min as i64) * 60_000)
        }
    }
}

/// S5（项 B，B1）：光相 GPI 模型 CLI（只建模型、degraded、不进判级）
fn cmd_guangxiang(args: &[String]) -> ExitCode {
    use auto_env::core::guangxiang as G;
    let c = contract::light();
    let cluster = flag_value(args, "--cluster").unwrap_or_else(|| "Z2.1".to_string());
    if !c.species.contains_key(&cluster) {
        eprintln!("未知光相簇: {cluster}（可用: {:?}）", c.species.keys().collect::<Vec<_>>());
        return ExitCode::from(2);
    }
    // 解析 `--v CODE=VALUE,...` 形式的分项
    let parse_obs = |flag: &str| -> Result<indexmap::IndexMap<String, f64>, String> {
        let mut m = indexmap::IndexMap::new();
        if let Some(v) = flag_value(args, flag) {
            for kv in v.split(',') {
                let kv = kv.trim();
                if kv.is_empty() {
                    continue;
                }
                let (k, val) = kv.split_once('=').ok_or_else(|| format!("{flag} 需要 CODE=VALUE，得到 {kv:?}"))?;
                let f: f64 = val.parse().map_err(|_| format!("{flag} {k} 的值非法: {val}"))?;
                m.insert(k.trim().to_string(), f);
            }
        }
        Ok(m)
    };
    let mut inp = if args.iter().any(|a| a == "--d19-1") {
        match G::input_from_d19_1(c) {
            Some(i) => i,
            None => {
                eprintln!("qy_light.json 缺 D19_1_FIXTURE");
                return ExitCode::from(2);
            }
        }
    } else {
        G::GuangxiangInput { cluster: cluster.clone(), ..Default::default() }
    };
    inp.cluster = cluster;
    for (flag, slot) in [("--v", 0), ("--o", 1), ("--a", 2), ("--t", 3)] {
        match parse_obs(flag) {
            Ok(m) if !m.is_empty() => match slot {
                0 => inp.v.obs = m,
                1 => inp.o.obs = m,
                2 => inp.a.obs = m,
                _ => inp.t.obs = m,
            },
            Ok(_) => {}
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        }
    }
    if let Some(v) = flag_value(args, "--rho") {
        for kv in v.split(',') {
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
    if let Some(v) = flag_value(args, "--dcross").and_then(|v| v.parse().ok()) {
        inp.d_cross = v;
    }
    if let Some(v) = flag_value(args, "--cv").and_then(|v| v.parse().ok()) {
        inp.cv_intra = v;
    }
    if let Some(v) = flag_value(args, "--dphi").and_then(|v| v.parse().ok()) {
        inp.dphi = v;
    }
    if let Some(v) = flag_value(args, "--coverage").and_then(|v| v.parse().ok()) {
        inp.data_coverage = v;
    }
    match G::compute(&inp, c) {
        Ok(o) => {
            println!("{}", serde_json::to_string_pretty(&o).expect("json"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("guangxiang 失败: {e}");
            ExitCode::from(1)
        }
    }
}

/// 阳宅 ANRI 票面（简短版：四维表 + 硬规则 + 等级预警）
fn render_residence_md(o: &auto_env::core::residence::ResidenceOut) -> String {
    let mut s = String::new();
    s.push_str(&format!("# 阳宅 ANRI 旁路 ｜ {}（{}）\n\n", o.cluster, o.species));
    s.push_str(&format!("> 只算不判 ｜ 不进 QYD payload ｜ K_species={} ｜ 季={}\n\n", o.k_species, o.season.as_deref().unwrap_or("—")));
    s.push_str("## 四维\n\n| 维 | R | R̃ | p | w | 子簇 |\n|---|---|---|---|---|---|\n");
    for (d, x) in &o.dims {
        let sub: Vec<String> = x.sub.iter().map(|(k, v)| format!("{k}={v:.3}")).collect();
        s.push_str(&format!("| {d} | {:.4} | {:.4} | {:.4} | {:.4} | {} |\n", x.r, x.r_tilde, x.p, x.w, sub.join(" ")));
    }
    s.push_str(&format!("\nΨ={:.2} ｜ K_bal={:.4} ｜ **ANRI {:.1}（{}）** ｜ 原始 {:.1} ｜ Alert {}\n", o.psi, o.k_bal, o.anri, o.grade, o.anri_raw, o.alert));
    if !o.caps.is_empty() {
        s.push_str(&format!("\n封顶/熔断：{}\n", o.caps.join("、")));
    }
    for w in &o.warnings {
        s.push_str(&format!("- ⚠ {w}\n"));
    }
    if !o.nn_missing.is_empty() {
        s.push_str(&format!("\n◆ 未观测（按 h=0.1 计入）：{}\n", o.nn_missing.join("、")));
    }
    if !o.missing.is_empty() {
        s.push_str(&format!("\n未观测/达临界（非 ◆）：{}\n", o.missing.join("、")));
    }
    s
}

/// S4（项 A）：阳宅 ANRI 旁路（只算不判）——`add` 写静态参数；否则算一次
fn cmd_residence(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let tz = cfg.tz_offset_min.unwrap_or(480);
    let db = db_path(args, &cfg);
    let sub = args.get(1).map(|s| s.as_str()).unwrap_or("");
    if sub == "add" {
        let conn = match store::open(&db) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("打开数据库失败: {e}");
                return ExitCode::from(1);
            }
        };
        let site = flag_value(args, "--site").or_else(|| cfg.site.clone()).unwrap_or_else(|| "DF01".into());
        let site_id = site.split('/').next().unwrap_or(&site).to_string();
        let code = match flag_value(args, "--code") {
            Some(c) => c,
            None => {
                eprintln!("residence add 需要 --code（如 RSB.SP.01）");
                return ExitCode::from(2);
            }
        };
        let value: f64 = match flag_value(args, "--value").and_then(|v| v.parse().ok()) {
            Some(v) => v,
            None => {
                eprintln!("residence add 需要数字 --value");
                return ExitCode::from(2);
            }
        };
        let ts = match flag_value(args, "--ts") {
            Some(t) => t.parse::<i64>().unwrap_or(0),
            None => flag_value(args, "--day").and_then(|d| parse_ts_arg(&d, tz)).unwrap_or(0),
        };
        let r = auto_env::residence_io::static_reading(&site_id, &code, value, ts);
        match store::insert_reading(&conn, &r) {
            Ok(new) => {
                println!("{}", serde_json::json!({"added": new, "site": site_id, "code": code, "value": value, "ts": ts, "medium": "residence"}));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("residence add 失败: {e}");
                ExitCode::from(1)
            }
        }
    } else {
        let cluster = match flag_value(args, "--cluster") {
            Some(c) => c,
            None => {
                eprintln!("residence 需要 --cluster（Z1.1 马 | Z1.2 牛）");
                return ExitCode::from(2);
            }
        };
        let c = contract::residence();
        if !c.clusters.contains_key(&cluster) {
            eprintln!("未知阳宅簇: {cluster}（可用: {:?}）", c.clusters.keys().collect::<Vec<_>>());
            return ExitCode::from(2);
        }
        // 输入来源：--db（读库：静态 RS.* + 动态读数）；--param 覆盖；无 db → 仅 --param
        let site = flag_value(args, "--site").or_else(|| cfg.site.clone()).unwrap_or_else(|| "DF01".into());
        let site_id = site.split('/').next().unwrap_or(&site).to_string();
        let points: Vec<String> = match flag_value(args, "--points") {
            Some(ps) => ps.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            None => vec!["P1".to_string()],
        };
        let at = flag_value(args, "--at").and_then(|v| parse_ts_arg(&v, tz)).unwrap_or_else(|| {
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
        });
        let season = flag_value(args, "--season");
        let mut input = auto_env::core::residence::ResidenceInput::default();
        let has_db = args.iter().any(|a| a == "--db") || store::open(&db).is_ok() && (args.iter().any(|a| a == "--site"));
        if has_db {
            if let Ok(conn) = store::open(&db) {
                let b = auto_env::residence_io::build_input_from_readings(
                    &conn,
                    &site_id,
                    &points,
                    at,
                    auto_env::residence_io::ResidenceSource { season: season.clone() },
                );
                input = b.input;
            }
        }
        match auto_env::residence_io::parse_params(args) {
            Ok(p) => auto_env::residence_io::merge_params(&mut input, &p),
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        }
        if args.iter().any(|a| a == "--veto") {
            input.veto = true;
        }
        if input.season.is_none() {
            input.season = season;
        }
        let out = match auto_env::core::residence::compute_by_cluster(&input, &cluster, c) {
            Some(o) => o,
            None => {
                eprintln!("未知阳宅簇: {cluster}");
                return ExitCode::from(2);
            }
        };
        if args.iter().any(|a| a == "--md") {
            print!("{}", render_residence_md(&out));
        } else {
            println!("{}", serde_json::to_string_pretty(&out).expect("json"));
        }
        ExitCode::SUCCESS
    }
}

/// S3（项 E）：HCSI 旁路 —— 只算不判（T_db 代理 + E.4.1 UCT + w_s=1.0 占位）
/// 两种用法：① `hcsi --export FILE [--point P1]` 统计导出件 T 分布下的 HCSI；② `hcsi --db PATH --from … --to …` 窗口内逐条统计
fn cmd_hcsi(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let profile_key = flag_value(args, "--profile").or_else(|| cfg.profile.clone()).unwrap_or_else(|| "air:Z1.2".to_string());
    let profile = match contract::profile(&profile_key) {
        Some(p) => p,
        None => {
            eprintln!("未知判据档案: {profile_key}（可用: {:?}）", contract::profiles().keys().collect::<Vec<_>>());
            return ExitCode::from(2);
        }
    };
    let Some(hp) = auto_env::hcsi::params_of(profile) else {
        eprintln!("档案 {profile_key} 无 hcsi_defaults（如 water 介质）→ 不计算 HCSI（不编造）");
        return ExitCode::from(2);
    };
    let point = flag_value(args, "--point");
    let t_values: Vec<f64> = if let Some(path) = flag_value(args, "--export") {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("读取 --export 失败 {path}: {e}");
                return ExitCode::from(1);
            }
        };
        let v: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("--export JSON 非法: {e}");
                return ExitCode::from(2);
            }
        };
        v["readings"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter(|r| r["code"] == "QR.RA.01")
                    .filter(|r| point.as_deref().map_or(true, |p| r["point_id"] == p))
                    .filter_map(|r| r["value"].as_f64())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        // 从库读窗口内 QR.RA.01
        let db = db_path(args, &cfg);
        let conn = match store::open(&db) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("打开数据库失败: {e}");
                return ExitCode::from(1);
            }
        };
        let site = flag_value(args, "--site").or_else(|| cfg.site.clone()).unwrap_or_else(|| "DF01".to_string());
        let site_id = site.split('/').next().unwrap_or(&site).to_string();
        let to = flag_value(args, "--to").and_then(|v| parse_ts_arg(&v, cfg.tz_offset_min.unwrap_or(480))).or_else(|| store::watermark(&conn).ok().flatten()).unwrap_or(0);
        let from = flag_value(args, "--from").and_then(|v| parse_ts_arg(&v, cfg.tz_offset_min.unwrap_or(480))).unwrap_or(to - 7 * 86_400_000);
        let rs = store::list_readings_window(&conn, &site_id, from, to).unwrap_or_default();
        rs.iter()
            .filter(|r| r.code == "QR.RA.01")
            .filter(|r| point.as_deref().map_or(true, |p| r.point_id == p))
            .map(|r| r.value)
            .collect()
    };
    let stats = auto_env::hcsi::stats_of(&t_values, hp.t_tn, hp.w_s);
    let out = serde_json::json!({
        "format": "auto_env.hcsi/v1",
        "profile": profile_key,
        "cluster": profile.cluster,
        "species": profile.species,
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
    });
    let txt = serde_json::to_string_pretty(&out).expect("json");
    if let Some(path) = flag_value(args, "--out") {
        if let Err(e) = std::fs::write(&path, &txt) {
            eprintln!("写 --out 失败 {path}: {e}");
            return ExitCode::from(1);
        }
    }
    println!("{txt}");
    ExitCode::SUCCESS
}

/// S2（项 C）：QYD-I 接口单 —— 一次性、不判等级、不落库（H S M I L）
fn cmd_interface(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let tz: i32 = flag_value(args, "--tz")
        .or_else(|| cfg.tz_offset_min.map(|v| v.to_string()))
        .and_then(|v| v.parse().ok())
        .unwrap_or(480);
    let requester = flag_value(args, "--requester").unwrap_or_else(|| "宋术".to_string());
    let site_full = match flag_value(args, "--site").or_else(|| cfg.site.clone()) {
        Some(s) => s,
        None => {
            eprintln!("interface 需要 --site（如 VH01）");
            return ExitCode::from(2);
        }
    };
    let (site_id, site_unit) = match site_full.split_once('/') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (site_full.clone(), None),
    };
    let unit_id = flag_value(args, "--unit").or(site_unit).unwrap_or_else(|| "unit".to_string());
    let point_id = flag_value(args, "--point").unwrap_or_else(|| "P1".to_string());
    let profile = flag_value(args, "--profile").or_else(|| cfg.profile.clone()).unwrap_or_default();
    let parse_when = |flag: &str| -> Result<Option<i64>, String> {
        match flag_value(args, flag) {
            Some(v) => parse_ts_arg(&v, tz).map(Some).ok_or_else(|| format!("{flag} 非法（YYYY-MM-DD[THH:MM] 或 epoch ms）: {v}")),
            None => Ok(None),
        }
    };
    let from_ms = match parse_when("--from") {
        Ok(Some(t)) => t,
        Ok(None) => {
            eprintln!("interface 需要 --from（YYYY-MM-DD 或 epoch ms）");
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let to_ms = match parse_when("--to") {
        Ok(Some(t)) => t,
        Ok(None) => {
            eprintln!("interface 需要 --to（YYYY-MM-DD 或 epoch ms）");
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let eval_ts = match parse_when("--at") {
        Ok(Some(t)) => t,
        Ok(None) => to_ms,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let t_base = flag_value(args, "--t-base").and_then(|v| v.parse::<f64>().ok());
    let mut req = auto_env::interface_order::InterfaceRequest {
        requester,
        site_id: site_id.clone(),
        unit_id,
        point_id,
        window_from_ms: from_ms,
        window_to_ms: to_ms,
        eval_ts,
        profile,
        tz_offset_min: tz,
        t_base,
        station_point: flag_value(args, "--station-point"),
        management_unit: flag_value(args, "--management-unit").unwrap_or_else(|| "individual".to_string()),
        cluster: flag_value(args, "--cluster"),
        grade: flag_value(args, "--grade").or_else(|| cfg.grade.clone()),
        n_animals: flag_value(args, "--n-animals").and_then(|v| v.parse().ok()).or(cfg.n_animals),
        p_exp: flag_value(args, "--p-exp").and_then(|v| v.parse().ok()).or(cfg.p_exp),
        readings: Vec::new(),
    };
    // 数据来源：--readings FILE（JSON 数组/对象）> --db（窗口读库）；都没有 → 空读数（窗口日全空）
    let order = if let Some(path) = flag_value(args, "--readings") {
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(serde_json::Value::Array(a)) => {
                    req.readings = a.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
                    auto_env::interface_order::build_interface(&req)
                }
                Ok(v) => {
                    req.readings = serde_json::from_value(v).into_iter().collect();
                    auto_env::interface_order::build_interface(&req)
                }
                Err(e) => Err(format!("--readings JSON 非法: {e}")),
            },
            Err(e) => Err(format!("读取 --readings 失败 {path}: {e}")),
        }
    } else if args.iter().any(|a| a == "--db") || cfg.serve_db.is_some() {
        let db = db_path(args, &cfg);
        match store::open(&db) {
            Ok(conn) => auto_env::interface_order::build_from_db(&conn, req.clone()),
            Err(e) => Err(format!("打开数据库失败: {e}")),
        }
    } else {
        auto_env::interface_order::build_interface(&req)
    };
    let order = match order {
        Ok(o) => o,
        Err(e) => {
            eprintln!("interface 失败: {e}");
            return ExitCode::from(1);
        }
    };
    if args.iter().any(|a| a == "--md") {
        print!("{}", auto_env::interface_order::render_interface_md(&order, tz));
    } else {
        println!("{}", serde_json::to_string_pretty(&order).expect("json"));
    }
    ExitCode::SUCCESS
}

fn cmd_weather(args: &[String]) -> ExitCode {
    let sub = args.get(1).map(|s| s.as_str()).unwrap_or("");
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    match sub {
        "fetch" => {
            let site = flag_value(args, "--site").unwrap_or_else(|| "DF01".to_string());
            let site_id = site.split('/').next().unwrap_or(&site).to_string();
            let base = flag_value(args, "--base").or_else(|| cfg.weather_base.clone());
            let Some(base) = base else {
                eprintln!("weather fetch 需要 --base http://host[:port]（Open-Meteo 本地反代）或 config.toml [weather] base");
                return ExitCode::from(2);
            };
            let lat = flag_value(args, "--lat").and_then(|v| v.parse::<f64>().ok()).or(cfg.weather_lat).unwrap_or(31.23);
            let lon = flag_value(args, "--lon").and_then(|v| v.parse::<f64>().ok()).or(cfg.weather_lon).unwrap_or(121.47);
            let tz = flag_value(args, "--tz").or_else(|| cfg.weather_tz.clone()).unwrap_or_else(|| "Asia/Shanghai".to_string());
            let conn = match store::open(&db) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("打开数据库失败: {e}");
                    return ExitCode::from(1);
                }
            };
            match auto_env::weather::fetch_and_store(&conn, &site_id, &base, lat, lon, &tz, 5000) {
                Ok(n) => {
                    // --as-panel-readings：把最新气象同时写成现场读数（site=site_id, point=P1, source=model），
                    // 用于没有传感器的演示/预演（判据层用降级派生 --fallback-weather）
                    let mut extra = 0usize;
                    if args.iter().any(|a| a == "--as-panel-readings") {
                        let url = auto_env::weather::build_url(&base, lat, lon, &tz);
                        match auto_env::weather::http_get(&url, 5000).and_then(|b| auto_env::weather::parse_open_meteo(&b)) {
                            Ok((ts, items)) => {
                                for (code, val) in &items {
                                    let mut r = auto_env::ingest::Reading::sample(&site_id, "P1", &*code_to_panel(code), ts, *val, 0);
                                    r.source = "model".to_string();
                                    if let Ok(true) = store::insert_reading(&conn, &r) {
                                        extra += 1;
                                    }
                                }
                                let _ = store::advance_watermark(&conn, ts);
                            }
                            Err(e) => eprintln!("--as-panel-readings 失败: {e}"),
                        }
                    }
                    println!("{}", serde_json::to_string_pretty(&serde_json::json!({"site": site_id, "stored": n, "panel_readings": extra, "source": "model", "note": "气象参考项不进判据；加 --as-panel-readings 时同时写入 P1 读数（演示用）"})).expect("json"));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("weather fetch 失败: {e}");
                    ExitCode::from(1)
                }
            }
        }
        _ => {
            eprintln!("weather 子命令: fetch（用法见 --help）");
            ExitCode::from(2)
        }
    }
}

fn cmd_ingest_mqtt(args: &[String]) -> ExitCode {
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let broker = match flag_value(args, "--broker").or_else(|| cfg.mqtt_broker.clone()) {
        Some(b) => b,
        None => {
            eprintln!("ingest-mqtt 需要 --broker HOST:PORT");
            return ExitCode::from(2);
        }
    };
    let root = flag_value(args, "--root").or_else(|| cfg.mqtt_topic_root.clone()).unwrap_or_else(|| "qiyang".to_string());
    let count: usize = flag_value(args, "--count").and_then(|v| v.parse().ok()).unwrap_or(1);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    let mut client = match auto_env::mqtt::MqttClient::connect(&broker, "auto_env_cli", 30, std::time::Duration::from_secs(5)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("MQTT 连接失败: {e}");
            return ExitCode::from(1);
        }
    };
    let filter = format!("{root}/+/+/+");
    if let Err(e) = client.subscribe(1, &[filter.as_str()]) {
        eprintln!("MQTT 订阅失败: {e}");
        return ExitCode::from(1);
    }
    let mut got = 0usize;
    let mut inserted = 0usize;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while got < count && std::time::Instant::now() < deadline {
        match client.read_packet() {
            Ok(Some(auto_env::mqtt::Packet::Publish { topic, payload, packet_id, qos })) => {
                if qos > 0 {
                    if let Some(pid) = packet_id {
                        let _ = client.puback(pid);
                    }
                }
                match auto_env::mqtt::topic_to_reading(&topic, &root, &payload, 0, None) {
                    Ok(r) => {
                        got += 1;
                        if let Ok(true) = store::insert_reading(&conn, &r) {
                            inserted += 1;
                        }
                        let _ = store::advance_watermark(&conn, r.ts);
                    }
                    Err(e) => eprintln!("忽略消息 {topic}: {e}"),
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                let _ = client.ping();
            }
            Err(e) => {
                eprintln!("MQTT 读失败: {e}");
                break;
            }
        }
    }
    client.disconnect();
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({"received": got, "inserted": inserted, "target": count})).expect("json"));
    if got >= count { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

fn cmd_device(args: &[String]) -> ExitCode {
    let sub = args.get(1).map(|s| s.as_str()).unwrap_or("");
    let cfg = match load_cfg(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置错误: {e}");
            return ExitCode::from(2);
        }
    };
    let db = db_path(args, &cfg);
    let conn = match store::open(&db) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开数据库失败: {e}");
            return ExitCode::from(1);
        }
    };
    match sub {
        "probe" => {
            let device_id = flag_value(args, "--id").unwrap_or_else(|| "dev1".to_string());
            let protocol = flag_value(args, "--protocol").unwrap_or_else(|| "http".to_string());
            let addr = flag_value(args, "--addr").unwrap_or_default();
            let point = flag_value(args, "--point").unwrap_or_else(|| "P1".to_string());
            let Some(driver) = auto_env::device::driver_for(&protocol) else {
                eprintln!("未知协议: {protocol}（可用 http/coap/mqtt/modbus_tcp/modbus_rtu/i2c/onewire）");
                return ExitCode::from(2);
            };
            let dev = auto_env::core::device_health::DeviceEntry {
                device_id: device_id.clone(),
                protocol: protocol.clone(),
                bus_addr: Some(addr),
                model: None,
                point_id: Some(point.clone()),
            };
            let status = driver.probe(&dev, 0);
            let status_s = format!("{status:?}").to_lowercase();
            let ev = serde_json::to_string(&serde_json::json!({"point_id": point})).unwrap_or_default();
            // 状态变化才落 device_events（suspect 只留痕；fault 由 health 纯规则确认）
            if status_s != "ok" {
                let rule = if status_s == "fault" { Some("D.7.6-device-fault") } else { None };
                let _ = store::insert_device_event(&conn, &device_id, 0, &status_s, rule, &ev);
            }
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"device_id": device_id, "protocol": protocol, "status": status_s, "event_recorded": status_s != "ok"})).expect("json"));
            ExitCode::SUCCESS
        }
        "read" => {
            // 真总线读数（§7.6 / T11）：modbus_tcp / modbus_rtu / i2c(SHT31) / onewire(DS18B20)
            // 读值 → Reading（source=sensor）→ 幂等入库；--eval 时顺手跑一轮管线。
            let device_id = flag_value(args, "--id").unwrap_or_else(|| "dev1".to_string());
            let protocol = flag_value(args, "--protocol").unwrap_or_else(|| "modbus_tcp".to_string());
            let addr = flag_value(args, "--addr").unwrap_or_default();
            let model = flag_value(args, "--model");
            let site_full = flag_value(args, "--site").or_else(|| cfg.site.clone()).unwrap_or_else(|| "DF01".to_string());
            let site_id = site_full.split('/').next().unwrap_or(&site_full).to_string();
            let point = flag_value(args, "--point").unwrap_or_else(|| "P1".to_string());
            let ts = match flag_value(args, "--ts") {
                Some(v) => match v.parse::<i64>() {
                    Ok(t) => t,
                    Err(_) => {
                        eprintln!("--ts 非法（需要 UTC epoch ms）: {v}");
                        return ExitCode::from(2);
                    }
                },
                None => std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0),
            };
            let opts = auto_env::device::BusReadOptions {
                unit_id: flag_value(args, "--unit").and_then(|v| v.parse::<u8>().ok()),
                register: flag_value(args, "--register").and_then(|v| v.parse::<u16>().ok()).unwrap_or(0),
                count: flag_value(args, "--count").and_then(|v| v.parse::<u16>().ok()).unwrap_or(1),
                data_type: flag_value(args, "--datatype").unwrap_or_else(|| "u16".to_string()),
                scale: flag_value(args, "--scale").and_then(|v| v.parse::<f64>().ok()).unwrap_or(1.0),
                codes: flag_value(args, "--codes")
                    .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
                    .unwrap_or_default(),
            };
            let dev = auto_env::core::device_health::DeviceEntry {
                device_id: device_id.clone(),
                protocol: protocol.clone(),
                bus_addr: Some(addr.clone()),
                model: model.clone(),
                point_id: Some(point.clone()),
            };
            match auto_env::device::read_values(&dev, &opts) {
                Ok(vals) => {
                    let mut readings = Vec::new();
                    let mut inserted = 0usize;
                    for v in &vals {
                        let mut r = Reading::sample(&site_id, &point, &v.code, ts, v.value, 0);
                        r.source = "sensor".to_string();
                        if !v.unit.is_empty() {
                            r.unit = Some(v.unit.to_string());
                        }
                        if let Ok(true) = store::insert_reading(&conn, &r) {
                            inserted += 1;
                        }
                        let _ = store::advance_watermark(&conn, ts);
                        readings.push(serde_json::json!({"code": v.code, "value": v.value, "unit": v.unit}));
                    }
                    // 设备健康留痕（iro 读成功 → 不写事件；失败在上面的 Err 分支记 suspect）
                    let mut eval_out = serde_json::Value::Null;
                    if args.iter().any(|a| a == "--eval") {
                        match site_context_from_args(args, &cfg) {
                            Ok(ctx) => match pipeline::run_cycle(&conn, &ctx, ts) {
                                Ok(o) => {
                                    eval_out = serde_json::json!({
                                        "qyd_id": o.decision.qyd_id,
                                        "state": o.decision.state.as_str(),
                                        "level_calc": o.decision.level_calc,
                                        "level_group_issued": o.decision.level_group_issued,
                                        "s_qy": o.decision.s_qy,
                                        "inserted": o.inserted,
                                    });
                                }
                                Err(e) => eval_out = serde_json::json!({"error": e}),
                            },
                            Err(e) => {
                                eprintln!("--eval 参数错误: {e}");
                                return ExitCode::from(2);
                            }
                        }
                    }
                    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
                        "device_id": device_id,
                        "protocol": protocol,
                        "addr": addr,
                        "ts": ts,
                        "site_id": site_id,
                        "point": point,
                        "readings": readings,
                        "inserted": inserted,
                        "eval": eval_out,
                    })).expect("json"));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    // 总线读失败 → 留痕 suspect（device_events），返回非 0
                    let ev = serde_json::to_string(&serde_json::json!({"point_id": point, "error": e})).unwrap_or_default();
                    let _ = store::insert_device_event(&conn, &device_id, ts, "suspect", None, &ev);
                    eprintln!("device read 失败: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "fault" => {
            // 人工/规则确认设备 Fault（device_health 连续 N 周期确认后调用；带所挂 point_id）
            let device_id = flag_value(args, "--id").unwrap_or_else(|| "fan".to_string());
            let point = flag_value(args, "--point").unwrap_or_else(|| "P1".to_string());
            let ev = serde_json::to_string(&serde_json::json!({"point_id": point})).unwrap_or_default();
            match store::insert_device_event(&conn, &device_id, 0, "fault", Some("D.7.6-device-fault"), &ev) {
                Ok(()) => {
                    println!("{}", serde_json::to_string_pretty(&serde_json::json!({"device_id": device_id, "status": "fault", "point_id": point})).expect("json"));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("写 device_events 失败: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "list" => {
            let evs = store::list_device_events(&conn).unwrap_or_default();
            let items: Vec<serde_json::Value> = evs
                .iter()
                .map(|(id, dev, ts, st, rule, ev)| serde_json::json!({"id": id, "device_id": dev, "ts": ts, "status": st, "rule_id": rule, "evidence": ev}))
                .collect();
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"device_events": items})).expect("json"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("device 子命令: probe|read|fault|list（用法见 --help）");
            ExitCode::from(2)
        }
    }
}

// 占位：让 clippy 不抱怨未使用的辅助（演示 suggest 组装入口，供后续 web 看板调用）
#[allow(dead_code)]
fn demo_suggest(case: &contract::Case) -> String {
    let comp: Computed = decide::compute(case);
    let s = build_suggest(&comp, case, &MeasureContext::air(), "QYDEC-demo", 0, "APPROVED", "single", None);
    let _ = std::io::stdout().flush();
    serde_json::to_string_pretty(&s).unwrap_or_default()
}
