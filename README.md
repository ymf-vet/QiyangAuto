# 气阳环境自动化线（auto_env）v0.2

**Related projects**: [DT-PT-XM / Yushi](https://github.com/ymf-vet/DT-PT-XM) (pet-care app) · [Xu-Qiyang-Guangxiang](https://github.com/ymf-vet/Xu-Qiyang-Guangxiang) (plant decision engine)


> 一个可审计、可复算、可离线自持的环境判定与决策内核。不是"温湿度超阈值告警"，而是把判据归一化、给出措施与预计效果、并用复测结果核验自身准确性的闭环系统。

- **引擎**：Rust（edition 2021），单二进制，内嵌契约 JSON，SQLite 落库
- **版本**：v0.2.1 · engine `v3.2-qy` · 契约 `QY-PC-1.1`
- **许可**：GNU AGPL v3.0-only（见 [LICENSE](LICENSE)）
- **文档**：[使用手册](USAGE.md) · [English](README.en.md)（英文补充）
- **上位理论**：喻马分（Yu Ma Fen）体系《喻马分气阳》的工程自动化线（见下节）

---

## 与喻马分（Yu Ma Fen）体系的关系

- **上位理论**：本线是**喻马分（Yu Ma Fen）**知识体系第一维度（Φ₁·生理病理维度）分册 **《喻马分气阳》**（06-气阳，Yu-Ma-Fen-Qi-Yang，YMFQY）的工程实现。喻马分气阳把气象阳墨模型（MMM）的风、雨、雷、电四象从宏观天气降尺度到动物周身的微气候连续场，是体系内为宋术、指南等时空分析提供环境输入前提的**物理环境接口层**。本仓库的 M-HSI、归一化 `r`、四级分级、发布级、措施效应与飞轮标定、票面与常量层（`crate/contract/qy_*.json`）均取自该册原文（下文统称"原文"）的对应章节（如 D.4/D.5/D.8/D.9/D.12/D.13–D.26 与附录 B）；票面头部保留「《喻马分气阳》D.12 票面」标注。
- **在本项目里的边界**：本线只做气阳一册的**环境判定自动化**——把气阳单（QYD）的判据、等级、措施与复测口径跑成常驻、离线自持的引擎；**只分析环境，不诊断动物、不处方、不作用于动物**。体系内的动物诊断与处置（宋术、指南、药疗、针灸、华术等分册）不在本线范围内。
- **旁路展示的其他分册指标**：`阳宅 ANRI`（《喻马分阳宅》，10-阳宅，Φ₃）、`光相 GPI`（《喻马分光相》，01-光相，Φ₃）与 `HCSI` 定义式来自体系其他分册，本线仅旁路只读计算展示、不参与判级；原文未给公式处（如 `T_eq`/`T_wb`）不臆造。
- **原文第一性**：原文是唯一权威，本仓库只是工程实现及其数据契约副本；如有出入，以原文为准。**喻马分体系原文（含《喻马分气阳》及各分册）不包含在本仓库内**，本仓库只发布代码、测试基准与脱敏实测数据（见 §7）。
- **诚实边界**：契约中部分参数仍是演示先验（◇D），未做机构本地标定（原文配治口径下 A 级配置由使用机构授予），本线不宣称达到 A 级或生产标定。

---

## v0.2.1 变更（2026-12-29）

- **判级取低开关 `grade_policy`（D.3.1 双轨收口）**：CLI `--grade-policy min|case` / 配置 `pipeline.grade_policy`。`min` = payload.grade 取单据自报级与档案聚合级（档案全部对象中最低级）较低者；缺省 `case` 与 v0.2.0 行为完全一致（7 单基准不变）。开启会进 SiteContext 序列化 → `decision_id`/输入指纹随策略变化（与 `solar_apply` 同理，历史单不回填）。
- **看板新增常显卡片「⑨ 只读旁路 · HCSI 热应激 / 光相 GPI」**：左栏 HCSI（档案 chips，调 `GET /api/hcsi`：当前 HCSI + 7 天窗口统计 + 旁路点表，缺 T_db 不编造）；右栏光相 GPI（簇 chips，调 `GET /api/guangxiang?fixture=d19_1`：GPI/等级/degraded + 四相 V/O/A/T 表）；折叠区给两接口原始 JSON。只算不判、不落库、不进判级。测试断言 +11（`cargo test` 177 单测 + 7 集成回归全过，`--check` 161/161 不变）。
- **新增 `screenshots/`**：10 张看板运行截图（总览/最新建议/专业视图/实时读数/站点与决策/payload/影子指令与备份/阳宅旁路/外部流 EXT 读数/HCSI·光相旁路）。

| 截图 | 内容 |
|---|---|
| `01_看板总览_第一屏.png` | 顶栏 + 六卡关键数字 + 24h 趋势 |
| `02_最新建议_四象与动作.png` | 四象仪表卡与"该怎么做"动作卡 |
| `03_专业视图_判据与措施.png` | 判据代码 · r · 分级 · 原始字段（折叠区展开） |
| `04_实时读数_现场.png` | 现场读数表 + 走势（现场实测 vs 气象参考） |
| `05_站点总览与最近决策.png` | 多站点折叠 + 决策列表 |
| `06_决策payload与飞轮候选导入.png` | payload 明细 + 候选配置人工闸 |
| `07_影子指令与数据库备份.png` | 只记不发的事件 + 在线备份 |
| `08_厩舍阳宅旁路与说明.png` | ANRI 旁路卡 + 界面口径说明 |
| `09_外部流EXT读数.png` | 外部真实点位流（EXT01/EXT03）读数筛选 |
| `10_HCSI与光相旁路.png` | ⑨ 只读旁路卡（HCSI / 光相 GPI） |

---

## 1. 它做什么

1. **判据归一化**：所有指标（上下限 / 双侧区间）化为统一的偏离度 `r`，映射到四级（○正常 / ◐关注 / ▲警戒 / ■处置），危急单独打标。
2. **M-HSI 微气候精化**：`M-HSI = t_eq + 0.36·T_dp + 41.2 − κ_s·v^0.6 − ΔT_shade`，露点用 Magnus 公式，风冷按物种系数折算，遮阴单独扣除——不是简单 THI 查表。
3. **计算级 vs 发布级**：缺测限制象上调、趋势预升，发布级保守封顶，避免"算出来就发"。
4. **措施规划**：按"单位成本降低的正 r"贪心选措施（15 种，带副作用过滤与预算约束），给出"做完预计 r 降到多少"。
5. **闭环核验与飞轮**：预测 vs 复测判「达到/部分/未达」；历史"措施→实测变化"拟合效应缩放，回放 MAE 严格下降才允许导入新配置（append-only 版本）。
6. **旁路只读展示**：阳宅 ANRI、光相 GPI、HCSI 定义式——只算不判。

> 诚实说明：部分契约参数是演示先验（◇D），`T_eq`/`T_wb` 原文无公式不臆造，HCSI 缺参数时按定义式旁路。详见 `crate/README.md` 与各模块源码注释。

---

## 2. 目录结构

```
.
├── crate/                 # Rust 主 crate（src/ + contract/ + tests/ + Cargo.toml）
│   ├── src/               # 判据、派生、决策、措施、旁路、web、store、ingest…
│   ├── contract/          # 内嵌契约 JSON（8 份）
│   └── tests/regression.rs# T1 回归（7 单 + 14 基准）
├── 原材料/                 # 测试基准（仅数据，无敏感信息）
│   ├── 回归基准/           # 14 份 payload/票面基准
│   └── 数据契约/           # qy_cases.json / qy_config.json（与 crate/contract 同源）
├── testdata/              # 线上实测数据集（测试案例：SQLite 快照 + JSON 导出）
├── screenshots/           # 看板运行截图 10 张（见上方 v0.2.1 变更）
├── dist/                  # 预编译发行版（Linux x86_64 / Linux aarch64 / Windows x86_64 + SHA256SUMS）
├── scripts/               # 一键脚本（下载 / 安装 / 升级 / 卸载 / 清除）
├── USAGE.md               # 使用手册（中文主）
├── USAGE.en.md            # 英文手册（补充）
├── LICENSE                # AGPL-3.0-only
├── README.md              # 本文件（中文主文档）
├── README.en.md           # 英文概览（补充）
└── .gitignore
```

---

## 3. 快速开始

```bash
cd crate
cargo test --offline          # 单测 + 集成回归
cargo run --release -- --check    # 契约基准 CI 关卡（JSON，非 0 即不过）
cargo run --release -- eval --profile air:Z1.2 --site DEMO/indoor_a --points P1 --fallback-weather
cargo run --release -- serve --addr 127.0.0.1:8787
```

全套 CLI 子命令见 `cargo run -- --help`。需要 Rust 1.70+（edition 2021），依赖仅 serde / serde_json / indexmap / rusqlite（bundled SQLite，无需系统库）。

### 3.1 预编译版本（三平台）

`dist/` 下是同一 crate 源码（`v0.2.0`，engine `v3.2-qy`，契约 `QY-PC-1.1`，含 `upgrade` 升级接口）为三个平台构建的发行包；每包含 `auto_env`（Windows 为 `auto_env.exe`）+ `README.md` + `USAGE.md` + `LICENSE`，校验和见 `dist/SHA256SUMS`。

| 平台 | 资产 | 二进制 | 验证 |
|---|---|---|---|
| Linux x86_64 | `dist/auto_env-v0.2.0-linux-x86_64.tar.gz` | `auto_env` 2,778,704 B | `cargo test` 176+7；`--check` 161/161 |
| Linux aarch64（ARM） | `dist/auto_env-v0.2.0-linux-aarch64.tar.gz` | `auto_env` 2,581,568 B | `--check` 161/161（真机 aarch64） |
| Windows x86_64 | `dist/auto_env-v0.2.0-windows-x86_64.zip` | `auto_env.exe` 2,503,168 B | `cargo test` 176+7；`--check` 161/161 |

```bash
sha256sum -c dist/SHA256SUMS                        # 校验（Windows 用 certutil -hashfile / Get-FileHash）
tar -xzf dist/auto_env-v0.2.0-linux-x86_64.tar.gz   # 解压即得 auto_env；Windows 解压 zip
./auto_env --version && ./auto_env --check          # auto_env 0.2.0 (engine v3.2-qy)；161/161
sudo bash scripts/install.sh --bundle ./dist --prefix /opt/auto_env   # 安装（Linux/systemd）
bash scripts/download.sh --version v0.2.0 --out ./dist                # 或按平台下载（GitHub Release）
```

- **发布**：GitHub Release tag 用 `v0.2.0`，把 `dist/` 三个资产 + `SHA256SUMS` 作为 release assets 上传；资产名与 `scripts/download.sh` 约定一致（`auto_env-<version>-<platform>-<arch>.tar.gz|zip`）。
- **构建**：Windows 版本机 MSVC（Rust 1.100.1）；Linux x86_64 原生构建；Linux aarch64 交叉编译（`aarch64-linux-gnu-gcc` 12.1.1 + sysroot）。同源码同提交，`profile.release` 为 `opt-level="z" + lto + strip + panic=abort`，三平台二进制均 ≤ 3 MB（T9）。

**配置**：`serve` 支持 `--config <file>`，格式见 `crate/src/config.rs` 顶部文档。示例（均为占位值）：

```toml
[serve]
addr = "127.0.0.1:8787"
db = "/path/to/auto_env.db"
[pipeline]
profile = "air:Z1.2"
site = "DEMO/indoor_a"
points = ["P1"]
tz = 480
[solar]
apply = true
[coap]
enabled = false
udp_addr = "127.0.0.1:5683"
# [mqtt] / [weather] / [notify] 等可选，详见源码文档
```

> **安全提示**：本仓库所有 IP / 端口 / 主机名均为示例或占位值。生产环境的真实网段、密钥、个人路径不入库——这是防泄露哨兵：一旦真实值出现在公开文件里，一眼可辨。

---

## 4. 一键脚本

脚本位于 `scripts/`，默认安装前缀 `/opt/auto_env`、数据目录 `/var/lib/auto_env`，均可用环境变量或参数覆盖。所有路径为占位值，不含真实部署信息。

| 脚本 | 用途 | 用法 |
|---|---|---|
| `scripts/download.sh` | 下载当前平台的预编译发布包 | `bash scripts/download.sh --version v0.2.0 --out ./dist` |
| `scripts/install.sh` | 从源码构建或安装下载包，注册 systemd 单元 | `sudo bash scripts/install.sh --from-source ./crate --prefix /opt/auto_env` |
| `scripts/upgrade.sh` | 一键升级：版本检查 → 备份 → 替换二进制 → 重启 → 校验，**保留数据** | `sudo bash scripts/upgrade.sh --from-source ./crate --prefix /opt/auto_env` |
| `scripts/uninstall.sh` | 停止并移除服务与二进制，**默认保留数据** | `sudo bash scripts/uninstall.sh --prefix /opt/auto_env` |
| `scripts/purge.sh` | 删除全部内容（含数据），需二次确认并先备份 | `sudo bash scripts/purge.sh --prefix /opt/auto_env --yes` |

`purge.sh` 是破坏性操作：需 `--yes` 且额外手动输入确认，删除前先打包备份，且只操作配置前缀/数据目录内的路径。每个脚本 `--help` 查看完整选项。

### 4.1 版本升级接口（预留）

代码层：`src/upgrade.rs` 提供统一的版本采集 + 迁移注册表 + 检查/执行接口（`upgrade` CLI 子命令）。当前版本无需迁移，命令明确返回 `up_to_date`；遇到更高 schema 版本会拒绝降级，不静默处理。将来加迁移只需往注册表加一项，调用方不变。

```bash
cargo run --release -- upgrade --db /path/to/auto_env.db           # 只读检查版本与可用迁移
cargo run --release -- upgrade --db /path/to/auto_env.db --apply   # 执行迁移（当前 no-op）
```

`upgrade.sh` 在替换二进制前会调用新二进制的 `upgrade --db` 做只读检查，把代码层接口接入了一键升级流程。

---

## 5. 测试与验收

- `cargo test`：176 单测 + 7 集成回归
- `--check`：161 项契约基准（7 单判定、判据不变量、确定性、幂等…）
- T1–T11 验收对照见 `crate/README.md` §验收对照

基准数据放在 `原材料/`，测试按相对路径 `../原材料/` 读取，**不要把 `crate/` 移出本仓库根目录**。

### 5.1 实测数据集（`testdata/`）

`testdata/` 是线上服务器实例（站点 `NJ01/barn_a`，点位 `P1`，档案 `air:Z1.2`，15 分钟一轮）自 2026-12-15 05:00 至 2026-12-21 18:00（+08）累计采集的实测快照。所有数值均为 **Open-Meteo 模型源（`source=model`）** 经 `fetch_om.sh` 折算后的读数，不含真实传感器数据；无敏感信息（无 IP、无路径、无密钥、无经纬度）。

| 文件 | 大小 | 内容 |
|---|---|---|
| `nj01_20261215_20261221.db` | 1,523,712 B | SQLite 在线备份快照（`--backup` 产出的单文件一致快照，schema v1） |
| `nj01_20261215_20261221.export.json` | 1,739,950 B | `auto_env --export` 全量导出（readings / decisions / device_events / limit_freq…；`db` 字段已改为相对占位路径） |

**统计（快照时刻 2026-12-21 18:00）**

| 表 | 行数 | 说明 |
|---|---|---|
| readings | **3888** | 486 个时刻 × 8 指标；ts 范围 `1797282000000`–`1797847200000`（+08 12-15 05:00 → 12-21 18:00，15 min 轮询，含间断） |
| decisions | **486** | 每轮 1 条；均为 `DRAFT`、计算级 0、前缀 `M`（`data_freshness=missing`，model 源缺气体等限制象 → 缺测不出正常结论） |
| device_events | **706** | 影子指令 / 设备事件（只记不发） |
| limit_freq | **38** | `NJ01` 各日 M_HSI / cold / RH / wind / RL 限制频次 |
| lateness / clock_events / config_log / cold_agg | 0 | — |
| meta | 2 | `schema_version=1`，`watermark_ts=1797847200000` |

8 个指标（每个 486 条）：`QR.RA.01`(℃)、`QR.RA.02`(%)、`QW.WC.01`(m/s)、`QE.EC.01`(W/m²)、`WX.RAD`(W/m²)、`WX.RH`(%)、`WX.T2M`(℃)、`WX.WSPD`(km/h)。范围：T −2.8–6.1 ℃、RH 45–96 %、风速 0.25–3.361 m/s、辐射 0–585 W/m²。

```bash
# 1) 浏览导出（只读）
auto_env --export --db testdata/nj01_20261215_20261221.db
# 2) 版本接口检查（只读）
auto_env upgrade --db testdata/nj01_20261215_20261221.db
# 3) 复算一轮（会写库，先拷贝副本）
cp testdata/nj01_20261215_20261221.db /tmp/nj01.db
auto_env eval --db /tmp/nj01.db --profile air:Z1.2 --site NJ01/barn_a --points P1 \
  --fallback-weather --solar-apply true --residence Z1.2
```

**参考断言**（本快照在 2026-12-21 18:00 水位线上、用发布版二进制复算）：新单据 `QYD-W-NJ01-20261221-1800-001-v1`，`APPROVED`，计算级 2 / 发布级 2；`data_freshness=missing`，节气叠加 `cold_tau_offset +1.5`，阳宅旁路 ANRI ≈ 17.81；两份相同副本各跑一次 `eval` 输出 JSON 字节级一致（确定性）；同一副本第二次 `eval` 不再插入（`decision.inserted=false`，幂等）。

**说明**：库内 486 条历史决策由服务器当时运行的旧版二进制写入（全部 `DRAFT` / level 0 / 前缀 `M`），用发布版复算会得到上面的 `QYD-W-…`（APPROVED 2/2），可作为「升级前后对比」样例；数据覆盖冬季约 6.5 天、单站点、模型源，不含 `NH3` 等气体读数，用作回归/演示/验收测试数据，不作为现场标定依据；数据集会随服务器运行继续增长，更新快照时重新 `--backup` + `--export` 并更新本表统计即可。

---

## 6. 协议

本项目采用 **GNU Affero General Public License v3.0 only**，见 [LICENSE](LICENSE)。

版权所有 (C) 2026 Mark-ymf。

### 为什么是 AGPL 而不是 MIT

- **判据依赖上游理论**：M-HSI、归一化 `r`、发布级、措施效应、飞轮标定是一条从上游理论推导出来的完整逻辑链。MIT 允许任何人私改并闭源，等于把这条链拆散零售——改了刻度还挂着原名，使用者无从分辨，理论的可审计性与解释力就被破坏了。AGPL 要求衍生作品继续开源，即"你改了也得摊开推导过程"，链条才不断。
- **专业专用工具，不是通用框架**：它携带特定理论假设，判据与阈值不是可随意替换的配置项。这不是供人自由拼装的软件，而是按既定理论出具结论的仪器——刻度不能随便动。
- **网络服务条款**：AGPLv3 第 13 条把"通过网络向用户提供服务"视同分发，必须向用户提供对应源码。若你的使用场景不接受此约束，请勿使用本代码。

### 关于"谁能改代码"

AGPL 约束的是**不能闭源私改**，不是**谁能改代码**——源码公开后任何人都可以修改。要保证"只有核心人员改动主干"，靠的是仓库写权限、贡献者协议（CLA）与名称/商标保护，三者与 AGPL 配合才完整。开源不等于放弃维护权。

---

## 7. 发布范围

本仓库只发布可运行代码、测试基准与脱敏后的实测数据集测试案例（`testdata/`）。设计稿、契约原文、实测运行记录、含真实配置的部署脚本、第三方原文材料不随代码公开发布。
