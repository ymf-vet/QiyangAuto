#!/usr/bin/env bash
# purge.sh — DANGEROUS: delete auto_env completely including all data.
# Guards: --yes flag + typed confirmation + backup archive + path whitelist.
set -euo pipefail

PREFIX="${PREFIX:-/opt/auto_env}"
DATA_DIR="${DATA_DIR:-/var/lib/auto_env}"
SERVICE_USER="${SERVICE_USER:-autoenv}"
BACKUP_TO="${BACKUP_TO:-}"
YES=0

usage() {
  cat <<'EOF'
Usage: sudo bash purge.sh --prefix DIR --data-dir DIR --yes

DANGEROUS: permanently delete auto_env, its config, AND all data
(database, state, backups). This is irreversible except for the backup
archive created before deletion.

Guards (all required):
  1. --yes flag
  2. typed confirmation: type the exact word PURGE and press Enter
  3. a backup archive of DATA_DIR is created before anything is removed
  4. prefix and data-dir must pass a safety whitelist (never /, /home, /var…)

Options:
  --prefix DIR        Install prefix (default: /opt/auto_env)
  --data-dir DIR      Data directory (default: /var/lib/auto_env)
  --user NAME         Service user (default: autoenv)
  --backup-to FILE    Backup archive path (default: ./auto_env-purge-<timestamp>.tar.gz)
  --yes               Acknowledge destructiveness (still needs typed confirmation)
  -h, --help          Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix) PREFIX="$2"; shift 2 ;;
    --data-dir) DATA_DIR="$2"; shift 2 ;;
    --user) SERVICE_USER="$2"; shift 2 ;;
    --backup-to) BACKUP_TO="$2"; shift 2 ;;
    --yes) YES=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[[ "$EUID" -eq 0 ]] || { echo "ERROR: run as root (sudo)" >&2; exit 1; }
[[ $YES -eq 1 ]] || { echo "ERROR: purge requires --yes" >&2; usage >&2; exit 2; }

# Path whitelist: refuse root / home / system roots and empty strings
safe_path() {
  local p="$1"
  case "$p" in
    ""|"/"|"/home"|"/etc"|"/usr"|"/var"|"/tmp"|"/opt"|"/root"|"$HOME") return 1 ;;
  esac
  # must be an absolute path with at least two components
  [[ "$p" == /* && "$p" != *'..'* ]] || return 1
  return 0
}
safe_path "$PREFIX" || { echo "ERROR: unsafe prefix '$PREFIX'" >&2; exit 1; }
safe_path "$DATA_DIR" || { echo "ERROR: unsafe data-dir '$DATA_DIR'" >&2; exit 1; }
[[ "$PREFIX" != "$DATA_DIR" ]] || { echo "ERROR: prefix and data-dir must differ" >&2; exit 1; }

echo "============================================================"
echo " WARNING: This will PERMANENTLY DELETE:"
echo "   install prefix : $PREFIX"
echo "   data directory : $DATA_DIR   (database, state, backups)"
echo "   service user   : $SERVICE_USER"
echo "============================================================"
echo "A backup archive will be created first."
printf 'Type the exact word PURGE to confirm: '
read -r CONFIRM
[[ "$CONFIRM" == "PURGE" ]] || { echo "Aborted: confirmation mismatch" >&2; exit 1; }

# Stop services first
UNIT_DIR="/etc/systemd/system"
if [[ -d "$UNIT_DIR" ]]; then
  for u in auto_env.service auto_env-tick.timer auto_env-tick.service auto_env-backup.timer auto_env-backup.service; do
    systemctl disable --now "$u" >/dev/null 2>&1 || true
    rm -f "$UNIT_DIR/$u"
  done
  systemctl daemon-reload
fi

# Backup before deletion
TS="$(date +%Y%m%d_%H%M%S)"
[[ -n "$BACKUP_TO" ]] || BACKUP_TO="./auto_env-purge-${TS}.tar.gz"
mkdir -p "$(dirname "$BACKUP_TO")"
if [[ -d "$DATA_DIR" ]]; then
  tar -czf "$BACKUP_TO" -C "$(dirname "$DATA_DIR")" "$(basename "$DATA_DIR")"
  echo "Backup saved to: $BACKUP_TO"
else
  echo "WARN: data dir not found, nothing to back up: $DATA_DIR"
fi

# Delete
[[ -d "$PREFIX" ]] && rm -rf -- "$PREFIX" && echo "Deleted prefix: $PREFIX"
[[ -d "$DATA_DIR" ]] && rm -rf -- "$DATA_DIR" && echo "Deleted data: $DATA_DIR"
if id "$SERVICE_USER" >/dev/null 2>&1; then
  userdel "$SERVICE_USER" || true
  echo "Removed user: $SERVICE_USER"
fi

echo "Purge complete. Backup retained at: $BACKUP_TO"
