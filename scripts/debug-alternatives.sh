#!/usr/bin/env bash
set -uo pipefail

# Optional debug-only registry, checker, and installer for Linux reference CLI
# tools used to compare display-inspector outputs (task 030 / 031).
#
# These packages are NEVER required to build, test, run, or package
# display-inspector (.deb). Missing or unavailable packages are normal on
# minimal servers and older distributions such as Astra Linux 1.7.

# Single source of truth registry:
#   group|package|binaries|compares_with
DEBUG_ALTERNATIVES=(
  "core-debug|xrestop|xrestop|XRes counts & pixmap_bytes"
  "core-debug|x11-utils|xdpyinfo,xlsclients,xlsatoms,xwininfo,xprop,xkill|server info, client list, window tree, geometry, WM_CLASS/_NET_WM_PID"
  "core-debug|x11-xserver-utils|xrandr,xset,xauth|monitors, preferred mode, DPMS, xauth cookies"
  "core-debug|lsof|lsof|open FDs, X11/Wayland sockets, inherited descriptors"
  "core-debug|mesa-utils|glxinfo,eglinfo|OpenGL/EGL renderer, vendor, GL version"
  "extra-debug|libdrm-tests|modetest|DRM/KMS connectors, modes, DPMS"
  "extra-debug|drm-info|drm_info|DRM/KMS capabilities tree & drivers"
  "extra-debug|wayland-utils|wayland-info|Wayland protocols & outputs"
  "extra-debug|xtrace|xtrace|X11 protocol Create*/Free* trace"
  "extra-debug|wmctrl|wmctrl|EWMH window list & WM metadata"
  "extra-debug|xdotool|xdotool|window search, classes & geometry"
  "extra-debug|vulkan-tools|vulkaninfo|GPU/Vulkan ICD devices & capabilities"
)

MODE="check"
GROUP_FILTER="all"
STRICT=0
DRY_RUN=0
ASCII_MODE=0
USE_COLOR=1

if [[ -n "${NO_COLOR:-}" || ! -t 1 ]]; then
  USE_COLOR=0
fi

usage() {
  cat <<'EOF'
Usage: scripts/debug-alternatives.sh [COMMAND] [OPTIONS]

Optional debug-only manager for reference Linux CLI tools used to compare
display-inspector outputs. These tools are NOT required for builds or .deb.

Commands:
  --check           Inspect installed/missing/unavailable tools (default)
  --list            Print the tool registry in machine-readable pipe format
  --install         Install available missing packages via apt-get

Options:
  --group core|all  Select tool group (default: all)
  --strict          With --check, exit 1 if any selected package is not OK
  --dry-run         With --install, print the apt-get plan without running sudo
  --ascii           Use ASCII-only borders/separators (implies no color)
  -h, --help        Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check)
      MODE="check"
      shift
      ;;
    --list)
      MODE="list"
      shift
      ;;
    --install)
      MODE="install"
      shift
      ;;
    --group)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --group requires an argument (core|all)" >&2
        exit 2
      fi
      GROUP_FILTER="$2"
      shift 2
      ;;
    --group=*)
      GROUP_FILTER="${1#--group=}"
      shift
      ;;
    --strict)
      STRICT=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --ascii)
      ASCII_MODE=1
      USE_COLOR=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$GROUP_FILTER" in
  core|core-debug)
    GROUP_FILTER="core"
    ;;
  all)
    ;;
  *)
    echo "ERROR: invalid --group value '$GROUP_FILTER' (expected 'core' or 'all')" >&2
    exit 2
    ;;
esac

matches_group() {
  local entry_group="$1"
  if [[ "$GROUP_FILTER" == "all" ]]; then
    return 0
  fi
  [[ "$entry_group" == "core-debug" ]]
}

colorize_status() {
  local status="$1"
  local padded
  padded="$(printf '%-11s' "$status")"
  if [[ "$USE_COLOR" -eq 0 ]]; then
    printf '%s' "$padded"
    return 0
  fi
  case "$status" in
    OK)
      printf '\033[32m%s\033[0m' "$padded"
      ;;
    MISSING)
      printf '\033[33m%s\033[0m' "$padded"
      ;;
    UNAVAILABLE)
      printf '\033[90m%s\033[0m' "$padded"
      ;;
    *)
      printf '%s' "$padded"
      ;;
  esac
}

package_installed_version() {
  local pkg="$1"
  local binaries="$2"
  if command -v dpkg-query >/dev/null 2>&1; then
    local status version
    status="$(dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null || true)"
    if [[ "$status" == "install ok installed" ]]; then
      version="$(dpkg-query -W -f='${Version}' "$pkg" 2>/dev/null || true)"
      printf '%s' "${version:-installed}"
      return 0
    fi
    return 1
  fi

  # Fallback on non-dpkg systems: check whether all listed binaries exist in PATH.
  local bin all_found=1
  IFS=',' read -r -a bin_arr <<< "$binaries"
  for bin in "${bin_arr[@]}"; do
    if ! command -v "$bin" >/dev/null 2>&1; then
      all_found=0
      break
    fi
  done
  if [[ "$all_found" -eq 1 ]]; then
    printf 'present'
    return 0
  fi
  return 1
}

package_available_in_apt() {
  local pkg="$1"
  if ! command -v apt-cache >/dev/null 2>&1; then
    return 1
  fi
  local show_out
  show_out="$(apt-cache show "$pkg" 2>/dev/null || true)"
  [[ -n "$show_out" ]] && printf '%s\n' "$show_out" | grep -q '^Package:'
}

probe_entry() {
  local pkg="$1"
  local binaries="$2"
  local ver=""
  if ver="$(package_installed_version "$pkg" "$binaries")"; then
    PROBE_STATUS="OK"
    PROBE_VERSION="$ver"
    return 0
  fi
  if package_available_in_apt "$pkg"; then
    PROBE_STATUS="MISSING"
    PROBE_VERSION="-"
  else
    PROBE_STATUS="UNAVAILABLE"
    PROBE_VERSION="-"
  fi
}

run_list() {
  local entry group pkg binaries compares
  for entry in "${DEBUG_ALTERNATIVES[@]}"; do
    IFS='|' read -r group pkg binaries compares <<< "$entry"
    if ! matches_group "$group"; then
      continue
    fi
    printf '%s|%s|%s|%s\n' "$group" "$pkg" "$binaries" "$compares"
  done
}

run_check() {
  local installed=0
  local missing=0
  local unavailable=0
  local sep_char="─"
  if [[ "$ASCII_MODE" -eq 1 ]]; then
    sep_char="-"
  fi

  local sep=""
  local i
  for ((i = 0; i < 118; i++)); do
    sep="${sep}${sep_char}"
  done

  printf '%-11s  %-18s  %-28s  %-11s  %-20s  %s\n' \
    "GROUP" "PACKAGE" "BINARIES" "STATUS" "VERSION" "COMPARES WITH"
  printf '%s\n' "$sep"

  local entry group pkg binaries compares bin_disp ver_disp
  for entry in "${DEBUG_ALTERNATIVES[@]}"; do
    IFS='|' read -r group pkg binaries compares <<< "$entry"
    if ! matches_group "$group"; then
      continue
    fi

    PROBE_STATUS=""
    PROBE_VERSION=""
    probe_entry "$pkg" "$binaries"

    case "$PROBE_STATUS" in
      OK) installed=$((installed + 1)) ;;
      MISSING) missing=$((missing + 1)) ;;
      UNAVAILABLE) unavailable=$((unavailable + 1)) ;;
    esac

    bin_disp="$binaries"
    if [[ "${#bin_disp}" -gt 28 ]]; then
      bin_disp="${bin_disp:0:25}..."
    fi

    ver_disp="$PROBE_VERSION"
    if [[ "${#ver_disp}" -gt 20 ]]; then
      ver_disp="${ver_disp:0:17}..."
    fi

    printf '%-11s  %-18s  %-28s  %s  %-20s  %s\n' \
      "$group" "$pkg" "$bin_disp" "$(colorize_status "$PROBE_STATUS")" "$ver_disp" "$compares"
  done

  printf '%s\n' "$sep"
  printf 'Installed: %d | Missing: %d | Unavailable in repo: %d\n' \
    "$installed" "$missing" "$unavailable"

  if [[ "$missing" -gt 0 ]]; then
    printf "Hint: run 'make install-debug-alternatives' (optional, debug-only; not required for build or .deb).\n"
  fi

  if [[ "$STRICT" -eq 1 && ( "$missing" -gt 0 || "$unavailable" -gt 0 ) ]]; then
    return 1
  fi
  return 0
}

run_install() {
  if ! command -v apt-get >/dev/null 2>&1 || ! command -v apt-cache >/dev/null 2>&1; then
    echo "INFO: apt-get / apt-cache not available on this OS; skipping optional debug-alternatives install."
    return 0
  fi

  local to_install=()
  local already_ok=()
  local skipped_unavail=()

  local entry group pkg binaries compares
  for entry in "${DEBUG_ALTERNATIVES[@]}"; do
    IFS='|' read -r group pkg binaries compares <<< "$entry"
    if ! matches_group "$group"; then
      continue
    fi

    PROBE_STATUS=""
    PROBE_VERSION=""
    probe_entry "$pkg" "$binaries"

    case "$PROBE_STATUS" in
      OK)
        already_ok+=("$pkg")
        ;;
      MISSING)
        to_install+=("$pkg")
        ;;
      UNAVAILABLE)
        skipped_unavail+=("$pkg")
        ;;
    esac
  done

  local sudo_prefix=()
  if [[ "$(id -u)" -ne 0 ]]; then
    sudo_prefix=(sudo)
  fi

  if [[ "${#already_ok[@]}" -gt 0 ]]; then
    printf 'Already installed (%d): %s\n' "${#already_ok[@]}" "${already_ok[*]}"
  fi
  if [[ "${#skipped_unavail[@]}" -gt 0 ]]; then
    printf 'Skipped (unavailable in apt repo, %d): %s\n' "${#skipped_unavail[@]}" "${skipped_unavail[*]}"
  fi

  if [[ "${#to_install[@]}" -eq 0 ]]; then
    echo "No missing available optional debug packages to install."
    if [[ "$DRY_RUN" -eq 0 ]]; then
      echo ""
      run_check
    fi
    return 0
  fi

  if [[ "$DRY_RUN" -eq 1 ]]; then
    echo "[DRY-RUN] Group: ${GROUP_FILTER}"
    printf '[DRY-RUN] Would run: %s apt-get update\n' "${sudo_prefix[*]:-(root)}"
    printf '[DRY-RUN] Would run: %s apt-get install -y --no-install-recommends %s\n' \
      "${sudo_prefix[*]:-(root)}" "${to_install[*]}"
    return 0
  fi

  if [[ "${#sudo_prefix[@]}" -gt 0 ]] && ! command -v sudo >/dev/null 2>&1; then
    echo "ERROR: root privileges or 'sudo' required to install apt packages." >&2
    return 1
  fi

  echo "Installing optional debug-only packages (${GROUP_FILTER}): ${to_install[*]}"
  "${sudo_prefix[@]}" apt-get update
  "${sudo_prefix[@]}" apt-get install -y --no-install-recommends "${to_install[@]}"
  echo ""
  run_check
}

case "$MODE" in
  list)
    run_list
    ;;
  check)
    run_check
    ;;
  install)
    run_install
    ;;
esac
