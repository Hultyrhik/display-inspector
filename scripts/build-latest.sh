#!/usr/bin/env bash
set -euo pipefail

# Compiles `display-inspector` and atomically publishes the most recent binary
# into the gitignored `bin/display-inspector` path.
#
# Usage:
#   ./scripts/build-latest.sh [debug|release]
# Env:
#   DISPLAY_INSPECTOR_BUILD_PROFILE=debug|release (default: debug)

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

CARGO_BIN="${HOME}/.cargo/bin"
if ! command -v cargo >/dev/null 2>&1 && [[ -x "${CARGO_BIN}/cargo" ]]; then
  export PATH="${CARGO_BIN}:${PATH}"
fi

PROFILE="${1:-${DISPLAY_INSPECTOR_BUILD_PROFILE:-debug}}"
case "$PROFILE" in
  debug|release)
    ;;
  *)
    echo "ERROR: unsupported build profile '${PROFILE}' (expected 'debug' or 'release')" >&2
    exit 2
    ;;
esac

OUT_DIR="${ROOT_DIR}/bin"
OUT_BIN="${OUT_DIR}/display-inspector"
mkdir -p "$OUT_DIR"

START_NS="$(date +%s%N 2>/dev/null || echo 0)"
echo "==> Compiling display-inspector (profile: ${PROFILE}, --all-features)"
if [[ "$PROFILE" == "release" ]]; then
  cargo build --bin display-inspector --all-features --release
  SRC_BIN="${ROOT_DIR}/target/release/display-inspector"
else
  cargo build --bin display-inspector --all-features
  SRC_BIN="${ROOT_DIR}/target/debug/display-inspector"
fi

if [[ ! -x "$SRC_BIN" ]]; then
  echo "ERROR: compiled binary not found or not executable at ${SRC_BIN}" >&2
  exit 1
fi

TMP_BIN="${OUT_DIR}/.display-inspector.tmp.$$"
trap 'rm -f "$TMP_BIN"' EXIT
cp -f "$SRC_BIN" "$TMP_BIN"
chmod 0755 "$TMP_BIN"
mv -f "$TMP_BIN" "$OUT_BIN"
trap - EXIT

END_NS="$(date +%s%N 2>/dev/null || echo 0)"
DURATION_STR=""
if [[ "$START_NS" =~ ^[0-9]+$ && "$END_NS" =~ ^[0-9]+$ && "$END_NS" -ge "$START_NS" && "$START_NS" -gt 0 ]]; then
  ELAPSED_MS=$(( (END_NS - START_NS) / 1000000 ))
  DURATION_STR=" in ${ELAPSED_MS} ms"
fi

SIZE_BYTES="$(wc -c < "$OUT_BIN" | tr -d '[:space:]')"
SHA_STR="unavailable"
if command -v sha256sum >/dev/null 2>&1; then
  SHA_STR="$(sha256sum "$OUT_BIN" | awk '{print $1}')"
fi

VERSION_STR="$("$OUT_BIN" --version 2>/dev/null || echo "unknown")"
echo "  Latest binary updated: bin/display-inspector (${VERSION_STR}, profile=${PROFILE}, ${SIZE_BYTES} bytes, sha256=${SHA_STR}${DURATION_STR})"
