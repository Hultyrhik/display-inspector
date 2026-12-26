#!/usr/bin/env bash
set -euo pipefail

# Unified Docker / Podman Virtual OS & Window Server Lab for display-inspector (task 027).
#
# Launches missing target OSes (debian10 ≈ Astra 1.7, debian12 ≈ Astra 1.8, ubuntu24, ubuntu26)
# and virtual headless window servers (headless, xvfb, xorg-dummy, xvnc, wayland-weston)
# completely unprivileged (no --privileged, no physical GPU/monitor required).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

LAB_DIR="${ROOT_DIR}/tests/virtual-lab"
BIN_PATH="${ROOT_DIR}/bin/display-inspector"
OS_FILTER="all"
SERVER_FILTER="all"
ENGINE=""
DRY_RUN=0
DEBUG_MODE=0
KEEP_LOGS=""

ALL_OSES=("debian10" "debian12" "ubuntu24" "ubuntu26")
ALL_SERVERS=("headless" "xvfb" "xorg-dummy" "xvnc" "wayland-weston")

usage() {
  cat <<'EOF'
Usage: ./scripts/virtual-lab.sh [OPTIONS]

Run display-inspector test matrix across virtual OSes and headless window servers
(Xorg dummy, Xvfb, Xvnc, Weston headless Wayland + XWayland) inside Docker or Podman.

Options:
  --os <NAME|all>       Target OS: debian10, debian12, ubuntu24, ubuntu26, or all (default: all)
  --server <NAME|all>   Server(s): headless, xvfb, xorg-dummy, xvnc, wayland-weston, or all
                        (comma-separated list supported, default: all)
  --engine <docker|podman>  Force container runtime (default: auto-detect)
  --binary <PATH>       Path to compiled binary (default: bin/display-inspector)
  --keep-logs <DIR>     Persist container & window server logs into DIR
  --dry-run             Validate Dockerfiles/configs and print execution matrix without daemon
  --debug               Show verbose commands and failure log tails
  -h, --help            Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --os)
      OS_FILTER="${2:-}"
      shift 2
      ;;
    --server)
      SERVER_FILTER="${2:-}"
      shift 2
      ;;
    --engine)
      ENGINE="${2:-}"
      shift 2
      ;;
    --binary)
      BIN_PATH="${2:-}"
      shift 2
      ;;
    --keep-logs)
      KEEP_LOGS="${2:-}"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --debug)
      DEBUG_MODE=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument to virtual-lab.sh: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

validate_lab_files() {
  local missing=0
  for req in \
    "${LAB_DIR}/xorg-dummy.conf" \
    "${LAB_DIR}/entrypoint-matrix.sh" \
    "${LAB_DIR}/Dockerfile.debian10" \
    "${LAB_DIR}/Dockerfile.debian12" \
    "${LAB_DIR}/Dockerfile.ubuntu24" \
    "${LAB_DIR}/Dockerfile.ubuntu26"; do
    if [[ ! -f "$req" ]]; then
      echo "ERROR: required virtual-lab file missing: ${req}" >&2
      missing=1
    fi
  done

  # Validate xorg-dummy.conf core sections
  for sec in 'Section "Device"' 'Driver "dummy"' 'Section "Monitor"' 'Section "Screen"'; do
    if ! grep -qF "$sec" "${LAB_DIR}/xorg-dummy.conf"; then
      echo "ERROR: xorg-dummy.conf missing expected directive: ${sec}" >&2
      missing=1
    fi
  done

  if [[ "$missing" -ne 0 ]]; then
    exit 1
  fi
}

resolve_oses() {
  SELECTED_OSES=()
  if [[ "$OS_FILTER" == "all" ]]; then
    SELECTED_OSES=("${ALL_OSES[@]}")
    return
  fi
  local item valid
  IFS=',' read -r -a requested <<< "$OS_FILTER"
  for item in "${requested[@]}"; do
    valid=0
    for known in "${ALL_OSES[@]}"; do
      if [[ "$item" == "$known" ]]; then
        valid=1
        break
      fi
    done
    if [[ "$valid" -ne 1 ]]; then
      echo "ERROR: unknown --os '${item}' (supported: ${ALL_OSES[*]}, all)" >&2
      exit 2
    fi
    SELECTED_OSES+=("$item")
  done
}

resolve_servers() {
  if [[ "$SERVER_FILTER" == "all" ]]; then
    SERVERS_CSV="headless,xvfb,xorg-dummy,xvnc,wayland-weston"
    return
  fi
  local item valid
  IFS=',' read -r -a requested <<< "$SERVER_FILTER"
  for item in "${requested[@]}"; do
    valid=0
    for known in "${ALL_SERVERS[@]}"; do
      if [[ "$item" == "$known" ]]; then
        valid=1
        break
      fi
    done
    if [[ "$valid" -ne 1 ]]; then
      echo "ERROR: unknown --server '${item}' (supported: ${ALL_SERVERS[*]}, all)" >&2
      exit 2
    fi
  done
  SERVERS_CSV="$SERVER_FILTER"
}

detect_engine() {
  if [[ -n "$ENGINE" ]]; then
    if ! command -v "$ENGINE" >/dev/null 2>&1; then
      echo "ERROR: requested engine '${ENGINE}' not found in PATH." >&2
      exit 1
    fi
    return
  fi
  if command -v podman >/dev/null 2>&1 && podman info >/dev/null 2>&1; then
    ENGINE="podman"
  elif command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
    ENGINE="docker"
  elif command -v docker >/dev/null 2>&1; then
    ENGINE="docker"
  elif command -v podman >/dev/null 2>&1; then
    ENGINE="podman"
  else
    ENGINE="none"
  fi
}

validate_lab_files
resolve_oses
resolve_servers
detect_engine

echo "==> display-inspector Virtual Lab (OS x Window Server Matrix)"
echo "  Engine:   ${ENGINE}"
echo "  Binary:   ${BIN_PATH}"
echo "  OSes:     ${SELECTED_OSES[*]}"
echo "  Servers:  ${SERVERS_CSV}"
echo "  Dry-run:  ${DRY_RUN}"

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo ""
  printf "  %-10s %-26s %-42s\n" "OS" "DOCKERFILE" "SERVERS"
  printf "  %-10s %-26s %-42s\n" "----------" "--------------------------" "------------------------------------------"
  for os_name in "${SELECTED_OSES[@]}"; do
    srv_list="$SERVERS_CSV"
    if [[ "$os_name" == "debian10" ]]; then
      srv_list="${srv_list} (wayland-weston=SKIP on debian10)"
    fi
    printf "  %-10s %-26s %-42s\n" "$os_name" "tests/virtual-lab/Dockerfile.${os_name}" "$srv_list"
  done
  echo ""
  echo "  Dry-run validation passed (all Dockerfiles, xorg-dummy.conf, and entrypoint-matrix.sh verified)."
  exit 0
fi

if [[ "$ENGINE" == "none" ]]; then
  cat >&2 <<'EOF'
[E_CONFIG] What happened: Neither Docker nor Podman is installed on this host.
Probable cause: Container runtime is missing from PATH.
How to fix:
  - Install rootless Podman (`sudo apt-get install -y podman`) or Docker Engine.
  - Or run `./scripts/local-matrix.sh` to test all locally installed host window servers.
EOF
  exit 1
fi

if ! "$ENGINE" info >/dev/null 2>&1; then
  cat >&2 <<EOF
[E_IO] What happened: Container runtime '${ENGINE}' is installed, but its daemon/service is unreachable.
Probable cause: Docker daemon is stopped, user lacks docker group permission, or sandbox blocks container sockets.
How to fix:
  - For Docker: run 'sudo systemctl start docker' (or add your user to the 'docker' group).
  - For rootless Podman: run './scripts/virtual-lab.sh --engine podman'.
  - To validate config offline without a daemon: run './scripts/virtual-lab.sh --dry-run'.
EOF
  exit 1
fi

if [[ ! -x "$BIN_PATH" ]]; then
  echo "==> Binary not found at ${BIN_PATH}; building via ./scripts/build-latest.sh..."
  "${ROOT_DIR}/scripts/build-latest.sh"
fi

if [[ -n "$KEEP_LOGS" ]]; then
  mkdir -p "$KEEP_LOGS"
fi

FAIL_OSES=0
for os_name in "${SELECTED_OSES[@]}"; do
  dockerfile="${LAB_DIR}/Dockerfile.${os_name}"
  image_tag="display-inspector-vlab:${os_name}"
  echo ""
  echo "==> Building image ${image_tag} (${dockerfile})"
  "$ENGINE" build -f "$dockerfile" -t "$image_tag" "$LAB_DIR"

  run_args=(
    run --rm
    -e "VIRTUAL_OS_TAG=${os_name}"
    -e "VIRTUAL_SERVERS=${SERVERS_CSV}"
    -e "VIRTUAL_DEBUG=${DEBUG_MODE}"
    -e "DISPLAY_INSPECTOR_BIN=/workspace/bin/display-inspector"
    -v "${BIN_PATH}:/workspace/bin/display-inspector:ro"
  )
  if [[ -n "$KEEP_LOGS" ]]; then
    run_args+=(-v "$(cd "$KEEP_LOGS" && pwd):/tmp/virtual-lab-logs")
  fi

  echo "==> Running virtual-lab matrix inside ${image_tag} (unprivileged)"
  if ! "$ENGINE" "${run_args[@]}" "$image_tag"; then
    echo "FAIL: virtual-lab matrix failed for ${os_name}" >&2
    FAIL_OSES=$((FAIL_OSES + 1))
  fi
done

if [[ "$FAIL_OSES" -gt 0 ]]; then
  echo "ERROR: ${FAIL_OSES} virtual OS target(s) failed." >&2
  exit 1
fi

echo ""
echo "Virtual Lab matrix completed successfully for: ${SELECTED_OSES[*]}"
