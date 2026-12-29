# auto_env_rs · 气阳环境自动化线 v0.2

引擎 `v3.2-qy`，契约 `QY-PC-1.1`，AGPL-3.0-only 许可。单二进制（LTO+z+strip，≤3 MB），内嵌契约，SQLite 落库，无运行时依赖。

## 快速开始

```bash
cargo test --offline                # 177 单测 + 7 集成回归（含 7 单基准、T5 字节级确定性、看板 ⑨ 卡断言）
cargo run --release -- --check      # CI 关卡：161 项通过 + 3 项显式 skipped
cargo run --release -- eval --profile air:Z1.2 --site DEMO/indoor_a --points P1 --fallback-weather
                                    # v0.2.1 可加 --grade-policy min|case（min=payload.grade 取单据级与档案聚合级较低者；缺省 case 不变）
cargo run --release -- serve --addr 127.0.0.1:8787
                                    # 看板含「⑨ 只读旁路 · HCSI 热应激 / 光相 GPI」常显卡片（/api/hcsi + /api/guangxiang，只算不判）
```

详细 CLI 见 `cargo run -- --help`。配置格式见 `src/config.rs` 顶部文档（示例值均为占位）。

## 模块与完成度

| 层 | 模块 | 职责 |
|---|---|---|
| 理论 | `core/theory.rs` | 露点/风冷/M-HSI 合成、归一化 `r`、四级分级、健康度、`S_QY`、发布级、贝叶斯先验、非离子氨、复测判据 |
| 派生 | `core/derive.rs` | `derive_mhsi` / `derive_nh3n` / `derive_hcsi`、窗口对齐、节气换算 |
| 决策 | `core/decide.rs` `core/suggest.rs` `core/trend.rs` | 逐点取最坏 r、主判据、四象分组；贪心措施规划（gain/cost、预算、副作用过滤）；趋势外推 |
| 旁路 | `core/residence.rs` `core/guangxiang.rs` `hcsi.rs` | 阳宅 ANRI、光相 GPI、HCSI 定义式（只读，不进判级） |
| 标定 | `flywheel.rs` `effect_check.rs` | QM 归因最小二乘、scale 截断、回放 MAE、指令-效果三态核验 |
| 工程 | `store/` `ingest/` `web/` `notify/` `state/` `render/` | SQLite 幂等落库、多源收数、SSE 看板、webhook、状态机、票面渲染 |
| 升级 | `upgrade.rs` | 版本升级接口（预留框架）：版本采集 + 迁移注册表 + `plan`/`apply`；当前 no-op，拒绝降级 |

## 验收对照（T1–T11）

| 验收 | 状态 | 要点 |
|---|---|---|
| T1 7 单回归 | ✅ | 14 份基准全过 |
| T2 判据不变量 | ✅ | 单测 + `--check` |
| T3 幂等 + 时钟回拨 | ✅ | 幂等落库 + epoch++ + clock_events 留痕 |
| T4 乱序 / 水位线 | ✅ | late 留痕、水位线单调 |
| T5 确定性 | ✅ | 同输入 payload/票面字节级一致 |
| T6 新鲜度 / 置信闸门 | ✅（标注） | 三档新鲜度、缺测不出正常结论；部分先验仍演示级 |
| T7 状态机闭环 | ✅ | 三态迁移、降级、ESCALATED |
| T8 反馈飞轮 | ✅（标注） | 拟合/回放/导入；候选未确认不生效 |
| T9 单二进制 | ✅ | ≤3 MB |
| T10 端到端 | ✅ | POST /events → 判级 → 落库 → 看板 |
| T11 设备监测 | ✅（标注） | driver 注册与探测；真机总线硬件待接 |

标注项为设计内如实降级或现场依赖，非缺陷。

## 契约

`contract/` 内 8 份 JSON 为内嵌契约；`../原材料/数据契约/` 保留两份同源副本并有测试守护一致性。所有阈值、σ、κ_s、效应系数、规则表均在此，改契约不改代码。

## 已知边界

- 部分契约参数为演示先验（◇D）；`air:Z1.2` 五对象已按本场数据标定至 C/①（QY-PC-1.1），其余档仍演示。
- `T_eq` / `T_wb` 原文未给公式，代码不臆造；HCSI 缺参数时按定义式旁路。
- 输出 `expected` 只反映线性先验，非现场验证效果。
