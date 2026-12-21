#!/usr/bin/env bash
# upgrade.sh — one-click upgrade of auto_env. Preserves data; backs up before replacing.
# Uses the binary's `upgrade` subcommand (read-only version check) as the code-level hook.
set -euo pipefail

PREFIX="${PREFIX:-/opt/auto_env}"
DATA_DIR="${DATA_DIR:-/var/lib/auto_env}"
MODE=""
SOURCE_DIR=""
BUNDLE=""
BACKUP_TO="${BACKUP_TO:-}"
SKIP_CHECK=0

usage() {
  cat <<'EOF'
Usage: sudo bash upgrade.sh --from-source DIR | --bundle FILE [options]

Upgrade the auto_env binary in place. Data (database, state, backups) is
NEVER deleted. A timestamped backup of DB + config is created before replacing
the binary; use --backup-to to choose its location.

Modes (exactly one required):
  --from-source DIR    Build a new binary from a Rust crate directory
  --bundle FILE        Use a prebuilt bundle (directory or .tar.gz)

Options:
  --prefix DIR         Install prefix (default: /opt/auto_env)
  --data-dir DIR       Data directory (default: /var/lib/auto_env; preserved)
  --backup-to FILE     Backup archive path (default: <data-dir>/backup/pre-upgrade-<ts>.tar.gz)
  --skip-check         Skip the read-only `upgrade` version check (not recommended)
  -h, --help           Show this help

Steps:
  1. Read-only version check via `<new-binary> upgrade --db <db>` (unless --skip-check)
  2. Backup DB + config to a timestamped archive
  3. Replace <prefix>/bin/auto_env atomically (old binary kept as .bak-<ts>)
  4. Restart systemd service (if present)
  5. Post-upgrade version check + service status
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --from-source) MODE=source; SOURCE_DIR="$2"; shift 2 ;;
    --bundle) MODE=bundle; BUNDLE="$2"; shift 2 ;;
    --prefix) PREFIX="$2"; shift 2 ;;
    --data-dir) DATA_DIR="$2"; shift 2 ;;
    --backup-to) BACKUP_TO="$2"; shift 2 ;;
    --skip-check) SKIP_CHECK=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[[ -z "$MODE" ]] && { echo "ERROR: specify --from-source or --bundle" >&2; usage >&2; exit 2; }
[[ "$EUID" -eq 0 ]] || { echo "ERROR: run as root (sudo)" >&2; exit 1; }
case "$PREFIX" in
  ""|"/"|"/home"|"/etc"|"/usr"|"/var"|"/tmp"|"$HOME")
    echo "ERROR: unsafe prefix '$PREFIX'" >&2; exit 1 ;;
esac
[[ -f "$PREFIX/bin/auto_env" ]] || { echo "ERROR: no installed binary at $PREFIX/bin/auto_env (run install.sh first)" >&2; exit 1; }

NEW_BIN=""
TMP_DIR=""
cleanup() { [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]] && rm -rf "$TMP_DIR"; }
trap cleanup EXIT

if [[ "$MODE" == "source" ]]; then
  command -v cargo >/dev/null || { echo "ERROR: cargo not found; use --bundle" >&2; exit 1; }
  [[ -d "$SOURCE_DIR" ]] || { echo "ERROR: source dir not found: $SOURCE_DIR" >&2; exit 1; }
  echo "Building new release binary ..."
  (cd "$SOURCE_DIR" && cargo build --release --offline)
  NEW_BIN="$SOURCE_DIR/target/release/auto_env"
else
  [[ -e "$BUNDLE" ]] || { echo "ERROR: bundle not found: $BUNDLE" >&2; exit 1; }
  if [[ -d "$BUNDLE" ]]; then
    NEW_BIN="$BUNDLE/auto_env"
  elif [[ "$BUNDLE" == *.tar.gz ]]; then
    TMP_DIR="$(mktemp -d)"
    tar -xzf "$BUNDLE" -C "$TMP_DIR"
    NEW_BIN="$TMP_DIR/auto_env"
  else
    echo "ERROR: bundle must be a directory or .tar.gz" >&2; exit 1;
  fi
fi
[[ -f "$NEW_BIN" ]] || { echo "ERROR: no auto_env binary produced" >&2; exit 1; }
chmod +x "$NEW_BIN"

DB="$DATA_DIR/auto_env.db"
CFG="$PREFIX/config.toml"

# Step 1: read-only version check with the NEW binary
if [[ $SKIP_CHECK -eq 0 ]]; then
  echo "=== Version check (new binary, read-only) ==="
  if [[ -f "$DB" ]]; then
    "$NEW_BIN" upgrade --db "$DB" || { echo "ERROR: upgrade check failed; aborting" >&2; exit 1; }
  else
    echo "WARN: DB not found at $DB; skipping version check"
  fi
fi

# Step 2: backup DB + config
TS="$(date +%Y%m%d_%H%M%S)"
[[ -n "$BACKUP_TO" ]] || BACKUP_TO="$DATA_DIR/backup/pre-upgrade-$TS.tar.gz"
mkdir -p "$(dirname "$BACKUP_TO")"
echo "=== Backing up to $BACKUP_TO ==="
tar -czf "$BACKUP_TO" \
  -C "$(dirname "$DATA_DIR")" "$(basename "$DATA_DIR")" \
  -C "$(dirname "$CFG")" "$(basename "$CFG")" 2>/dev/null || {
    echo "WARN: backup had warnings (continuing; verify archive manually)"
  }

# Step 3: atomic replace (keep old binary as .bak-<ts>)
echo "=== Replacing binary ==="
cp -p "$PREFIX/bin/auto_env" "$PREFIX/bin/auto_env.bak-$TS"
TMP_NEW="$PREFIX/bin/.auto_env.new.$TS"
install -m 0755 "$NEW_BIN" "$TMP_NEW"
mv -f "$TMP_NEW" "$PREFIX/bin/auto_env"
echo "Old binary kept as: $PREFIX/bin/auto_env.bak-$TS"

# Step 4: restart systemd service if present
if command -v systemctl >/dev/null 2>&1 && systemctl list-unit-files auto_env.service >/dev/null 2>&1; then
  echo "=== Restarting service ==="
  systemctl restart auto_env.service
  sleep 2
  systemctl is-active auto_env.service || echo "WARN: service not active after restart"
else
  echo "WARN: systemd service not found; binary replaced but not restarted"
fi

# Step 5: post-upgrade verification
echo "=== Post-upgrade version ==="
"$PREFIX/bin/auto_env" --version
if [[ -f "$DB" ]]; then
  "$PREFIX/bin/auto_env" upgrade --db "$DB" || echo "WARN: post-upgrade version check failed"
fi
echo "Upgrade complete. Backup: $BACKUP_TO"
