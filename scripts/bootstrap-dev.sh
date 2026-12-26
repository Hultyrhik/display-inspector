#!/usr/bin/env bash
set -euo pipefail

# Idempotent developer environment bootstrap checker for display-inspector.
# Supports Ubuntu 24.04/26.04 and Astra Linux 1.7/1.8.

INSTALL_RUSTUP=0
if [[ "${1:-}" == "--install-rustup" ]]; then
  INSTALL_RUSTUP=1
elif [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<'EOF'
Usage: ./scripts/bootstrap-dev.sh [--install-rustup]

Checks Rust toolchain (rustc, cargo, rustfmt, clippy) and key system tools
(dpkg-deb, Xvfb, pre-commit, shellcheck) idempotently and prints exact install
commands for anything missing. Pass --install-rustup to install rustup in
your user directory without sudo when it is missing.
EOF
  exit 0
elif [[ -n "${1:-}" ]]; then
  printf 'Unknown option: %s\n' "$1" >&2
  exit 2
fi

CARGO_BIN="${HOME}/.cargo/bin"
if [[ -d "${CARGO_BIN}" && ":${PATH}:" != *":${CARGO_BIN}:"* ]]; then
  export PATH="${CARGO_BIN}:${PATH}"
fi

MISSING_RUST=0
MISSING_TOOLS=()

report_ok() {
  printf '  [OK]   %-16s %s\n' "$1" "$2"
}

report_miss() {
  printf '  [MISS] %-16s %s\n' "$1" "$2"
}

printf '== Checking Rust toolchain ==\n'
if command -v rustup >/dev/null 2>&1; then
  report_ok "rustup" "$(rustup --version 2>&1 | head -n 1)"
else
  report_miss "rustup" "not found in PATH or ${CARGO_BIN}"
  MISSING_RUST=1
fi

for tool in rustc cargo; do
  if command -v "$tool" >/dev/null 2>&1; then
    report_ok "$tool" "$("$tool" --version 2>&1 | head -n 1)"
  else
    report_miss "$tool" "not found"
    MISSING_RUST=1
  fi
done

if command -v rustfmt >/dev/null 2>&1; then
  report_ok "rustfmt" "$(rustfmt --version 2>&1 | head -n 1)"
else
  report_miss "rustfmt" "missing (rustup component add rustfmt)"
  MISSING_RUST=1
fi

if command -v cargo >/dev/null 2>&1 && cargo clippy --version >/dev/null 2>&1; then
  report_ok "clippy" "$(cargo clippy --version 2>&1 | head -n 1)"
else
  report_miss "clippy" "missing (rustup component add clippy)"
  MISSING_RUST=1
fi

if [[ "$MISSING_RUST" -ne 0 && "$INSTALL_RUSTUP" -eq 1 ]]; then
  if ! command -v curl >/dev/null 2>&1; then
    printf '\nCannot install rustup automatically: curl is missing.\n' >&2
    exit 1
  fi
  printf '\nInstalling rustup into user environment...\n'
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --component rustfmt,clippy
  export PATH="${CARGO_BIN}:${PATH}"
  rustup component add rustfmt clippy
  MISSING_RUST=0
fi

printf '\n== Checking system dev/test tools ==\n'
check_sys() {
  local label="$1"
  local bin="$2"
  local pkg="$3"
  if command -v "$bin" >/dev/null 2>&1; then
    report_ok "$label" "$(command -v "$bin")"
  else
    report_miss "$label" "install package: $pkg"
    MISSING_TOOLS+=("$pkg")
  fi
}

check_sys "dpkg-deb" "dpkg-deb" "dpkg-dev"
check_sys "Xvfb" "Xvfb" "xvfb"
check_sys "pre-commit" "pre-commit" "pre-commit"
check_sys "shellcheck" "shellcheck" "shellcheck"
check_sys "python3" "python3" "python3"

if [[ "$MISSING_RUST" -eq 0 && "${#MISSING_TOOLS[@]}" -eq 0 ]]; then
  printf '\nEnvironment is ready. Next step: make install-hooks && ./scripts/check.sh\n'
  exit 0
fi

printf '\n== Remediation commands ==\n'
if [[ "${#MISSING_TOOLS[@]}" -gt 0 ]]; then
  printf '  sudo apt-get update && sudo apt-get install -y %s\n' "${MISSING_TOOLS[*]}"
fi
if [[ "$MISSING_RUST" -ne 0 ]]; then
  printf '  ./scripts/bootstrap-dev.sh --install-rustup\n'
  # shellcheck disable=SC2016
  printf '  # or: curl --proto '\''=https'\'' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --component rustfmt,clippy\n'
  printf '  rustup component add rustfmt clippy\n'
fi
printf '\nFor the full dependency audit, run: make check-dependencies\n'
exit 1
