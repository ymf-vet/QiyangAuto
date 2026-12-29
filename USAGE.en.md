# User Manual · Qiyang Auto Environment Line (`auto_env`) v0.2

> For **deployers and operators**. Install, configuration, dashboard, API, webhook, sensors, and maintenance are all covered here.
> Every IP / path / port is a placeholder example. Real values stay on your own machines.

Companion docs: [README](README.en.md) (overview) · [中文手册](USAGE.md)

---

## 1. Deployment

### 1.1 Five ways

| Way | Fits | Entry |
|---|---|---|
| Run from source | Development / validation | `cd crate && cargo run --release -- --check` |
| One-click download | Release bundle available | `bash scripts/download.sh --version v0.2.0 --out ./dist` |
| One-click install (source) | Target has Rust | `sudo bash scripts/install.sh --from-source ./crate` |
| One-click install (bundle) | Target has no Rust | `sudo bash scripts/install.sh --bundle ./dist` |
| Manual | Custom setup | Copy binary + `config.toml` + systemd unit |

### 1.2 One-click scripts (`scripts/`)

Default prefix `/opt/auto_env`, data dir `/var/lib/auto_env` — override via `--prefix` / `--data-dir` or env vars.

| Script | What it does | Typical usage |
|---|---|---|
| `download.sh` | Download a prebuilt release for this platform (auto-detects linux/darwin/windows, x86_64/aarch64) | `bash scripts/download.sh --version v0.2.0 --out ./dist` |
| `install.sh` | Install binary, create service user, generate example config, register 3 systemd units (serve / tick / backup) | `sudo bash scripts/install.sh --from-source ./crate --addr 127.0.0.1:8787` |
| `upgrade.sh` | Upgrade: version check → backup DB+config → atomic replace (old kept as `.bak-<ts>`) → restart → verify | `sudo bash scripts/upgrade.sh --from-source ./crate` |
| `uninstall.sh` | Stop services, remove units and binary, **keeps data by default** | `sudo bash scripts/uninstall.sh --prefix /opt/auto_env` |
| `purge.sh` | **Delete everything** including data; needs `--yes` + typed `PURGE` + a backup archive first | `sudo bash scripts/purge.sh --prefix /opt/auto_env --data-dir /var/lib/auto_env --yes` |

Each script supports `--help`. `purge.sh` has a path whitelist: it refuses `/`, `/var`, `/home` etc. and refuses prefix == data-dir.

### 1.3 Manual deployment

```bash
install -d -m 0755 /opt/auto_env/bin /var/lib/auto_env/state /var/lib/auto_env/backup
install -m 0755 auto_env /opt/auto_env/bin/auto_env
# write /opt/auto_env/config.toml (see §2)
# systemd unit example:
# [Service] ExecStart=/opt/auto_env/bin/auto_env serve --config /opt/auto_env/config.toml
```

Dashboard: `http://<host>:8787/`. Data lives in the SQLite file given by `--db` (or `[serve] db`).

---

### 1.4 Prebuilt releases (`dist/`, three platforms)

| Platform | Asset | Binary |
|---|---|---|
| Linux x86_64 | `dist/auto_env-v0.2.0-linux-x86_64.tar.gz` | `auto_env` 2,778,704 B |
| Linux aarch64 (ARM) | `dist/auto_env-v0.2.0-linux-aarch64.tar.gz` | `auto_env` 2,581,568 B |
| Windows x86_64 | `dist/auto_env-v0.2.0-windows-x86_64.zip` | `auto_env.exe` 2,503,168 B |

Each archive extracts to `auto_env` (or `auto_env.exe`) + `README.md` + `USAGE.md` + `LICENSE`; verify with `sha256sum -c dist/SHA256SUMS`. See `README.md` §3.1.

## 2. Configuration (`config.toml`)

Precedence: **CLI options > config.toml > built-in defaults**; a missing file is not an error. Minimal TOML subset: `[section]`, `key = "str" | number | true/false | ["a","b"]`, `#` comments. Unknown keys are ignored (forward compatible); syntax errors report line numbers.

```toml
[serve]
addr = "127.0.0.1:8787"        # dashboard listen address; use 0.0.0.0:8787 for LAN
db = "/var/lib/auto_env/auto_env.db"

[pipeline]
profile = "air:Z1.2"           # criteria profile
site = "DEMO/indoor_a"         # site code/name; DB site_id takes the part before '/'
points = ["P1"]
grade = "C"
grade_policy = "min"           # v0.2.1 (D.3.1): min = lower of case grade and profile-aggregated grade; default case = echo case grade
p_exp = 1.0
n_animals = 100
budget = 5.0
kappa = 1.8
tz = 480                       # timezone offset in minutes (UTC+8 = 480)
winter = false
residence = "Z1.2"             # residence side-channel cluster (Z1.1 horse / Z1.2 cattle; omit to disable)

[solar]
apply = true                   # apply solar-term Δτ to thresholds (false = compute only)

[state]
dir = "/var/lib/auto_env/state"     # HCSI side-channel snapshot dir (<dir>/hcsi.json)

[backup]
dir = "/var/lib/auto_env/backup"

[clock]
limit_ms = 1000                # chrony offset limit (0 = disabled)

[archive]
keep_days = 7                  # hot/cold archive retention days

[notify]
webhook = "http://127.0.0.1:8788/"   # push endpoint (see §5; http:// only)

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
base = "http://127.0.0.1:8081"   # Open-Meteo local reverse proxy (https needs one)
lat = 31.23
lon = 121.47
tz = "Asia/Shanghai"
interval_s = 900
```

**Criteria constants, grade tables, measure library, species κ etc. are data contracts (`contract/*.json`, embedded), not config.toml** — change the contract, not the code.

---

## 3. Using the dashboard

Open `http://<host>:8787/`. Cards, top to bottom:

| Card | What it shows |
|---|---|
| **① Latest suggestion** | Published level, what to do, triggering criteria, D.6 measures + predicted effects, grade breakdown |
| **② Live readings** | Latest values + 24h trend (adaptive window) |
| **③ Recent decisions** | Historical tickets; click to view payload |
| **④ Candidate config import** | Human gate: replay comparison first, confirm to import as a new config version |
| **⑤ Shadow commands / device events** | Commands recorded only (never sent) and device events |
| **⑥ Database backup** | 「Back up now」/ download snapshot |
| **⑦ Notes** | UI conventions |
| **⑧ Residence** | Side-channel card (hidden by default, read-only). Browser-local toggle: `localStorage.qy_res_card = '1'` |
| **⑨ HCSI / Guangxiang side channels** | Always-visible card (v0.2.1): left HCSI (profile chips, `GET /api/hcsi`, never fabricates on missing T_db), right Guangxiang GPI (cluster chips, `GET /api/guangxiang?fixture=d19_1`); raw JSON in a collapsible section; compute-only, no DB writes |
| **▣ Site overview** | Collapsible per-site view for multi-site databases |

Top bar shows clock / timezone / NTP badge; `/api/time` returns server time. SSE stream is at `/events` with auto-reconnect.

---

## 4. API reference (all on the `serve` port)

### 4.1 Endpoints

| Method | Path | Description |
|---|---|---|
| `POST` | `/events` | Ingest readings (JSON array) → grade → issue ticket; in serve mode, issuing a ticket triggers webhook by published level |
| `GET` | `/events` | SSE stream (snapshot first, then increments) |
| `GET` | `/api/summary` | Counts, latest ticket, active config version |
| `GET` | `/api/state` | Latest payload |
| `GET` | `/api/decisions?limit=N` | Recent decisions |
| `GET` | `/api/readings?limit=N&site=S` | Recent readings |
| `GET` | `/api/devices?limit=N` | Device events |
| `GET` | `/api/time` | Server time |
| `GET` | `/api/ledger` | Low-frequency ledger |
| `POST` | `/api/interface` | Generate a QYD-I interface order |
| `GET` | `/api/residence?cluster=Z1.2` | Residence ANRI side channel (read-only) |
| `GET` | `/api/hcsi?profile=air:Z1.2&point=P1` | HCSI side channel (read-only) |
| `GET` | `/api/guangxiang?cluster=Z2.1&fixture=d19_1` | Guangxiang GPI (read-only) |
| `GET` | `/api/backup` | Backup status/list |
| `POST` | `/api/backup` | Run an online backup now |
| `GET` | `/api/backup/download` | Download a snapshot |
| `GET` | `/config` | Current effective config |
| `POST` | `/config/import` | Import a candidate config (human gate) |

### 4.2 `POST /events` reading format

```json
[
  {"reading_id":"DEMO|P1|QR.RA.01|1797839100000|0","ts":1797839100000,
   "site_id":"DEMO","unit_id":"indoor_a","point_id":"P1","medium":"air",
   "code":"QR.RA.01","value":12.0,"unit":"C","source":"sensor","clock_epoch":0}
]
```

Returns `accepted` / `inserted` / `decision`. `reading_id` is the idempotency key.

---

## 5. Webhook setup

1. Set `[notify] webhook = "http://..."` in `config.toml` (or `eval --webhook URL`).
2. Trigger rule (`channel_for`): published level **0/1 → no push**; **2 → `dashboard`**; **3/4 → `phone`**.
3. `serve` pushes when `POST /events` issues a ticket; the `tick` eval does not pass `--webhook`, so no periodic pings. No webhook configured = dry-run, log only.

**Body**: `{"channel":"dashboard|phone","suggest":{…}}`.

**https / WeCom**: no TLS dependency is linked — `https://` is rejected. Run a local http→https reverse proxy and point webhook at `http://127.0.0.1:8788/`; for WeCom group bots have the proxy convert the body to `{"msgtype":"text","text":{"content":"..."}}`. Keep the upstream URL in an env var / 600-perm file, never in argv or logs; logs mask `key=`.

---

## 6. Sensors

### 6.1 Bus drivers (`auto_env device`)

| Protocol | Address format | Typical device |
|---|---|---|
| `modbus_tcp` | `host:port` or `host:port@unit` (default unit 1) | Network PLC / gateway |
| `modbus_rtu` | `/dev/ttyUSB0` (or `COM3`) or `port@unit` | RS485 sensor / VFD |
| `i2c` | `/dev/i2c-1@0x44` (default 0x44 = SHT31) | SHT31 T/RH |
| `onewire` | `/sys/bus/w1/devices/28-xxxx/w1_slave` or its dir | DS18B20 |
| `http` / `mqtt` / `coap` | ordinary address | connectivity probe only |

### 6.2 Commands

```bash
auto_env device probe --protocol modbus_tcp --addr 192.168.10.20:502
auto_env device probe --protocol i2c --addr /dev/i2c-1@0x44

auto_env device read --id dev1 --protocol i2c --addr /dev/i2c-1@0x44 \
  --codes QR.RA.01,QR.RA.02 --site DEMO/indoor_a --point P1 --eval
auto_env device read --id dev2 --protocol onewire \
  --addr /sys/bus/w1/devices/28-xxxx/w1_slave --codes QR.RA.01
auto_env device read --id dev3 --protocol modbus_rtu --addr /dev/ttyUSB0 \
  --register 0 --count 2 --scale 0.1 --codes QR.RD.01,QE.EC.01

auto_env device fault --id dev1 --point P1     # exclude point + filter ventilation measures
auto_env device list --db /var/lib/auto_env/auto_env.db
```

### 6.3 Other ingestion paths

- **HTTP**: `POST /events` (§4.2)
- **CoAP**: `[coap] enabled=true`, UDP `5683`, `POST /events` (same JSON pipeline)
- **MQTT**: `[mqtt] enabled=true`, topic `qiyang/{site}/{point}/{code}`, payload `{"value":12.5,"ts":1797750000000}`
- **Weather**: `[weather] enabled=true` + `auto_env weather fetch ...` (Open-Meteo reference, `source=model`, not graded)

### 6.4 On-site prerequisites (Linux)

- SHT31: grant access to the i2c device node (udev rule or i2c group).
- DS18B20: enable the w1 overlay and confirm a `28-*` directory appears under `/sys/bus/w1/devices/`.
- RS485: USB-to-485 adapter + serial permissions (or dialout group).
- `modbus_tcp` / `modbus_rtu` also work on Windows; `i2c` / `onewire` use Linux sysfs.

---

## 7. Maintenance

### 7.1 Backup & restore

- **Online backup**: `auto_env --backup --db DB --to /path/out.db` (consistent single-file snapshot with `integrity_check`); dashboard card ⑥ also works; `[backup] dir` sets the output dir.
- **Restore** (file level): stop service → `cp /path/out.db DB` → start → `auto_env upgrade --db DB` to verify version. Back up the current DB first.
- **Archive**: `auto_env --archive --db DB --before TS` or `--keep-days N`.

### 7.2 Upgrade

```bash
auto_env upgrade --db /var/lib/auto_env/auto_env.db          # read-only version check
sudo bash scripts/upgrade.sh --from-source ./crate           # one-click: check → backup → replace → restart → verify
```

`upgrade` is a no-op at the current version; a DB schema newer than the binary target is refused rather than downgraded. Config versions are append-only in `config_log`; old versions are kept forever.

### 7.3 Uninstall / purge

- `uninstall.sh`: stop/remove services and binary, **data kept**.
- `purge.sh`: delete everything; needs `--yes` + typed `PURGE`; archives a backup before deleting; path whitelist guard.

### 7.4 Troubleshooting

| Symptom | Check first |
|---|---|
| Dashboard unreachable | `systemctl status auto_env`; port conflict; `addr` bound to 127.0.0.1 (use `0.0.0.0` for LAN) |
| No new decisions | tick running (15 min); `run.log` `eval_rc`; is there data (missing data != normal by design) |
| No webhook | published level ≥ 2; webhook is `http://`; proxy health (`/healthz`); logs |
| Sensor unreadable | `device probe` first; `device list` for fault events; permissions / overlay / baud rate |
| Version/config mismatch | `auto_env --version`; `config show --db DB`; `upgrade --db DB` |

---

## 8. FAQ

**Q: Does `serve` run with no config at all?**
Yes — built-in defaults apply: `127.0.0.1:8787`, DB `auto_env.db`.

**Q: Why does missing data show `missing` rather than normal?**
By design: missing data never yields a normal verdict, and missing limiting variables raise the published level. Use `--fallback-weather` for degraded derivation.

**Q: Why are residence / guangxiang / HCSI not graded?**
Read-only side channels — the contract forbids them from affecting the published level.

**Q: Can thresholds/criteria be changed?**
Edit `crate/contract/*.json` (contract, not code — needs rebuild since contracts are embedded), or use the flywheel candidate + human import gate (append-only).

**Q: Does it run on Windows?**
CLI and serve do; `i2c` / `onewire` drivers require Linux sysfs.

**Q: License obligations?**
AGPL-3.0-only: if you modify it and offer it over a network, you must offer users the corresponding source. See [README §6](README.en.md#6-license).
