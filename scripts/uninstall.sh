#!/usr/bin/env bash
# uninstall.sh — stop and remove auto_env services and binary. DATA IS KEPT by default.
set -euo pipefail

PREFIX="${PREFIX:-/opt/auto_env}"
DATA_DIR="${DATA_DIR:-/var/lib/auto_env}"
SERVICE_USER="${SERVICE_USER:-autoenv}"
PURGE_USER=0

usage() {
  cat <<'EOF'
Usage: sudo bash uninstall.sh [options]

Stop and remove auto_env systemd units and the installed binary.
By default DATA_DIR is KEPT (database, state, backups). To delete data too,
use purge.sh — or pass --remove-user only if you know what you are doing.

Options:
  --prefix DIR        Install prefix (default: /opt/auto_env)
  --data-dir DIR      Data directory (default: /var/lib/auto_env; NOT removed)
  --user NAME         Service user (default: autoenv)
  --remove-user       Also remove the service user account
  -h, --help          Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix) PREFIX="$2"; shift 2 ;;
    --data-dir) DATA_DIR="$2"; shift 2 ;;
    --user) SERVICE_USER="$2"; shift 2 ;;
    --remove-user) PURGE_USER=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[[ "$EUID" -eq 0 ]] || { echo "ERROR: run as root (sudo)" >&2; exit 1; }
case "$PREFIX" in
  ""|"/"|"/home"|"/etc"|"/usr"|"/var"|"/tmp"|"$HOME")
    echo "ERROR: unsafe prefix '$PREFIX'" >&2; exit 1 ;;
esac

UNIT_DIR="/etc/systemd/system"
if [[ -d "$UNIT_DIR" ]]; then
  for u in auto_env.service auto_env-tick.timer auto_env-tick.service auto_env-backup.timer auto_env-backup.service; do
    if [[ -f "$UNIT_DIR/$u" ]]; then
      systemctl disable --now "$u" >/dev/null 2>&1 || true
      rm -f "$UNIT_DIR/$u"
      echo "Removed unit: $u"
    fi
  done
  systemctl daemon-reload
fi

# remove installed prefix (binary + config + log) — never touch DATA_DIR
if [[ -d "$PREFIX" ]]; then
  rm -rf -- "$PREFIX"
  echo "Removed install prefix: $PREFIX"
fi

if [[ $PURGE_USER -eq 1 ]] && id "$SERVICE_USER" >/dev/null 2>&1; then
  userdel "$SERVICE_USER" || true
  echo "Removed user: $SERVICE_USER"
fi

echo "Uninstall complete. Data preserved at: $DATA_DIR"
echo "To delete data as well, use: sudo bash scripts/purge.sh --prefix $PREFIX --data-dir $DATA_DIR --yes"
