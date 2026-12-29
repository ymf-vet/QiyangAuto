# 使用手册 · 气阳环境自动化线（auto_env）v0.2

> 面向**部署者与使用者**。安装命令、配置项、看板、API、webhook、传感器、运维都在这一份里。
> 所有 IP / 路径 / 端口均为占位示例，真实值只留在你自己的机器上。

配套文档：[README](README.md)（项目概览）· [English](USAGE.en.md)（英文补充）

---

## 1. 部署

### 1.1 五种方式

| 方式 | 适合 | 入口 |
|---|---|---|
| 源码直接跑 | 开发/验证 | `cd crate && cargo run --release -- --check` |
| 一键下载 | 有 Release 包 | `bash scripts/download.sh --version v0.2.0 --out ./dist` |
| 一键安装（源码） | 目标机有 Rust | `sudo bash scripts/install.sh --from-source ./crate` |
| 一键安装（包） | 目标机无 Rust | `sudo bash scripts/install.sh --bundle ./dist` |
| 手动 | 自定义 | 拷二进制 + 写 `config.toml` + systemd 单元 |

### 1.2 一键脚本（`scripts/`）

默认安装前缀 `/opt/auto_env`、数据目录 `/var/lib/auto_env`，可用 `--prefix` / `--data-dir` 或环境变量覆盖。

| 脚本 | 做什么 | 典型用法 |
|---|---|---|
| `download.sh` | 从 GitHub Releases 下载当前平台预编译包（自动识别 linux/darwin/windows、x86_64/aarch64） | `bash scripts/download.sh --version v0.2.0 --out ./dist` |
| `install.sh` | 安装二进制、建服务用户、生成示例配置、注册 systemd 三单元（serve / tick / backup） | `sudo bash scripts/install.sh --from-source ./crate --addr 127.0.0.1:8787` |
| `upgrade.sh` | 升级：版本检查 → 备份 DB+config → 原子替换（旧版留 `.bak-<时间戳>`）→ 重启 → 校验 | `sudo bash scripts/upgrade.sh --from-source ./crate` |
| `uninstall.sh` | 停服、删单元与二进制，**默认保留数据** | `sudo bash scripts/uninstall.sh --prefix /opt/auto_env` |
| `purge.sh` | **彻底删除**（含数据）；需 `--yes` + 手动输入 `PURGE` + 删除前打包备份 | `sudo bash scripts/purge.sh --prefix /opt/auto_env --data-dir /var/lib/auto_env --yes` |

每个脚本 `--help` 看完整选项。`purge.sh` 有路径白名单守卫，拒绝 `/`、`/var`、`/home` 等危险路径，也拒绝 prefix 与 data-dir 相同。

### 1.3 手动部署

```bash
install -d -m 0755 /opt/auto_env/bin /var/lib/auto_env/state /var/lib/auto_env/backup
install -m 0755 auto_env /opt/auto_env/bin/auto_env
# 写 /opt/auto_env/config.toml（见 §2）
# systemd 单元示例：
# [Service] ExecStart=/opt/auto_env/bin/auto_env serve --config /opt/auto_env/config.toml
```

启动后看板在 `http://<host>:8787/`，数据在 `--db` 指定的 SQLite 文件（默认取 config 的 `[serve] db`）。

---

### 1.4 预编译发行版（`dist/`，三平台）

| 平台 | 资产 | 二进制 |
|---|---|---|
| Linux x86_64 | `dist/auto_env-v0.2.0-linux-x86_64.tar.gz` | `auto_env` 2,778,704 B |
| Linux aarch64（ARM） | `dist/auto_env-v0.2.0-linux-aarch64.tar.gz` | `auto_env` 2,581,568 B |
| Windows x86_64 | `dist/auto_env-v0.2.0-windows-x86_64.zip` | `auto_env.exe` 2,503,168 B |

每个包解开即得 `auto_env`（或 `auto_env.exe`）+ `README.md` + `USAGE.md` + `LICENSE`；先 `sha256sum -c dist/SHA256SUMS` 校验；详见 `README.md` §3.1。

## 2. 配置全解（`config.toml`）

读取顺序：**CLI 选项 > config.toml > 内置默认**；文件不存在不报错。最小 TOML 子集：`[section]`、`key = "str" | 数字 | true/false | ["a","b"]`、`#` 注释；未知键忽略（向前兼容），语法错误报行号。

```toml
[serve]
addr = "127.0.0.1:8787"        # 看板监听地址；局域网可访问改 0.0.0.0:8787
db = "/var/lib/auto_env/auto_env.db"

[pipeline]
profile = "air:Z1.2"           # 判据档案
site = "DEMO/indoor_a"         # 站点码/名称，落库取 '/' 前段
points = ["P1"]                # 点位列表
grade = "C"                    # 单据自报级
grade_policy = "min"           # 判级取低（v0.2.1，D.3.1）：min=取单据级与档案聚合级较低者；缺省 case=回显单据级
p_exp = 1.0                    # 置信参数
n_animals = 100                # 群体规模
budget = 5.0                   # 措施预算上限
kappa = 1.8                    # 物种风冷系数
tz = 480                       # 时区（分钟），北京时间 480
winter = false                 # 冬季模式
residence = "Z1.2"             # 阳宅旁路簇码（Z1.1 马 / Z1.2 牛；缺省不启用）

[solar]
apply = true                   # 节气 Δτ 是否叠加到判据阈值（只算不叠=false）

[state]
dir = "/var/lib/auto_env/state"     # HCSI 旁路快照目录（<dir>/hcsi.json）

[backup]
dir = "/var/lib/auto_env/backup"    # 备份落盘目录

[clock]
limit_ms = 1000                # chrony 时钟偏移超限阈值（0=不判）

[archive]
keep_days = 7                  # 热冷分库归档保留天数

[notify]
webhook = "http://127.0.0.1:8788/"   # 推送地址（见 §5；只支持 http://）

[mqtt]
enabled = false
broker = "127.0.0.1:1883"
topic_root = "qiyang"
client_id = "auto_env"
keepalive_s = 30

[coap]
enabled = false
udp_addr = "0.0.0.0:5683"

[weather]
enabled = false
base = "http://127.0.0.1:8081"   # Open-Meteo 本地反代（https 需反代）
lat = 31.23
lon = 121.47
tz = "Asia/Shanghai"
interval_s = 900
```

**判据常量、等级表、措施库、物种 κ 等属于数据契约（`contract/*.json` 内嵌），不放在 config.toml 里**——改契约不改代码。

---

## 3. 看板怎么用

打开 `http://<host>:8787/`，卡片从上到下：

| 卡片 | 看什么 |
|---|---|
| **① 最新建议** | 当前单据的发布级、该怎么做、触发判据、D.6 措施与预计效果、判据分级明细 |
| **② 实时读数** | 现场最新数值 + 24h 趋势（自适应窗口） |
| **③ 最近决策** | 历史单据列表，点开看 payload |
| **④ 候选配置导入** | 人工闸：先回放对比，勾选确认后才导入为新配置版本 |
| **⑤ 影子指令 / 设备事件** | 只记不发的指令与设备事件 |
| **⑥ 数据库备份** | 「立即备份」/ 下载快照 |
| **⑦ 说明** | 界面口径说明 |
| **⑧ 厩舍阳宅** | 旁路卡片（默认隐藏，只读不进判级）。浏览器本地开关：`localStorage.qy_res_card = '1'` 显示 |
| **⑨ 只读旁路 · HCSI 热应激 / 光相 GPI** | 常显卡片（v0.2.1）：左 HCSI（档案 chips，`GET /api/hcsi`，缺 T_db 不编造），右光相 GPI（簇 chips，`GET /api/guangxiang?fixture=d19_1`）；折叠区给两接口原始 JSON；只算不判、不落库 |
| **▣ 站点总览** | 同库多站点时按站点折叠 |

顶栏有当前时钟/时区/NTP 徽章；`/api/time` 可取服务端时间。SSE 流在 `/events`，断线自动重连。

---

## 4. API 参考（都在 `serve` 端口上）

### 4.1 接口一览

| 方法 | 路径 | 说明 |
|---|---|---|
| `POST` | `/events` | 读数入库（JSON 数组）→ 触发判级 → 出单；serve 模式下出单时按发布级触发 webhook 推送 |
| `GET` | `/events` | SSE 实时流（首帧快照 + 增量推送） |
| `GET` | `/api/summary` | 计数、最新单据、生效配置版本 |
| `GET` | `/api/state` | 最新 payload |
| `GET` | `/api/decisions?limit=N` | 最近决策列表 |
| `GET` | `/api/readings?limit=N&site=S` | 最近读数 |
| `GET` | `/api/devices?limit=N` | 设备事件 |
| `GET` | `/api/time` | 服务端时间 |
| `GET` | `/api/ledger` | 低频台账 |
| `POST` | `/api/interface` | 生成 QYD-I 接口单 |
| `GET` | `/api/residence?cluster=Z1.2` | 阳宅 ANRI 旁路（只读） |
| `GET` | `/api/hcsi?profile=air:Z1.2&point=P1` | HCSI 旁路（只读） |
| `GET` | `/api/guangxiang?cluster=Z2.1&fixture=d19_1` | 光相 GPI（只读） |
| `GET` | `/api/backup` | 备份列表/状态 |
| `POST` | `/api/backup` | 立即在线备份 |
| `GET` | `/api/backup/download` | 下载备份快照 |
| `GET` | `/config` | 看当前生效配置 |
| `POST` | `/config/import` | 导入候选配置（人工闸） |

### 4.2 `POST /events` 读数格式

```json
[
  {"reading_id":"DEMO|P1|QR.RA.01|1797839100000|0","ts":1797839100000,
   "site_id":"DEMO","unit_id":"indoor_a","point_id":"P1","medium":"air",
   "code":"QR.RA.01","value":12.0,"unit":"C","source":"sensor","clock_epoch":0}
]
```

返回 `accepted` / `inserted` / `decision`。`reading_id` 是幂等键（重复不重复入库）。

---

## 5. webhook 推送怎么设置

**三步：**

1. 在 `config.toml` 写 `[notify] webhook = "http://..."`（或 CLI `eval --webhook URL`）。
2. 触发规则（`channel_for`）：发布级 **0/1 不推**；**2 → `dashboard` 通道**；**3/4 → `phone` 通道**。
3. `serve` 的 `POST /events` 出单时推送；`tick` 的 eval 不带 `--webhook` 所以不定时推。没配 webhook = dry-run 只记不发。

**推送体**：`{"channel":"dashboard|phone","suggest":{…}}`（`suggest` 为措施建议结构）。

**https / 企业微信**：不引 TLS 依赖，`https://` 直连会报错。做法是在本机跑一个 http→https 反代（stdlib Python 脚本即可），webhook 指向 `http://127.0.0.1:8788/`；要发企微群机器人，让反代把 body 转成 `{"msgtype":"text","text":{"content":"..."}}`，上游地址放环境变量/600 权限文件，不进命令行和日志。日志对 `key=` 打码。

---

## 6. 传感器怎么接

### 6.1 总线驱动（`auto_env device`）

| 协议 | 地址写法 | 适用设备 |
|---|---|---|
| `modbus_tcp` | `host:port` 或 `host:port@unit`（缺省从站 1） | 网络 PLC / 网关 |
| `modbus_rtu` | `/dev/ttyUSB0`（或 `COM3`）或 `port@unit` | RS485 传感器 / 变频器 |
| `i2c` | `/dev/i2c-1@0x44`（缺省 0x44 = SHT31） | SHT31 温湿度 |
| `onewire` | `/sys/bus/w1/devices/28-xxxx/w1_slave` 或其目录 | DS18B20 温度 |
| `http` / `mqtt` / `coap` | 常规地址 | 只做连通性探测 |

### 6.2 常用命令

```bash
# 探测连通性（物理层）
auto_env device probe --protocol modbus_tcp --addr 192.168.10.20:502
auto_env device probe --protocol i2c --addr /dev/i2c-1@0x44

# 读数入库（source=sensor；--eval 时顺手跑一轮判级）
auto_env device read --id dev1 --protocol i2c --addr /dev/i2c-1@0x44 \
  --codes QR.RA.01,QR.RA.02 --site DEMO/indoor_a --point P1 --eval
auto_env device read --id dev2 --protocol onewire \
  --addr /sys/bus/w1/devices/28-xxxx/w1_slave --codes QR.RA.01
auto_env device read --id dev3 --protocol modbus_rtu --addr /dev/ttyUSB0 \
  --register 0 --count 2 --scale 0.1 --codes QR.RD.01,QE.EC.01

# 记设备故障（该点位不评、通风措施被过滤）
auto_env device fault --id dev1 --point P1
# 查设备事件
auto_env device list --db /var/lib/auto_env/auto_env.db
```

### 6.3 不走总线也能接

- **HTTP**：`POST /events`（§4.2 格式）
- **CoAP**：`[coap] enabled=true`，UDP `5683` 发 `POST /events`（同 JSON 管线）
- **MQTT**：`[mqtt] enabled=true`，主题 `qiyang/{site}/{point}/{code}`，消息 `{"value":12.5,"ts":1797750000000}`
- **天气**：`[weather] enabled=true` + `auto_env weather fetch ...`（Open-Meteo 参考项，`source=model`，不进判据）

### 6.4 现场前提（Linux）

- SHT31：给 i2c 设备节点权限（udev 规则或 i2c 组）。
- DS18B20：开 w1 overlay，确认 `/sys/bus/w1/devices/` 下出现 `28-*`。
- RS485：USB 转 485 适配器 + 串口权限（或加入 dialout 组）。
- `modbus_tcp` / `modbus_rtu` 在 Windows 也能跑；`i2c` / `onewire` 走 Linux sysfs。

---

## 7. 运维

### 7.1 备份与恢复

- **在线备份**：`auto_env --backup --db DB --to /path/out.db`（一致单文件快照，自带 `integrity_check`）；看板 ⑥ 卡片也可「立即备份」；`[backup] dir` 决定落盘目录。
- **恢复**（文件级）：停服务 → `cp /path/out.db DB` → 启动 → `auto_env upgrade --db DB` 校验版本一致。恢复前先备份当前库。
- **归档**：`auto_env --archive --db DB --before TS` 或 `--keep-days N`（热冷分库，三项校验全等才删明细）。

### 7.2 升级

```bash
# 代码层接口（只读检查）
auto_env upgrade --db /var/lib/auto_env/auto_env.db
# 一键升级（检查→备份→替换→重启→校验）
sudo bash scripts/upgrade.sh --from-source ./crate
```

`upgrade` 当前是同版本 no-op；schema 高于二进制目标会明确拒绝降级。配置版本走 append-only `config_log`，旧版本永久保留。

### 7.3 卸载 / 删除

- `uninstall.sh`：停服删单元删二进制，**数据保留**（可重装接着用）。
- `purge.sh`：彻底删除，需 `--yes` + 输入 `PURGE`，删前自动打包备份，路径白名单守卫。

### 7.4 故障排查

| 现象 | 先查 |
|---|---|
| 看板打不开 | `systemctl status auto_env`；端口是否被占；`addr` 是否绑了 127.0.0.1（局域网访问改 `0.0.0.0`） |
| 没有新决策 | tick 是否在跑（15min）；`run.log` 的 `eval_rc`；是否有数据（缺测不出正常结论是设计） |
| webhook 没收到 | 发布级是否 ≥2；webhook 是否 http://；反代是否通（`/healthz`）；日志 |
| 传感器读不到 | `device probe` 先探连通；`device list` 看是否被记 fault；权限/overlay/波特率 |
| 版本号或配置不对 | `auto_env --version`；`config show --db DB`；`upgrade --db DB` |

---

## 8. 常见问题（FAQ）

**Q：没配任何东西，直接 `serve` 能跑吗？**
能。不读 config.toml 就用内置默认，起在 `127.0.0.1:8787`、库在 `auto_env.db`。

**Q：缺测为什么显示 missing 而不是正常？**
这是设计：缺测不出正常结论，缺失限制象还会上调发布级。想看完整判据需要补齐数据或用 `--fallback-weather` 降级派生。

**Q：阳宅 / 光相 / HCSI 为什么不进判级？**
旁路只读，只展示不参与发布级——这是契约规定的边界。

**Q：能改阈值/判据吗？**
改 `crate/contract/*.json`（改契约不改代码），或走飞轮候选配置 + 人工导入闸。前者需要重编二进制（契约内嵌），后者 append-only 留痕。

**Q：Windows 能跑吗？**
能跑 CLI 与 serve；`i2c` / `onewire` 驱动依赖 Linux sysfs。

**Q：许可义务？**
AGPL-3.0-only：修改后通过网络向用户提供服务，须向这些用户提供对应源码。详见 [README §6](README.md#6-协议)。
