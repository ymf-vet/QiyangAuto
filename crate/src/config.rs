//! config：现场配置治理（§11）—— 内置默认 + `config.toml` 覆盖
//!
//! * 文件不存在不报错、不向导（"启动即可见"）；
//! * 只解析最小 TOML 子集：`[section]`、`key = "str" | number | true/false | ["a","b"]`、`#` 注释；
//!   未知键忽略（配置可向前兼容），语法错误报行号；
//! * 领域判据常量 / 等级表 / 措施库 / 物种 κ / 状态机定义属于数据契约，不放这里（§11）；
//! * 变更留痕走 `config_log`（v0.2 候选配置导入，见 `flywheel` 与 `web::POST /config/import`）。
//!
//! 支持键：
//! ```toml
//! [serve]
//! addr = "127.0.0.1:8787"
//! db = "auto_env.db"
//! [pipeline]
//! residence = "Z1.2"       # S4 阳宅旁路簇码（Z1.1 马 / Z1.2 牛；缺省不启用）
//! profile = "air:Z1.2"
//! site = "DF01/barn_south"
//! points = ["P1"]
//! grade = "C"
//! p_exp = 1.0
//! n_animals = 100
//! budget = 5.0
//! kappa = 1.8
//! tz = 480
//! winter = false
//! [notify]
//! webhook = "http://127.0.0.1:9000/hook"
//! [archive]
//! keep_days = 7
//! [clock]
//! limit_ms = 1000           # chrony 偏移超限阈值（0 = 不判）
//! [mqtt]
//! enabled = false
//! broker = "127.0.0.1:1883"
//! topic_root = "qiyang"
//! client_id = "auto_env"
//! keepalive_s = 30
//! [coap]
//! enabled = false
//! udp_addr = "0.0.0.0:5683"
//! [weather]
//! enabled = false
//! base = "http://127.0.0.1:8081"   # Open-Meteo 本地反代（https 需反代）
//! lat = 31.23
//! lon = 121.47
//! tz = "Asia/Shanghai"
//! interval_s = 900
//! [backup]
//! dir = "backups"          # 看板「数据库备份」卡片：快照落盘目录（None → 库同目录 backups/）
//! [solar]
//! apply = false            # S1（项 D）：节气阈值修正是否叠加（默认 false = 只算不叠加）
//! [state]
//! dir = "state"            # 状态快照目录（eval 把 HCSI 旁路写到 <dir>/hcsi.json；None → 不写）
//! ```

use std::collections::BTreeMap;

/// 从 `config.toml` 读到的覆盖项（全部 Option：None = 未覆盖，用内置默认 / CLI）
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileConfig {
    pub serve_addr: Option<String>,
    pub serve_db: Option<String>,
    pub profile: Option<String>,
    pub site: Option<String>,
    pub points: Option<Vec<String>>,
    pub grade: Option<String>,
    /// D.3.1 取低策略（"min" = payload.grade 取单据级与档案聚合级较低者；缺省回显单据级）
    pub grade_policy: Option<String>,
    pub p_exp: Option<f64>,
    pub n_animals: Option<u32>,
    pub budget: Option<f64>,
    pub kappa_s: Option<f64>,
    pub tz_offset_min: Option<i32>,
    pub winter: Option<bool>,
    pub webhook: Option<String>,
    pub archive_keep_days: Option<i64>,
    pub clock_limit_ms: Option<i64>,
    pub mqtt_enabled: Option<bool>,
    pub mqtt_broker: Option<String>,
    pub mqtt_topic_root: Option<String>,
    pub mqtt_client_id: Option<String>,
    pub mqtt_keepalive_s: Option<u16>,
    pub coap_enabled: Option<bool>,
    pub coap_udp_addr: Option<String>,
    pub weather_enabled: Option<bool>,
    pub weather_base: Option<String>,
    pub weather_lat: Option<f64>,
    pub weather_lon: Option<f64>,
    pub weather_tz: Option<String>,
    pub weather_interval_s: Option<u64>,
    /// v0.3：数据库备份目录（看板「数据库备份」卡片用；None → 库同目录 `backups/`）
    pub backup_dir: Option<String>,
    /// S1（项 D）：节气阈值修正是否叠加（`[solar] apply`；缺省 false = 只算不叠加）
    pub solar_apply: Option<bool>,
    /// S4（项 A）：阳宅旁路簇码（`[pipeline] residence` = "Z1.1" 马 / "Z1.2" 牛；缺省 None = 不算）
    pub residence: Option<String>,
    /// 状态快照目录（`[state] dir`）：eval 把 HCSI 旁路写到 `<dir>/hcsi.json`；None → 不写
    pub state_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum TomlVal {
    Str(String),
    Num(f64),
    Bool(bool),
    Arr(Vec<String>),
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in line.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
        } else if ch == '"' {
            in_str = true;
        } else if ch == '#' {
            return &line[..i];
        }
    }
    line
}

fn parse_string(v: &str, lineno: usize) -> Result<String, String> {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(o) => {
                        out.push('\\');
                        out.push(o);
                    }
                    None => return Err(format!("第 {lineno} 行：字符串转义不完整")),
                }
            } else {
                out.push(c);
            }
        }
        Ok(out)
    } else {
        Err(format!("第 {lineno} 行：需要双引号字符串，得到 {v:?}"))
    }
}

fn parse_value(v: &str, lineno: usize) -> Result<TomlVal, String> {
    let v = v.trim();
    if v.starts_with('"') {
        return Ok(TomlVal::Str(parse_string(v, lineno)?));
    }
    if v.starts_with('[') {
        if !v.ends_with(']') {
            return Err(format!("第 {lineno} 行：数组缺少 ]"));
        }
        let inner = v[1..v.len() - 1].trim();
        if inner.is_empty() {
            return Ok(TomlVal::Arr(Vec::new()));
        }
        let mut out = Vec::new();
        // 简易切分：按引号内的逗号分隔（元素仅支持字符串）
        let mut cur = String::new();
        let mut in_str = false;
        for ch in inner.chars() {
            match ch {
                '"' => {
                    in_str = !in_str;
                    cur.push(ch);
                }
                ',' if !in_str => {
                    if !cur.trim().is_empty() {
                        out.push(parse_string(&cur, lineno)?);
                    }
                    cur.clear();
                }
                _ => cur.push(ch),
            }
        }
        if in_str {
            return Err(format!("第 {lineno} 行：数组字符串未闭合"));
        }
        if !cur.trim().is_empty() {
            out.push(parse_string(&cur, lineno)?);
        }
        return Ok(TomlVal::Arr(out));
    }
    match v {
        "true" => return Ok(TomlVal::Bool(true)),
        "false" => return Ok(TomlVal::Bool(false)),
        _ => {}
    }
    let n: f64 = v.parse().map_err(|_| format!("第 {lineno} 行：无法解析值 {v:?}"))?;
    Ok(TomlVal::Num(n))
}

/// 解析 `config.toml` 文本（最小 TOML 子集）
pub fn parse_str(text: &str) -> Result<FileConfig, String> {
    let mut map: BTreeMap<(String, String), TomlVal> = BTreeMap::new();
    let mut section = String::new();
    for (idx, raw) in text.lines().enumerate() {
        let lineno = idx + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(format!("第 {lineno} 行：节头缺少 ]"));
            }
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!("第 {lineno} 行：缺少 = （{line:?}）"));
        };
        let key = k.trim().to_string();
        if key.is_empty() {
            return Err(format!("第 {lineno} 行：键为空"));
        }
        let val = parse_value(v, lineno)?;
        map.insert((section.clone(), key), val);
    }

    let mut cfg = FileConfig::default();
    for ((sec, key), val) in map {
        let full = format!("{sec}.{key}");
        let as_str = |v: &TomlVal| -> Result<String, String> {
            match v {
                TomlVal::Str(s) => Ok(s.clone()),
                _ => Err(format!("配置项 {full} 需要字符串")),
            }
        };
        let as_num = |v: &TomlVal| -> Result<f64, String> {
            match v {
                TomlVal::Num(n) => Ok(*n),
                _ => Err(format!("配置项 {full} 需要数字")),
            }
        };
        let as_bool = |v: &TomlVal| -> Result<bool, String> {
            match v {
                TomlVal::Bool(b) => Ok(*b),
                _ => Err(format!("配置项 {full} 需要 true/false")),
            }
        };
        match full.as_str() {
            "serve.addr" => cfg.serve_addr = Some(as_str(&val)?),
            "serve.db" => cfg.serve_db = Some(as_str(&val)?),
            "pipeline.profile" => cfg.profile = Some(as_str(&val)?),
            "pipeline.site" => cfg.site = Some(as_str(&val)?),
            "pipeline.points" => match val {
                TomlVal::Arr(a) => cfg.points = Some(a),
                _ => return Err("配置项 pipeline.points 需要字符串数组".into()),
            },
            "pipeline.grade" => cfg.grade = Some(as_str(&val)?),
            "pipeline.grade_policy" => cfg.grade_policy = Some(as_str(&val)?),
            "pipeline.p_exp" => cfg.p_exp = Some(as_num(&val)?),
            "pipeline.n_animals" => cfg.n_animals = Some(as_num(&val)? as u32),
            "pipeline.budget" => cfg.budget = Some(as_num(&val)?),
            "pipeline.kappa" => cfg.kappa_s = Some(as_num(&val)?),
            "pipeline.tz" => cfg.tz_offset_min = Some(as_num(&val)? as i32),
            "pipeline.winter" => cfg.winter = Some(as_bool(&val)?),
            "notify.webhook" => cfg.webhook = Some(as_str(&val)?),
            "archive.keep_days" => cfg.archive_keep_days = Some(as_num(&val)? as i64),
            "clock.limit_ms" => cfg.clock_limit_ms = Some(as_num(&val)? as i64),
            "mqtt.enabled" => cfg.mqtt_enabled = Some(as_bool(&val)?),
            "mqtt.broker" => cfg.mqtt_broker = Some(as_str(&val)?),
            "mqtt.topic_root" => cfg.mqtt_topic_root = Some(as_str(&val)?),
            "mqtt.client_id" => cfg.mqtt_client_id = Some(as_str(&val)?),
            "mqtt.keepalive_s" => cfg.mqtt_keepalive_s = Some(as_num(&val)? as u16),
            "coap.enabled" => cfg.coap_enabled = Some(as_bool(&val)?),
            "coap.udp_addr" => cfg.coap_udp_addr = Some(as_str(&val)?),
            "weather.enabled" => cfg.weather_enabled = Some(as_bool(&val)?),
            "weather.base" => cfg.weather_base = Some(as_str(&val)?),
            "weather.lat" => cfg.weather_lat = Some(as_num(&val)?),
            "weather.lon" => cfg.weather_lon = Some(as_num(&val)?),
            "weather.tz" => cfg.weather_tz = Some(as_str(&val)?),
            "weather.interval_s" => cfg.weather_interval_s = Some(as_num(&val)? as u64),
            "backup.dir" => cfg.backup_dir = Some(as_str(&val)?),
            "solar.apply" => cfg.solar_apply = Some(as_bool(&val)?),
            "pipeline.residence" => cfg.residence = Some(as_str(&val)?),
            "state.dir" => cfg.state_dir = Some(as_str(&val)?),
            _ => {} // 未知键忽略（向前兼容）
        }
    }
    Ok(cfg)
}

/// 加载配置文件；文件不存在返回默认（不报错不向导，§11）
pub fn load(path: &str) -> Result<FileConfig, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_str(&text).map_err(|e| format!("{path}: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FileConfig::default()),
        Err(e) => Err(format!("读取配置失败 {path}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal_toml_with_sections_comments_arrays() {
        let text = r#"
# 现场配置
[serve]
addr = "0.0.0.0:8787"   # 监听地址
db = "data/auto.db"

[pipeline]
profile = "air:Z1.2"
site = "DF01/barn_south"
points = ["P1", "P2"]
grade = "B"
p_exp = 0.05
n_animals = 120
budget = 4.5
tz = 480
winter = false
residence = "Z1.2"

[notify]
webhook = "http://127.0.0.1:9000/hook"

[archive]
keep_days = 14
unknown_key = "ignored"

[clock]
limit_ms = 1500

[mqtt]
enabled = true
broker = "127.0.0.1:1883"
topic_root = "qiyang"
client_id = "auto_env_node"
keepalive_s = 30

[coap]
enabled = true
udp_addr = "0.0.0.0:5683"

[weather]
enabled = true
base = "http://127.0.0.1:8081"
lat = 31.23
lon = 121.47
tz = "Asia/Shanghai"
interval_s = 900
"#;
        let c = parse_str(text).unwrap();
        assert_eq!(c.serve_addr.as_deref(), Some("0.0.0.0:8787"));
        assert_eq!(c.serve_db.as_deref(), Some("data/auto.db"));
        assert_eq!(c.profile.as_deref(), Some("air:Z1.2"));
        assert_eq!(c.points.as_deref(), Some(&["P1".to_string(), "P2".to_string()][..]));
        assert_eq!(c.grade.as_deref(), Some("B"));
        assert_eq!(c.p_exp, Some(0.05));
        assert_eq!(c.n_animals, Some(120));
        assert_eq!(c.budget, Some(4.5));
        assert_eq!(c.tz_offset_min, Some(480));
        assert_eq!(c.winter, Some(false));
        assert_eq!(c.residence.as_deref(), Some("Z1.2"));
        assert_eq!(c.webhook.as_deref(), Some("http://127.0.0.1:9000/hook"));
        assert_eq!(c.archive_keep_days, Some(14));
        assert_eq!(c.clock_limit_ms, Some(1500));
        assert_eq!(c.mqtt_enabled, Some(true));
        assert_eq!(c.mqtt_broker.as_deref(), Some("127.0.0.1:1883"));
        assert_eq!(c.mqtt_topic_root.as_deref(), Some("qiyang"));
        assert_eq!(c.mqtt_keepalive_s, Some(30));
        assert_eq!(c.coap_enabled, Some(true));
        assert_eq!(c.coap_udp_addr.as_deref(), Some("0.0.0.0:5683"));
        assert_eq!(c.weather_enabled, Some(true));
        assert_eq!(c.weather_base.as_deref(), Some("http://127.0.0.1:8081"));
        assert_eq!((c.weather_lat, c.weather_lon), (Some(31.23), Some(121.47)));
        assert_eq!(c.weather_tz.as_deref(), Some("Asia/Shanghai"));
        assert_eq!(c.weather_interval_s, Some(900));
        // S1/S4 开关键（12-21 全开）：[solar] apply 与 [pipeline] residence
        let c2 = parse_str("[solar]
apply = true
[pipeline]
residence = \"Z1.1\"
").unwrap();
        assert_eq!(c2.solar_apply, Some(true));
        assert_eq!(c2.residence.as_deref(), Some("Z1.1"));
        assert_eq!(c2.state_dir, None);
    }

    #[test]
    fn missing_file_is_default_and_malformed_reports_line() {
        let c = load("definitely_not_exists_auto_env.toml").unwrap();
        assert_eq!(c, FileConfig::default());
        let err = parse_str("[serve]\naddr = unquoted\n").unwrap_err();
        assert!(err.contains("第 2 行"), "{err}");
        let err2 = parse_str("no_equals_here\n").unwrap_err();
        assert!(err2.contains("第 1 行"), "{err2}");
    }
}
