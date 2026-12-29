# Qiyang Auto Environment Line (`auto_env`) v0.2

> An auditable, reproducible, offline-capable environment assessment and decision engine. This is not a "temperature-over-threshold alarm" — it normalizes criteria, plans measures with predicted effects, and verifies its own accuracy against re-measurements in a closed loop.

[中文主文档](README.md) · [User manual](USAGE.en.md) · [License: AGPL-3.0-only](LICENSE)

- **Engine**: Rust (edition 2021), single binary, embedded contracts, SQLite storage
- **Version**: v0.2.1 · engine `v3.2-qy` · contract `QY-PC-1.1`
- **License**: **GNU Affero General Public License v3.0 only** (see [LICENSE](LICENSE))
- **Upstream theory**: the engineering automation line of *Yu Ma Fen Qi Yang* (《喻马分气阳》), a volume of the Yu Ma Fen (喻马分) knowledge system — see the next section

---

## Relationship to the Yu Ma Fen system

- **Upstream theory**: this line is an engineering implementation of ***Yu Ma Fen Qi Yang*** (《喻马分气阳》, 06-Qiyang, YMFQY), the first-dimension (Φ₁, physiological-pathological) volume of the **Yu Ma Fen (喻马分)** knowledge system. Yu Ma Fen Qi Yang lowers the four phenomena (wind / rain / thunder / lightning) of the Meteorological Yang-Mo Model (MMM) from macro weather to the microclimate field around the animal; within the system it is the **physical-environment interface layer** that supplies the environmental input presupposed by Songshu (time-series analysis) and Zhinan (spatial perception). This repository's M-HSI, normalized `r`, four levels, published level, measure effects, flywheel calibration, ticket layout and constant layer (`crate/contract/qy_*.json`) are taken from the corresponding sections of the original volume (cited throughout as "the source material"; e.g. D.4/D.5/D.8/D.9/D.12/D.13–D.26 and Appendix B); ticket headers keep the "《喻马分气阳》D.12 票面" mark.
- **Scope here**: this line only automates environment assessment for the Qiyang volume — running the Qi Yang ticket (QYD) criteria, levels, measures and re-measurement checks as an unattended, offline-capable engine. It **analyses the environment only: it does not diagnose, prescribe for, or act on animals**. Animal-side diagnosis and treatment volumes of the system (Songshu, Zhinan, Yaoliao, Zhenjiu, Huashu, …) are out of scope.
- **Side-channel indicators from other volumes**: `residence ANRI` (*Yu Ma Fen Yangzhai*, 10-Yangzhai, Φ₃), `guangxiang GPI` (*Yu Ma Fen Guangxiang*, 01-Guangxiang, Φ₃) and the `HCSI` defining equation come from other volumes of the system; this line computes them read-only as side channels and never uses them for grading. Where the source material gives no formula (e.g. `T_eq` / `T_wb`), none is invented.
- **Source material is authoritative**: the original text is the sole authority; this repository is an engineering implementation plus copies of its data contracts. Where they differ, the original prevails. **The Yu Ma Fen source documents (including *Yu Ma Fen Qi Yang* and the other volumes) are not included in this repository**; the repository publishes code, test baselines and the sanitized dataset only (see §7).
- **Honest limits**: some contract parameters remain demonstration priors (◇D) without institutional calibration (in the system's governance terms, A-level configs are granted by the adopting institution); this line does not claim A-level or production calibration.

---

## What's new in v0.2.1 (2026-12-29)

- **Grade-policy switch (`grade_policy`, D.3.1)**: CLI `--grade-policy min|case` / config `pipeline.grade_policy`. `min` takes the lower of the case-declared grade and the profile-aggregated grade (lowest object grade) for `payload.grade`; the default `case` is byte-identical to v0.2.0 (7 baseline tickets unchanged). Enabling it enters `SiteContext` serialization → `decision_id`/fingerprint change with the policy (same as `solar_apply`; historical tickets are not rewritten).
- **Dashboard: new always-visible card "⑨ Read-only side channels · HCSI / Guangxiang GPI"**: left HCSI (profile chips, `GET /api/hcsi`: current HCSI + 7-day window stats + per-point table; missing T_db is reported, never fabricated); right Guangxiang GPI (cluster chips, `GET /api/guangxiang?fixture=d19_1`: GPI/level/degraded + V/O/A/T aspect table); raw JSON responses in a collapsible section. Compute-only, no DB writes, not graded. +11 test assertions (`cargo test` 177 unit + 7 integration regression pass; `--check` 161/161 unchanged).
- **New `screenshots/`**: 10 dashboard screenshots (overview / suggestion / pro view / live readings / sites & decisions / payload / shadow & backup / residence / EXT external-stream readings / HCSI·Guangxiang card). See the Chinese README for the list.

---

## 1. What it does

1. **Normalized criteria**: every metric (one-sided / two-sided bounds) is reduced to a single normalized deviation `r`, mapped to four levels (○ normal / ◐ attention / ▲ alert / ■ action), with criticality flagged separately.
2. **M-HSI microclimate refinement**: `M-HSI = t_eq + 0.36·T_dp + 41.2 − κ_s·v^0.6 − ΔT_shade`. Dew point uses the Magnus formula, wind cooling is scaled by a species coefficient, and shade is subtracted separately — not a simple THI lookup.
3. **Computed level vs. published level**: missing limiting variables raise the level, trend extrapolation pre-escalates, and the published level is conservatively capped — so "computed" does not automatically mean "published".
4. **Measure planning**: greedy selection by `gain / cost` across 15 measures (with side-effect filters and a budget cap), reporting "what `r` drops to after applying".
5. **Closed-loop verification & flywheel**: prediction vs. re-measurement yields achieved / partial / not-achieved; historical "measure → observed change" fits effect scaling, and a new config is imported only if replay MAE strictly decreases (append-only versions).
6. **Read-only side channels**: residence ANRI, guangxiang GPI, and the HCSI defining equation — computed but never used for grading.

> Honest scope notes: some contract parameters are demonstration priors (◇D); `T_eq` / `T_wb` have no formula in the source material and are not invented; HCSI falls back to its defining equation when parameters are missing. See `crate/README.md` and module comments.

---

## 2. Repository layout

```
.
├── crate/                 # Main Rust crate (src/ + contract/ + tests/ + Cargo.toml)
│   ├── src/               # criteria, derivation, decision, measures, side channels, web, store, ingest…
│   ├── contract/          # 8 embedded contract JSON files
│   └── tests/regression.rs# T1 regression (7 cases + 14 baselines)
├── 原材料/                 # Test baselines (data only, no sensitive values)
│   ├── 回归基准/           # 14 payload / ticket baselines
│   └── 数据契约/           # qy_cases.json / qy_config.json (same source as crate/contract)
├── testdata/              # Field-collected dataset (test case: SQLite snapshot + JSON export)
├── dist/                  # Prebuilt releases (Linux x86_64 / Linux aarch64 / Windows x86_64 + SHA256SUMS)
├── scripts/               # One-click scripts (download / install / upgrade / uninstall / purge)
├── USAGE.md               # User manual (Chinese, main)
├── USAGE.en.md            # English manual (supplement)
├── LICENSE                # AGPL-3.0-only
├── README.md              # Main documentation (Chinese)
├── README.en.md           # English supplement (this file)
└── .gitignore
```

---

## 3. Quick start

```bash
cd crate
cargo test --offline                  # unit tests + integration regression
cargo run --release -- --check        # contract baseline CI gate (JSON, non-zero = fail)
cargo run --release -- eval --profile air:Z1.2 --site DEMO/indoor_a --points P1 --fallback-weather
cargo run --release -- serve --addr 127.0.0.1:8787
```

Full CLI: `cargo run -- --help`. Requires Rust 1.70+ (edition 2021). Dependencies: serde / serde_json / indexmap / rusqlite (bundled SQLite, no system library needed).

### 3.1 Prebuilt releases (three platforms)

`dist/` ships three-platform release bundles built from the same crate source (`v0.2.0`, engine `v3.2-qy`, contract `QY-PC-1.1`, including the `upgrade` interface). Each archive contains `auto_env` (`auto_env.exe` on Windows) + `README.md` + `USAGE.md` + `LICENSE`; checksums are in `dist/SHA256SUMS`.

| Platform | Asset | Binary | Verification |
|---|---|---|---|
| Linux x86_64 | `dist/auto_env-v0.2.0-linux-x86_64.tar.gz` | `auto_env` 2,778,704 B | `cargo test` 176+7; `--check` 161/161 |
| Linux aarch64 (ARM) | `dist/auto_env-v0.2.0-linux-aarch64.tar.gz` | `auto_env` 2,581,568 B | `--check` 161/161 (real aarch64 host) |
| Windows x86_64 | `dist/auto_env-v0.2.0-windows-x86_64.zip` | `auto_env.exe` 2,503,168 B | `cargo test` 176+7; `--check` 161/161 |

```bash
sha256sum -c dist/SHA256SUMS                        # verify (Windows: certutil -hashfile / Get-FileHash)
tar -xzf dist/auto_env-v0.2.0-linux-x86_64.tar.gz   # extracts auto_env; on Windows unzip the zip
./auto_env --version && ./auto_env --check          # auto_env 0.2.0 (engine v3.2-qy); 161/161
sudo bash scripts/install.sh --bundle ./dist --prefix /opt/auto_env   # install (Linux/systemd)
bash scripts/download.sh --version v0.2.0 --out ./dist                # or download by platform (GitHub Release)
```

- **Publishing**: use tag `v0.2.0` on GitHub Release and upload the three `dist/` assets + `SHA256SUMS`; asset names match `scripts/download.sh` (`auto_env-<version>-<platform>-<arch>.tar.gz|zip`).
- **Building**: Windows built locally with MSVC (Rust 1.100.1); Linux x86_64 built natively on a Linux host; Linux aarch64 cross-compiled (`aarch64-linux-gnu-gcc` 12.1.1 + sysroot). Same source and commit; `profile.release` uses `opt-level="z" + lto + strip + panic=abort`, all three binaries ≤ 3 MB (T9).

**Configuration**: `serve` accepts `--config <file>`; format is documented at the top of `crate/src/config.rs`. Example (all placeholder values):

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
# [mqtt] / [weather] / [notify] optional — see source docs
```

> **Security note**: every IP / port / hostname in this repository is an example or placeholder. Real network segments, secrets, and personal paths are never committed — this is a deliberate canary: a real value appearing in a public file is immediately recognizable.

---

## 4. One-click scripts

All scripts live in `scripts/`. The default install prefix is `/opt/auto_env` with state under `/var/lib/auto_env` — adjust via environment variables. All values are placeholders; no real deployment paths are baked in.

| Script | Purpose | Usage |
|---|---|---|
| `scripts/download.sh` | Download a prebuilt release bundle for the current platform | `bash scripts/download.sh --version v0.2.0 --out ./dist` |
| `scripts/install.sh` | Build from source or install a downloaded bundle, register systemd units | `sudo bash scripts/install.sh --from-source ./crate --prefix /opt/auto_env` or `sudo bash scripts/install.sh --bundle ./dist/auto_env-v0.2.0-linux-aarch64.tar.gz` |
| `scripts/upgrade.sh` | One-click upgrade: version check → backup → replace binary → restart → verify, **data preserved** | `sudo bash scripts/upgrade.sh --from-source ./crate --prefix /opt/auto_env` |
| `scripts/uninstall.sh` | Stop and remove services + binary; **keeps data by default** | `sudo bash scripts/uninstall.sh --prefix /opt/auto_env` |
| `scripts/purge.sh` | Delete everything including data, with explicit typed confirmation and a backup | `sudo bash scripts/purge.sh --prefix /opt/auto_env --yes` |

### 4.1 Version upgrade interface (reserved)

Code level: `src/upgrade.rs` provides a unified version collection + migration registry + check/apply interface (`upgrade` CLI subcommand). At the current version no migration is needed — the command reports `up_to_date`; a newer schema version is refused rather than silently downgraded. Adding a future migration only requires one registry entry; callers stay unchanged.

```bash
cargo run --release -- upgrade --db /path/to/auto_env.db           # read-only version check
cargo run --release -- upgrade --db /path/to/auto_env.db --apply   # apply migrations (no-op today)
```

`upgrade.sh` calls the new binary's `upgrade --db` read-only check before replacing the binary, wiring the code-level interface into the one-click flow.

`purge.sh` is destructive by design: it requires `--yes` and an extra typed confirmation, creates a backup archive before deletion, and only touches paths under the configured prefix / data dir. Run each script with `--help` for full options.

---

## 5. Testing & acceptance

- `cargo test`: 176 unit tests + 7 integration regressions
- `--check`: 161 contract baselines (7-case verdicts, criteria invariants, determinism, idempotency…)
- T1–T11 acceptance matrix: see `crate/README.md` §验收对照 (Acceptance)

Baselines live under `原材料/` and are read via relative path `../原材料/` — **do not move `crate/` out of the repository root**.

### 5.1 Field-collected dataset (`testdata/`)

`testdata/` is a field-collected snapshot from the online server instance (site `NJ01/barn_a`, point `P1`, profile `air:Z1.2`, 15-min ticks), 2026-12-15 05:00 → 2026-12-21 18:00 (+08). All readings come from the **Open-Meteo model source (`source=model`)** via `fetch_om.sh` — no real sensor ground truth, and no sensitive values (no IP, path, secret, or coordinates).

| File | Size | Content |
|---|---|---|
| `nj01_20261215_20261221.db` | 1,523,712 B | SQLite online-backup snapshot (`--backup` single-file consistent snapshot, schema v1) |
| `nj01_20261215_20261221.export.json` | 1,739,950 B | `auto_env --export` full dump (readings / decisions / device_events / limit_freq…; `db` field set to a relative placeholder) |

**Counts (snapshot taken 2026-12-21 18:00)**

| Table | Rows | Notes |
|---|---|---|
| readings | **3888** | 486 timestamps × 8 metrics; ts range `1797282000000`–`1797847200000` (+08 12-15 05:00 → 12-21 18:00, 15-min ticks with gaps) |
| decisions | **486** | one per tick; all `DRAFT`, computed level 0, prefix `M` (`data_freshness=missing`: model source lacks gas readings, so missing data yields no normal verdict) |
| device_events | **706** | shadow commands / device events (recorded, never sent) |
| limit_freq | **38** | daily M_HSI / cold / RH / wind / RL limit counts for `NJ01` |
| lateness / clock_events / config_log / cold_agg | 0 | — |
| meta | 2 | `schema_version=1`, `watermark_ts=1797847200000` |

Eight metrics (486 rows each): `QR.RA.01`(℃), `QR.RA.02`(%), `QW.WC.01`(m/s), `QE.EC.01`(W/m²), `WX.RAD`(W/m²), `WX.RH`(%), `WX.T2M`(℃), `WX.WSPD`(km/h). Ranges: T −2.8–6.1 ℃, RH 45–96 %, wind 0.25–3.361 m/s, radiation 0–585 W/m².

```bash
# 1) browse the export (read-only)
auto_env --export --db testdata/nj01_20261215_20261221.db
# 2) version-interface check (read-only)
auto_env upgrade --db testdata/nj01_20261215_20261221.db
# 3) re-evaluate one tick (writes to the DB — copy first)
cp testdata/nj01_20261215_20261221.db /tmp/nj01.db
auto_env eval --db /tmp/nj01.db --profile air:Z1.2 --site NJ01/barn_a --points P1 \
  --fallback-weather --solar-apply true --residence Z1.2
```

**Reference assertions** (re-evaluated at the 18:00 watermark with the release binary): new ticket `QYD-W-NJ01-20261221-1800-001-v1`, `APPROVED`, computed level 2 / published level 2; `data_freshness=missing`; solar `cold_tau_offset +1.5`; residence ANRI ≈ 17.81; two identical copies produce byte-identical output (determinism); re-running the same copy inserts nothing (`decision.inserted=false`, idempotent).

**Notes**: the 486 historical decisions in the DB were written by the older binary running on the server (all `DRAFT` / level 0 / prefix `M`); re-evaluating a copy with the release binary yields the `QYD-W-…` ticket above (APPROVED 2/2) — a ready-made "before/after upgrade" example. The dataset covers ~6.5 winter days, one site, model source only, and has no gas readings such as `NH3`; use it for regression / demos / acceptance, not for on-site calibration. The dataset keeps growing on the server — to refresh, run `--backup` + `--export` again and update these counts.

---

## 6. License

This project is licensed under the **GNU Affero General Public License v3.0 only** — see [LICENSE](LICENSE).

Copyright (C) 2026 Mark-ymf.

AGPLv3 requires that if you modify the program and make it available to users over a network, you must offer those users the corresponding source. If that does not fit your use case, do not use this code.

### Why AGPL and not MIT

- **The criteria depend on upstream theory**: M-HSI, the normalized `r`, published levels, measure effects, and the feedback flywheel form one complete chain of reasoning derived from upstream theory. MIT would let anyone privately modify and close-source it — effectively breaking that chain into retail pieces: someone can change the calibration and keep the same name, leaving users unable to tell, and destroying the auditability and explanatory power of the theory. AGPL requires derivatives to stay open, i.e. "if you change it, you must show your derivation" — the chain stays intact.
- **A specialized instrument, not a general-purpose framework**: it carries specific theoretical assumptions; criteria and thresholds are not freely swappable configuration. This is not software for arbitrary remixing — it is an instrument that issues conclusions under a defined theory. Its scale must not be casually altered.
- **Network clause**: AGPLv3 §13 treats serving users over a network as distribution, requiring corresponding source to be offered. If that does not fit your use case, do not use this code.

### On "who may change the code"

AGPL restricts *closing and withholding derivatives*, not *who may edit code* — once source is public, anyone can modify it. Ensuring "only core maintainers change the trunk" relies on repository write permissions, a Contributor License Agreement (CLA), and name/trademark protection; together with AGPL these complete the picture. Open source does not mean giving up maintainership.

---

## 7. Scope of publication

This repository publishes runnable code, test baselines, and the sanitized field-collected test dataset (`testdata/`) only. Design drafts, the source contract material, field run records, deployment scripts with real configuration, and third-party source documents are not distributed with the code.
