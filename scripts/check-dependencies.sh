#!/usr/bin/env bash
set -uo pipefail

# Environment check for display-inspector development dependencies.
# Reads APT_PACKAGES and CARGO_TOOLS from the environment when invoked via Make.

DEFAULT_APT_PACKAGES=(
  build-essential
  pkg-config
  make
  git
  curl
  ca-certificates
  dpkg-dev
  binutils
  xz-utils
  python3
  xvfb
  xauth
  libgl1-mesa-dri
  libx11-6
  libwayland-client0
  libxkbcommon0
  libegl1
  libgl1
  fonts-dejavu-core
  fonts-liberation
  shellcheck
  pre-commit
  lintian
  jq
  desktop-file-utils
  appstream
  zig
)

DEFAULT_CARGO_TOOLS=(cargo-zigbuild cargo-deny)

if [[ -n "${APT_PACKAGES:-}" ]]; then
  read -r -a APT_LIST <<< "${APT_PACKAGES}"
else
  APT_LIST=("${DEFAULT_APT_PACKAGES[@]}")
fi

if [[ -n "${CARGO_TOOLS:-}" ]]; then
  read -r -a CARGO_LIST <<< "${CARGO_TOOLS}"
else
  CARGO_LIST=("${DEFAULT_CARGO_TOOLS[@]}")
fi

OK_COUNT=0
WARN_COUNT=0
FAIL_COUNT=0

CARGO_BIN="${HOME}/.cargo/bin"

log_ok() {
  OK_COUNT=$((OK_COUNT + 1))
  printf '  [OK]   %-24s %s\n' "$1" "$2"
}

log_warn() {
  WARN_COUNT=$((WARN_COUNT + 1))
  printf '  [WARN] %-24s %s\n' "$1" "$2"
}

log_fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  printf '  [FAIL] %-24s %s\n' "$1" "$2"
}

log_info() {
  printf '  [INFO] %-24s %s\n' "$1" "$2"
}

section() {
  printf '\n== %s ==\n' "$1"
}

ver_ge() {
  # Returns 0 if version $1 >= $2 (numeric dot-separated comparison).
  local a="$1" b="$2"
  if command -v dpkg >/dev/null 2>&1; then
    dpkg --compare-versions "$a" ge "$b"
  else
    [[ "$(printf '%s\n%s\n' "$b" "$a" | sort -V | head -n1)" == "$b" ]]
  fi
}

first_line() {
  head -n 1 | tr -d '\r'
}

extract_semver() {
  grep -oE '[0-9]+\.[0-9]+(\.[0-9]+)?' | head -n 1
}

resolve_cargo_bin() {
  local name="$1"
  if command -v "$name" >/dev/null 2>&1; then
    command -v "$name"
    return 0
  fi
  if [[ -x "${CARGO_BIN}/${name}" ]]; then
    printf '%s\n' "${CARGO_BIN}/${name}"
    return 2
  fi
  return 1
}

check_cmd() {
  local label="$1"
  local cmd="$2"
  local ver_cmd="${3:-}"
  if ! command -v "$cmd" >/dev/null 2>&1; then
    log_fail "$label" "missing command '$cmd'"
    return 1
  fi
  local version="installed"
  if [[ -n "$ver_cmd" ]]; then
    version="$(eval "$ver_cmd" 2>&1 | first_line)"
  fi
  log_ok "$label" "$version"
  return 0
}

check_apt_pkg() {
  local pkg="$1"
  if ! command -v dpkg-query >/dev/null 2>&1; then
    log_warn "$pkg" "dpkg-query unavailable (cannot verify apt package)"
    return 0
  fi
  local status version
  status="$(dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null || true)"
  if [[ "$status" == "install ok installed" ]]; then
    version="$(dpkg-query -W -f='${Version}' "$pkg" 2>/dev/null || true)"
    log_ok "$pkg" "$version"
  else
    log_fail "$pkg" "not installed"
  fi
}

check_os() {
  section "OS & Environment"

  local os_id="unknown" os_ver="unknown" os_pretty="unknown"
  if [[ -r /etc/os-release ]]; then
    # shellcheck disable=SC1091
    source /etc/os-release
    os_id="${ID:-unknown}"
    os_ver="${VERSION_ID:-unknown}"
    os_pretty="${PRETTY_NAME:-${os_id} ${os_ver}}"
  fi

  case "${os_id}:${os_ver}" in
    ubuntu:26.04*|ubuntu:24.04*)
      log_ok "OS" "$os_pretty (supported target)"
      ;;
    astra:1.7*|astra:1.8*|debian:10*|debian:12*)
      log_ok "OS" "$os_pretty (supported target base)"
      ;;
    *)
      log_warn "OS" "$os_pretty (unverified; targets are Ubuntu 24.04/26.04 and Astra Linux 1.7/1.8)"
      ;;
  esac

  local arch kernel
  arch="$(uname -m)"
  kernel="$(uname -r)"
  case "$arch" in
    x86_64|aarch64|e2k)
      log_ok "Architecture" "$arch"
      ;;
    *)
      log_warn "Architecture" "$arch (primary targets: x86_64, aarch64, e2k)"
      ;;
  esac
  log_info "Kernel" "$kernel"

  if command -v ldd >/dev/null 2>&1; then
    local glibc_line glibc_ver
    glibc_line="$(ldd --version 2>&1 | first_line)"
    glibc_ver="$(printf '%s\n' "$glibc_line" | extract_semver || true)"
    if [[ -n "$glibc_ver" ]]; then
      if ver_ge "$glibc_ver" "2.28"; then
        if ver_ge "2.28" "$glibc_ver"; then
          log_ok "glibc" "$glibc_ver (matches Astra Linux 1.7 ABI <= 2.28)"
        else
          log_ok "glibc" "$glibc_ver (>= 2.28; use cargo-zigbuild or Debian 10 container for Astra 1.7 release .deb)"
        fi
      else
        log_fail "glibc" "$glibc_ver (requires >= 2.28)"
      fi
    else
      log_warn "glibc" "could not parse version from '$glibc_line'"
    fi
  else
    log_fail "glibc" "ldd not found"
  fi

  if command -v dpkg >/dev/null 2>&1; then
    local dpkg_ver
    dpkg_ver="$(dpkg --version 2>&1 | first_line)"
    log_ok "dpkg" "$dpkg_ver"
  else
    log_warn "dpkg" "not found (needed for .deb packaging)"
  fi

  if command -v dpkg-deb >/dev/null 2>&1; then
    if dpkg-deb --help 2>&1 | grep -qE '\bxz\b'; then
      log_ok "dpkg-deb -Zxz" "supported (required for Astra Linux 1.7 dpkg 1.19 compatibility)"
    else
      log_fail "dpkg-deb -Zxz" "xz compression support missing"
    fi
  fi

  if [[ -n "${DISPLAY:-}" ]]; then
    log_info "DISPLAY" "$DISPLAY"
  else
    log_info "DISPLAY" "unset (headless session; E2E tests will use Xvfb)"
  fi
  if [[ -n "${WAYLAND_DISPLAY:-}" ]]; then
    log_info "WAYLAND_DISPLAY" "$WAYLAND_DISPLAY"
  else
    log_info "WAYLAND_DISPLAY" "unset"
  fi
  if [[ -n "${XDG_SESSION_TYPE:-}" ]]; then
    log_info "XDG_SESSION_TYPE" "$XDG_SESSION_TYPE"
  fi
  if [[ -n "${XAUTHORITY:-}" ]]; then
    log_info "XAUTHORITY" "$XAUTHORITY"
  fi
}

check_rust() {
  section "Rust Toolchain"

  local path_warned=0
  local rustup_bin="" rustc_bin="" cargo_bin="" rc=0

  rustup_bin="$(resolve_cargo_bin rustup)" || rc=$?
  if [[ $rc -eq 0 ]]; then
    log_ok "rustup" "$("$rustup_bin" --version 2>&1 | first_line)"
  elif [[ $rc -eq 2 ]]; then
    log_warn "rustup" "$("$rustup_bin" --version 2>&1 | first_line) (not in PATH; run: source \"\$HOME/.cargo/env\")"
    path_warned=1
  else
    log_fail "rustup" "not installed"
  fi

  rc=0
  rustc_bin="$(resolve_cargo_bin rustc)" || rc=$?
  local rustc_ver=""
  if [[ $rc -eq 0 ]]; then
    local rustc_line
    rustc_line="$("$rustc_bin" --version 2>&1 | first_line)"
    rustc_ver="$(printf '%s\n' "$rustc_line" | extract_semver || true)"
    log_ok "rustc" "$rustc_line"
  elif [[ $rc -eq 2 ]]; then
    local rustc_line
    rustc_line="$("$rustc_bin" --version 2>&1 | first_line)"
    rustc_ver="$(printf '%s\n' "$rustc_line" | extract_semver || true)"
    if [[ $path_warned -eq 0 ]]; then
      log_warn "rustc" "$rustc_line (not in PATH; run: source \"\$HOME/.cargo/env\")"
      path_warned=1
    else
      log_warn "rustc" "$rustc_line (not in PATH)"
    fi
  else
    log_fail "rustc" "not installed"
  fi

  # Check Cargo.toml rust-version (MSRV) if Cargo.toml exists.
  if [[ -f Cargo.toml && -n "$rustc_ver" ]]; then
    local msrv
    msrv="$(sed -nE 's/^[[:space:]]*rust-version[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' Cargo.toml | head -n 1)"
    if [[ -n "$msrv" ]]; then
      if ver_ge "$rustc_ver" "$msrv"; then
        log_ok "MSRV (Cargo.toml)" "rustc $rustc_ver >= $msrv"
      else
        log_fail "MSRV (Cargo.toml)" "rustc $rustc_ver < required $msrv"
      fi
    fi
  elif [[ ! -f Cargo.toml ]]; then
    log_info "MSRV (Cargo.toml)" "not pinned yet (Cargo.toml added in task 003)"
  fi

  if [[ -f rust-toolchain.toml ]]; then
    local tc_channel
    tc_channel="$(sed -nE 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' rust-toolchain.toml | head -n 1)"
    if [[ -n "$tc_channel" ]]; then
      log_info "rust-toolchain.toml" "channel = $tc_channel"
    fi
  fi

  rc=0
  cargo_bin="$(resolve_cargo_bin cargo)" || rc=$?
  if [[ $rc -eq 0 ]]; then
    log_ok "cargo" "$("$cargo_bin" --version 2>&1 | first_line)"
  elif [[ $rc -eq 2 ]]; then
    log_warn "cargo" "$("$cargo_bin" --version 2>&1 | first_line) (not in PATH)"
  else
    log_fail "cargo" "not installed"
  fi

  # Check rustfmt and clippy components.
  local rustfmt_bin=""
  rc=0
  rustfmt_bin="$(resolve_cargo_bin rustfmt)" || rc=$?
  if [[ $rc -eq 0 ]]; then
    log_ok "rustfmt" "$("$rustfmt_bin" --version 2>&1 | first_line)"
  elif [[ $rc -eq 2 ]]; then
    log_warn "rustfmt" "$("$rustfmt_bin" --version 2>&1 | first_line) (not in PATH)"
  else
    log_fail "rustfmt" "not installed (run: rustup component add rustfmt)"
  fi

  local clippy_bin=""
  rc=0
  clippy_bin="$(resolve_cargo_bin cargo-clippy)" || rc=$?
  if [[ $rc -eq 0 ]]; then
    log_ok "clippy" "$("$clippy_bin" --version 2>&1 | first_line)"
  elif [[ $rc -eq 2 ]]; then
    log_warn "clippy" "$("$clippy_bin" --version 2>&1 | first_line) (not in PATH)"
  else
    log_fail "clippy" "not installed (run: rustup component add clippy)"
  fi

  if [[ -n "$rustup_bin" ]]; then
    local installed_components
    installed_components="$("$rustup_bin" component list --installed 2>/dev/null || true)"
    if ! printf '%s\n' "$installed_components" | grep -q '^rustfmt'; then
      log_fail "rustup:rustfmt" "component not installed"
    fi
    if ! printf '%s\n' "$installed_components" | grep -q '^clippy'; then
      log_fail "rustup:clippy" "component not installed"
    fi
  fi

  local tool
  for tool in "${CARGO_LIST[@]}"; do
    local tool_bin="" subcmd="" tool_ver=""
    subcmd="${tool#cargo-}"
    rc=0
    tool_bin="$(resolve_cargo_bin "$tool")" || rc=$?
    if [[ $rc -eq 0 || $rc -eq 2 ]]; then
      if tool_ver="$("$tool_bin" --version 2>/dev/null)"; then
        tool_ver="$(printf '%s\n' "$tool_ver" | first_line)"
      elif tool_ver="$("$tool_bin" "$subcmd" --version 2>/dev/null)"; then
        tool_ver="$(printf '%s\n' "$tool_ver" | first_line)"
      else
        tool_ver="installed"
      fi
      if [[ $rc -eq 0 ]]; then
        log_ok "$tool" "$tool_ver"
      else
        log_warn "$tool" "$tool_ver (not in PATH)"
      fi
    else
      log_fail "$tool" "not installed (run: cargo install $tool --locked)"
    fi
  done
}

check_packages() {
  section "System Packages (apt)"
  local pkg
  for pkg in "${APT_LIST[@]}"; do
    check_apt_pkg "$pkg"
  done
}

check_tools() {
  section "CLI Tools & Versions"
  check_cmd "gcc" "gcc" "gcc --version"
  check_cmd "g++" "g++" "g++ --version"
  check_cmd "pkg-config" "pkg-config" "pkg-config --version"
  check_cmd "make" "make" "make --version"
  check_cmd "git" "git" "git --version"
  check_cmd "curl" "curl" "curl --version | awk 'NR==1{print \$1, \$2}'"
  check_cmd "dpkg-deb" "dpkg-deb" "dpkg-deb --version"
  check_cmd "readelf" "readelf" "readelf --version"
  check_cmd "objdump" "objdump" "objdump --version"
  check_cmd "ar" "ar" "ar --version"
  check_cmd "xz" "xz" "xz --version"
  check_cmd "python3" "python3" "python3 --version"
  check_cmd "Xvfb" "Xvfb" "dpkg-query -W -f='xvfb \${Version}\n' xvfb 2>/dev/null || echo installed"
  check_cmd "xauth" "xauth" "xauth -V"
  check_cmd "shellcheck" "shellcheck" "shellcheck --version | sed -n '2p'"
  check_cmd "pre-commit" "pre-commit" "pre-commit --version"
  check_cmd "lintian" "lintian" "lintian --version"
  check_cmd "jq" "jq" "jq --version"
  check_cmd "desktop-file-validate" "desktop-file-validate" "desktop-file-validate --version"
  check_cmd "appstreamcli" "appstreamcli" "appstreamcli --version"
  check_cmd "zig" "zig" "zig version"
}

check_runtime_assets() {
  section "Runtime Assets (Fonts / GL)"

  if [[ -f /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf ]]; then
    log_ok "DejaVuSans.ttf" "present (Cyrillic fallback)"
  else
    log_fail "DejaVuSans.ttf" "missing (/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf)"
  fi

  if command -v fc-list >/dev/null 2>&1; then
    local ru_fonts
    ru_fonts="$(fc-list :lang=ru 2>/dev/null | wc -l | tr -d ' ')"
    if [[ "${ru_fonts:-0}" -gt 0 ]]; then
      log_ok "Cyrillic fonts" "${ru_fonts} font files detected via fc-list"
    else
      log_fail "Cyrillic fonts" "no :lang=ru fonts detected via fc-list"
    fi
  else
    log_info "fc-list" "not installed (skipped dynamic font query)"
  fi

  if find /usr/lib -maxdepth 4 -name 'swrast_dri.so' -o -name 'libgallium-*.so' 2>/dev/null | grep -q .; then
    log_ok "Mesa software GL" "DRI driver found (llvmpipe/software fallback ready)"
  else
    log_warn "Mesa software GL" "could not locate swrast_dri.so / libgallium-*.so under /usr/lib"
  fi
}

check_debug_alternatives() {
  section "Optional Debug Alternatives (comparison only)"

  if [[ ! -x ./scripts/debug-alternatives.sh ]]; then
    log_info "debug-alternatives" "scripts/debug-alternatives.sh not found (skipped)"
    return 0
  fi

  local summary
  summary="$(./scripts/debug-alternatives.sh --check --ascii 2>/dev/null | grep '^Installed:' || true)"
  if [[ -n "$summary" ]]; then
    printf '  [OPT]  %-24s %s\n' "comparison tools" "$summary"
    log_info "debug-alternatives" "run 'make check-debug-alternatives' or 'make install-debug-alternatives' (never required for build/.deb)"
  else
    log_info "debug-alternatives" "could not probe optional comparison tools"
  fi
}

check_os
check_rust
check_packages
check_tools
check_runtime_assets
check_debug_alternatives

section "Summary"
printf '  OK: %d | WARN: %d | FAIL: %d\n' "$OK_COUNT" "$WARN_COUNT" "$FAIL_COUNT"

if [[ "$FAIL_COUNT" -gt 0 ]]; then
  printf '\nMissing or incompatible dependencies found.\n'
  # shellcheck disable=SC2016
  printf 'Run: make install-dependencies && source "$HOME/.cargo/env"\n'
  exit 1
fi

printf '\nAll required development dependencies are installed.\n'
