#!/usr/bin/env bash
# download.sh — one-click download of a prebuilt auto_env release bundle.
# Placeholder values only: set REPO_OWNER/REPO_NAME or pass --repo owner/name.
set -euo pipefail

REPO="${REPO:-OWNER/auto_env}"          # placeholder — replace with your own repo
VERSION="${VERSION:-v0.2.0}"
OUT="${OUT:-./dist}"
PLATFORM=""
ARCH=""
KEEP=0

usage() {
  cat <<'EOF'
Usage: bash download.sh [options]

Download a prebuilt release bundle from GitHub Releases.

Options:
  --repo owner/name     GitHub repository (default: OWNER/auto_env placeholder)
  --version TAG         Release tag (default: v0.2.0)
  --out DIR             Output directory (default: ./dist)
  --platform linux|darwin|windows   Force platform (default: detect via uname)
  --arch x86_64|aarch64             Force architecture (default: detect via uname)
  --keep                Keep the archive after extraction (default: remove)
  -h, --help            Show this help

Asset naming convention expected:
  auto_env-<version>-<platform>-<arch>.tar.gz   (linux / darwin)
  auto_env-<version>-<platform>-<arch>.zip      (windows)

Environment variables REPO, VERSION, OUT override defaults.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo) REPO="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --platform) PLATFORM="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --keep) KEEP=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

command -v curl >/dev/null || { echo "curl not found" >&2; exit 1; }

if [[ -z "$PLATFORM" ]]; then
  case "$(uname -s)" in
    Linux) PLATFORM=linux ;;
    Darwin) PLATFORM=darwin ;;
    MINGW*|MSYS*|CYGWIN*) PLATFORM=windows ;;
    *) echo "Unsupported platform: $(uname -s); use --platform" >&2; exit 1 ;;
  esac
fi
if [[ -z "$ARCH" ]]; then
  case "$(uname -m)" in
    x86_64|amd64) ARCH=x86_64 ;;
    aarch64|arm64) ARCH=aarch64 ;;
    *) echo "Unsupported arch: $(uname -m); use --arch" >&2; exit 1 ;;
  esac
fi

if [[ "$PLATFORM" == "windows" ]]; then
  EXT=zip
else
  EXT=tar.gz
fi
ASSET="auto_env-${VERSION}-${PLATFORM}-${ARCH}.${EXT}"
URL="https://github.com/${REPO}/releases/download/${VERSION}/${ASSET}"

mkdir -p "$OUT"
DEST="${OUT}/${ASSET}"
echo "Downloading ${URL}"
curl -fL --retry 3 --connect-timeout 15 -o "$DEST" "$URL"

if [[ "$PLATFORM" == "windows" ]]; then
  command -v unzip >/dev/null || { echo "unzip not found" >&2; exit 1; }
  (cd "$OUT" && unzip -o "$ASSET")
else
  tar -xzf "$DEST" -C "$OUT"
fi

if [[ $KEEP -eq 0 ]]; then
  rm -f "$DEST"
fi
echo "Done. Bundle extracted to: $OUT"
echo "Next: sudo bash scripts/install.sh --bundle ${OUT} (or --from-source ./crate)"
