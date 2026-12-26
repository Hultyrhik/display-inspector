#!/usr/bin/env bash
set -euo pipefail

# Runs deterministic, headless-safe smoke checks against the latest compiled
# binary stored in `bin/display-inspector`.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

BIN_PATH="${ROOT_DIR}/bin/display-inspector"
TIMEOUT_SECS="${DISPLAY_INSPECTOR_SMOKE_TIMEOUT:-15}"

run_with_timeout() {
  if command -v timeout >/dev/null 2>&1; then
    timeout "${TIMEOUT_SECS}s" "$@"
  else
    "$@"
  fi
}

echo "==> Smoke-running latest compiled binary (bin/display-inspector)"

if [[ ! -f "$BIN_PATH" || ! -x "$BIN_PATH" || ! -s "$BIN_PATH" ]]; then
  echo "ERROR: compiled binary missing, empty, or not executable: ${BIN_PATH}" >&2
  echo "Hint: run ./scripts/build-latest.sh first." >&2
  exit 1
fi

# Verify bin/display-inspector is ignored by git and not tracked.
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  if git ls-files --error-unmatch bin/display-inspector >/dev/null 2>&1; then
    echo "ERROR: bin/display-inspector is tracked by git; it must remain untracked and gitignored." >&2
    exit 1
  fi
  if ! git check-ignore -q bin/display-inspector; then
    echo "ERROR: bin/display-inspector is not ignored by .gitignore." >&2
    exit 1
  fi
  echo "  [OK] gitignore check: bin/display-inspector is ignored and untracked"
fi

# 1. --version check
VERSION_OUT="$(run_with_timeout "$BIN_PATH" --version)"
if [[ "$VERSION_OUT" != *"display-inspector"* ]]; then
  echo "ERROR: unexpected --version output: ${VERSION_OUT}" >&2
  exit 1
fi
echo "  [OK] --version -> ${VERSION_OUT}"

# 2. --help check
HELP_OUT="$(run_with_timeout "$BIN_PATH" --help)"
if [[ -z "$HELP_OUT" ]]; then
  echo "ERROR: --help returned empty output" >&2
  exit 1
fi
echo "  [OK] --help ($(printf '%s\n' "$HELP_OUT" | wc -l | tr -d '[:space:]') lines)"

# 3. --debug run check
DEBUG_OUT="$(run_with_timeout "$BIN_PATH" --debug)"
if [[ -z "$DEBUG_OUT" ]]; then
  echo "ERROR: --debug returned empty output" >&2
  exit 1
fi
if [[ "$DEBUG_OUT" == *"panicked at"* ]]; then
  echo "ERROR: panic detected in --debug output" >&2
  exit 1
fi
echo "  [OK] --debug ($(printf '%s\n' "$DEBUG_OUT" | wc -l | tr -d '[:space:]') lines)"

# 4. Negative CLI argument check (must fail cleanly with exit 2 and structured ErrorReport)
set +e
ERR_OUT="$(run_with_timeout "$BIN_PATH" --invalid-smoke-flag 2>&1 >/dev/null)"
ERR_CODE=$?
set -e
if [[ "$ERR_CODE" -ne 2 ]]; then
  echo "ERROR: expected exit code 2 for unknown flag, got ${ERR_CODE}" >&2
  exit 1
fi
if [[ -z "$ERR_OUT" || "$ERR_OUT" == *"panicked at"* ]]; then
  echo "ERROR: invalid error output for unknown flag: ${ERR_OUT}" >&2
  exit 1
fi
echo "  [OK] invalid flag rejected cleanly (exit=${ERR_CODE})"

# 5. System & Display profile smoke check (enabled automatically once task 024 adds --system-info)
if [[ "$HELP_OUT" == *"--system-info"* ]]; then
  SYS_OUT="$(run_with_timeout "$BIN_PATH" --system-info --debug)"
  if [[ -z "$SYS_OUT" || "$SYS_OUT" == *"panicked at"* ]]; then
    echo "ERROR: --system-info --debug produced invalid output" >&2
    exit 1
  fi
  echo "  [OK] --system-info --debug ($(printf '%s\n' "$SYS_OUT" | wc -l | tr -d '[:space:]') lines)"
fi

# 6. Local-host environment matrix (valid/leaking/invalid apps + all available local servers)
if [[ -x "${ROOT_DIR}/scripts/local-matrix.sh" ]]; then
  "${ROOT_DIR}/scripts/local-matrix.sh"
fi

echo "  Smoke checks passed."
