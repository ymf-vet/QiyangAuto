#!/usr/bin/env bash
# install.sh — one-click install of auto_env (from source or a downloaded bundle).
# Placeholder paths only. Requires root for system-wide install.
set -euo pipefail

PREFIX="${PREFIX:-/opt/auto_env}"
DATA_DIR="${DATA_DIR:-/var/lib/auto_env}"
SERVICE_USER="${SERVICE_USER:-autoenv}"
ADDR="${ADDR:-127.0.0.1:8787}"
MODE=""
SOURCE_DIR=""
BUNDLE=""

usage() {
  cat <<'EOF'
Usage: sudo bash install.sh --from-source DIR | --bundle FILE [options]

Install the auto_env binary and register systemd units.

Modes (exactly one required):
  --from-source DIR    Build from a Rust crate directory (needs Rust toolchain)
  --bundle FILE        Install a prebuilt bundle directory/archive

Options:
  --prefix DIR         Install prefix (default: /opt/auto_env)
  --data-dir DIR       Data directory (default: /var/lib/auto_env)
  --user NAME          Service user (default: autoenv)
  --addr HOST:PORT     Listen address for serve (default: 127.0.0.1:8787)
  -h, --help           Show this help

Creates:
  <prefix>/bin/auto_env       binary
  <prefix>/config.toml        example config (placeholder values)
  systemd units: auto_env.service, auto_env-tick.timer, auto_env-backup.timer
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --from-source) MODE=source; SOURCE_DIR="$2"; shift 2 ;;
    --bundle) MODE=bundle; BUNDLE="$2"; shift 2 ;;
    --prefix) PREFIX="$2"; shift 2 ;;
    --data-dir) DATA_DIR="$2"; shift 2 ;;
    --user) SERVICE_USER="$2"; shift 2 ;;
    --addr) ADDR="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[[ -z "$MODE" ]] && { echo "ERROR: specify --from-source or --bundle" >&2; usage >&2; exit 2; }
[[ "$EUID" -eq 0 ]] || { echo "ERROR: run as root (sudo)" >&2; exit 1; }

# Safety: refuse dangerous prefixes
case "$PREFIX" in
  ""|"/"|"/home"|"/etc"|"/usr"|"/var"|"/tmp"|"$HOME")
    echo "ERROR: unsafe prefix '$PREFIX'" >&2; exit 1 ;;
esac

command -v systemctl >/dev/null || echo "WARN: systemctl not found — systemd units will be written but not enabled"

BIN_SRC=""
TMP_BUNDLE=""
cleanup() { [[ -n "$TMP_BUNDLE" && -f "$TMP_BUNDLE" ]] && rm -f "$TMP_BUNDLE"; }
trap cleanup EXIT

if [[ "$MODE" == "source" ]]; then
  command -v cargo >/dev/null || { echo "ERROR: cargo not found; use --bundle instead" >&2; exit 1; }
  [[ -d "$SOURCE_DIR" ]] || { echo "ERROR: source dir not found: $SOURCE_DIR" >&2; exit 1; }
  echo "Building release binary from $SOURCE_DIR ..."
  (cd "$SOURCE_DIR" && cargo build --release --offline)
  BIN_SRC="$SOURCE_DIR/target/release/auto_env"
  [[ -f "$BIN_SRC" ]] || { echo "ERROR: build produced no binary" >&2; exit 1; }
else
  [[ -e "$BUNDLE" ]] || { echo "ERROR: bundle not found: $BUNDLE" >&2; exit 1; }
  if [[ -d "$BUNDLE" ]]; then
    BIN_SRC="$BUNDLE/auto_env"
  elif [[ "$BUNDLE" == *.tar.gz ]]; then
    TMP_BUNDLE="$(mktemp -d)/bundle"
    mkdir -p "$TMP_BUNDLE"
    tar -xzf "$BUNDLE" -C "$TMP_BUNDLE"
    BIN_SRC="$TMP_BUNDLE/auto_env"
  else
    echo "ERROR: bundle must be a directory or .tar.gz" >&2; exit 1;
  fi
  [[ -f "$BIN_SRC" ]] || { echo "ERROR: no auto_env binary in bundle" >&2; exit 1; }
fi

# Create service user if missing
if ! id "$SERVICE_USER" >/dev/null 2>&1; then
  useradd --system --no-create-home --shell /usr/sbin/nologin "$SERVICE_USER"
  echo "Created system user: $SERVICE_USER"
fi

install -d -m 0755 "$PREFIX/bin" "$PREFIX/log" "$DATA_DIR/state" "$DATA_DIR/backup"
install -m 0755 "$BIN_SRC" "$PREFIX/bin/auto_env"
chown -R "$SERVICE_USER":"$SERVICE_USER" "$PREFIX" "$DATA_DIR"

# Example config (placeholder values)
cat > "$PREFIX/config.toml" <<EOF
[serve]
addr = "$ADDR"
db = "$DATA_DIR/auto_env.db"

[pipeline]
profile = "air:Z1.2"
site = "DEMO/indoor_a"
points = ["P1"]
tz = 480

[state]
dir = "$DATA_DIR/state"

[backup]
dir = "$DATA_DIR/backup"
EOF
chown "$SERVICE_USER":"$SERVICE_USER" "$PREFIX/config.toml"

# systemd units (placeholders)
UNIT_DIR="/etc/systemd/system"
if [[ -d "$UNIT_DIR" ]]; then
  cat > "$UNIT_DIR/auto_env.service" <<EOF
[Unit]
Description=auto_env environment assessment engine
After=network.target

[Service]
Type=simple
User=$SERVICE_USER
ExecStart=$PREFIX/bin/auto_env serve --config $PREFIX/config.toml
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
  cat > "$UNIT_DIR/auto_env-tick.service" <<EOF
[Unit]
Description=auto_env one-shot tick
After=network.target

[Service]
Type=oneshot
User=$SERVICE_USER
ExecStart=$PREFIX/bin/auto_env eval --config $PREFIX/config.toml --fallback-weather
EOF
  cat > "$UNIT_DIR/auto_env-tick.timer" <<EOF
[Unit]
Description=Run auto_env tick every 15 minutes
[Timer]
OnCalendar=*:0/15
Persistent=true
[Install]
WantedBy=timers.target
EOF
  cat > "$UNIT_DIR/auto_env-backup.service" <<EOF
[Unit]
Description=auto_env daily backup
[Service]
Type=oneshot
User=$SERVICE_USER
ExecStart=/bin/sh -c "$PREFIX/bin/auto_env --backup --db $DATA_DIR/auto_env.db --to $DATA_DIR/backup/auto_env_\$(date +%Y%m%d_%H%M).db"
EOF
  cat > "$UNIT_DIR/auto_env-backup.timer" <<EOF
[Unit]
Description=auto_env backup daily
[Timer]
OnCalendar=03:17
Persistent=true
[Install]
WantedBy=timers.target
EOF
  systemctl daemon-reload
  systemctl enable --now auto_env.service auto_env-tick.timer auto_env-backup.timer
  echo "systemd units enabled and started"
else
  echo "WARN: $UNIT_DIR not found — units not installed (non-systemd environment)"
fi

echo "Install complete. Prefix: $PREFIX  Data: $DATA_DIR"
echo "Check status: systemctl status auto_env"
