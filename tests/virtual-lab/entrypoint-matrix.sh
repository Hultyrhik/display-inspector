#!/usr/bin/env bash
set -euo pipefail

# Shared container entrypoint for display-inspector Virtual Lab (task 027).
# Runs inside any virtual OS container (debian10, debian12, ubuntu24, ubuntu26)
# and exercises requested headless window servers with valid, leaking, and invalid
# test apps from task 026.

BIN="${DISPLAY_INSPECTOR_BIN:-/workspace/bin/display-inspector}"
OS_TAG="${VIRTUAL_OS_TAG:-unknown-os}"
SERVERS_CSV="${VIRTUAL_SERVERS:-headless,xvfb,xorg-dummy,xvnc,wayland-weston}"
LOG_DIR="${VIRTUAL_LOG_DIR:-/tmp/virtual-lab-logs}"
DEBUG_MODE="${VIRTUAL_DEBUG:-0}"
XORG_CONF="/opt/virtual-lab/xorg-dummy.conf"

mkdir -p "$LOG_DIR"
RUNTIME_DIR="/tmp/runtime-lab-$$"
mkdir -p "$RUNTIME_DIR"
chmod 0700 "$RUNTIME_DIR"

PIDS=()
cleanup() {
  local pid
  for pid in "${PIDS[@]:-}"; do
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  rm -rf "$RUNTIME_DIR"
}
trap cleanup EXIT

if [[ ! -x "$BIN" ]]; then
  echo "ERROR: display-inspector binary not executable at ${BIN}" >&2
  exit 1
fi

wait_for_x_socket() {
  local dnum="$1"
  local pid="$2"
  local sock="/tmp/.X11-unix/X${dnum}"
  local tries=0
  while [[ "$tries" -lt 60 ]]; do
    if [[ -S "$sock" ]]; then
      return 0
    fi
    if ! kill -0 "$pid" 2>/dev/null; then
      return 1
    fi
    sleep 0.05
    tries=$((tries + 1))
  done
  return 1
}

run_x11_fixture_suite() {
  local display="$1"
  local log_file="$2"
  local label="$3"

  {
    echo "=== [${OS_TAG} / ${label}] --system-info --debug ==="
    DISPLAY="$display" XDG_SESSION_TYPE=x11 "$BIN" --system-info --debug

    echo "=== [${OS_TAG} / ${label}] --probe-display --debug ==="
    DISPLAY="$display" XDG_SESSION_TYPE=x11 "$BIN" --probe-display --debug

    echo "=== [${OS_TAG} / ${label}] healthy-steady ==="
    "$BIN" test-app --display "$display" --scenario healthy-steady --hold-ms 25

    echo "=== [${OS_TAG} / ${label}] healthy-sawtooth ==="
    "$BIN" test-app --display "$display" --scenario healthy-sawtooth --count 4 --hold-ms 15 --step-delay-ms 2

    echo "=== [${OS_TAG} / ${label}] leak-orphan-retain + verify + cleanup ==="
    local orphan_out orphan_xid probe_out
    orphan_out="$("$BIN" test-app --display "$display" --scenario leak-orphan-retain --count 8 --pixmap-size 32x32)"
    echo "$orphan_out"
    orphan_xid="$(printf '%s\n' "$orphan_out" | sed -n 's/.*client_id=\(0x[0-9a-fA-F]*\).*/\1/p' | head -n 1)"
    probe_out="$(DISPLAY="$display" "$BIN" --probe-display)"
    echo "$probe_out"
    if [[ -z "$orphan_xid" || "$probe_out" != *"$orphan_xid"* || "$probe_out" != *"ORPHANED"* ]]; then
      echo "ERROR: OrphanedLeak not detected for ${orphan_xid:-<missing>}" >&2
      return 1
    fi
    "$BIN" test-app --display "$display" --cleanup-xid "$orphan_xid"

    echo "=== [${OS_TAG} / ${label}] invalid-metadata-spoof & invalid-churn-abort ==="
    "$BIN" test-app --display "$display" --scenario invalid-metadata-spoof --hold-ms 20
    "$BIN" test-app --display "$display" --scenario invalid-churn-abort --count 8
    DISPLAY="$display" "$BIN" --probe-display
  } >"$log_file" 2>&1
}

RESULTS=()
FAILS=0

record() {
  local srv="$1"
  local status="$2"
  local detail="$3"
  RESULTS+=("${OS_TAG}|${srv}|${status}|${detail}")
  if [[ "$status" == "FAIL" ]]; then
    FAILS=$((FAILS + 1))
  fi
}

IFS=',' read -r -a REQUESTED_SERVERS <<< "$SERVERS_CSV"

for server in "${REQUESTED_SERVERS[@]}"; do
  case "$server" in
    headless)
      log="${LOG_DIR}/${OS_TAG}-headless.log"
      if {
        env -u DISPLAY -u WAYLAND_DISPLAY -u XAUTHORITY XDG_SESSION_TYPE=tty "$BIN" --version
        env -u DISPLAY -u WAYLAND_DISPLAY -u XAUTHORITY XDG_SESSION_TYPE=tty "$BIN" --system-info --debug
        "$BIN" test-app --scenario invalid-blackhole-socket --hold-ms 150
      } >"$log" 2>&1; then
        record "headless" "PASS" "0-display system-info + blackhole timeout verified"
      else
        record "headless" "FAIL" "headless check failed (see ${log})"
      fi
      ;;

    xvfb)
      log="${LOG_DIR}/${OS_TAG}-xvfb.log"
      if ! command -v Xvfb >/dev/null 2>&1; then
        record "xvfb" "SKIP" "Xvfb not installed in image"
        continue
      fi
      Xvfb :50 -screen 0 800x600x24 -nolisten tcp -noreset >"${LOG_DIR}/${OS_TAG}-xvfb-server.log" 2>&1 &
      pid=$!
      PIDS+=("$pid")
      if wait_for_x_socket 50 "$pid"; then
        if run_x11_fixture_suite ":50" "$log" "xvfb"; then
          record "xvfb" "PASS" "valid + orphan leak + invalid apps passed on :50"
        else
          record "xvfb" "FAIL" "fixture suite failed on Xvfb :50 (see ${log})"
        fi
      else
        record "xvfb" "FAIL" "Xvfb failed to start"
      fi
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      ;;

    xorg-dummy)
      log="${LOG_DIR}/${OS_TAG}-xorg-dummy.log"
      if ! command -v Xorg >/dev/null 2>&1 || [[ ! -f "$XORG_CONF" ]]; then
        record "xorg-dummy" "SKIP" "Xorg or xorg-dummy.conf missing in image"
        continue
      fi
      Xorg :51 -noreset -nolisten tcp -logfile "${LOG_DIR}/${OS_TAG}-xorg-server.log" -config "$XORG_CONF" >/dev/null 2>&1 &
      pid=$!
      PIDS+=("$pid")
      if wait_for_x_socket 51 "$pid"; then
        if run_x11_fixture_suite ":51" "$log" "xorg-dummy"; then
          record "xorg-dummy" "PASS" "real Xorg + dummy driver passed on :51"
        else
          record "xorg-dummy" "FAIL" "fixture suite failed on Xorg :51 (see ${log})"
        fi
      else
        record "xorg-dummy" "SKIP" "Xorg dummy could not start unprivileged in container runtime"
      fi
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      ;;

    xvnc)
      log="${LOG_DIR}/${OS_TAG}-xvnc.log"
      if ! command -v Xvnc >/dev/null 2>&1; then
        record "xvnc" "SKIP" "Xvnc not installed in image"
        continue
      fi
      Xvnc :52 -SecurityTypes None -localhost -geometry 800x600 -depth 24 >"${LOG_DIR}/${OS_TAG}-xvnc-server.log" 2>&1 &
      pid=$!
      PIDS+=("$pid")
      if wait_for_x_socket 52 "$pid"; then
        if run_x11_fixture_suite ":52" "$log" "xvnc"; then
          record "xvnc" "PASS" "Xvnc passed on :52"
        else
          record "xvnc" "FAIL" "fixture suite failed on Xvnc :52 (see ${log})"
        fi
      else
        record "xvnc" "SKIP" "Xvnc failed to bind :52"
      fi
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      ;;

    wayland-weston)
      log="${LOG_DIR}/${OS_TAG}-wayland-weston.log"
      if ! command -v weston >/dev/null 2>&1; then
        record "wayland-weston" "SKIP" "weston not installed in image (e.g. minimal debian10)"
        continue
      fi
      wl_sock="wayland-lab-0"
      XDG_RUNTIME_DIR="$RUNTIME_DIR" weston --backend=headless-backend.so --use-pixman --xwayland --socket="$wl_sock" >"${LOG_DIR}/${OS_TAG}-weston-server.log" 2>&1 &
      pid=$!
      PIDS+=("$pid")
      tries=0
      while [[ "$tries" -lt 60 && ! -S "${RUNTIME_DIR}/${wl_sock}" ]]; do
        if ! kill -0 "$pid" 2>/dev/null; then
          break
        fi
        sleep 0.05
        tries=$((tries + 1))
      done
      if [[ -S "${RUNTIME_DIR}/${wl_sock}" ]]; then
        if XDG_RUNTIME_DIR="$RUNTIME_DIR" WAYLAND_DISPLAY="$wl_sock" XDG_SESSION_TYPE=wayland "$BIN" --system-info --debug >"$log" 2>&1; then
          # Also probe XWayland socket if Weston spawned one!
          xw_sock="$(find /tmp/.X11-unix -maxdepth 1 -type s -name 'X*' 2>/dev/null | head -n 1 || true)"
          if [[ -n "$xw_sock" ]]; then
            xw_disp=":$(basename "$xw_sock" | sed 's/^X//')"
            if run_x11_fixture_suite "$xw_disp" "${LOG_DIR}/${OS_TAG}-xwayland.log" "xwayland"; then
              record "wayland-weston" "PASS" "Weston headless (${wl_sock}) + XWayland (${xw_disp}) passed"
            else
              record "wayland-weston" "FAIL" "Weston OK but XWayland (${xw_disp}) fixture suite failed"
            fi
          else
            record "wayland-weston" "PASS" "Weston headless (${wl_sock}) verified (XWayland on-demand idle)"
          fi
        else
          record "wayland-weston" "FAIL" "--system-info failed under Weston headless"
        fi
      else
        record "wayland-weston" "SKIP" "Weston headless did not create ${wl_sock}"
      fi
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      ;;

    *)
      record "$server" "FAIL" "unknown virtual server '${server}'"
      ;;
  esac
done

echo ""
printf "%-12s %-16s %-6s %s\n" "OS" "SERVER" "STATUS" "DETAILS"
printf "%-12s %-16s %-6s %s\n" "------------" "----------------" "------" "--------------------------------------------------"
for row in "${RESULTS[@]}"; do
  IFS='|' read -r o s st d <<< "$row"
  printf "%-12s %-16s %-6s %s\n" "$o" "$s" "$st" "$d"
done

if [[ "$DEBUG_MODE" -eq 1 && "$FAILS" -gt 0 ]]; then
  echo "--- Failing logs ---" >&2
  tail -n 40 "${LOG_DIR}"/*.log >&2 || true
fi

if [[ "$FAILS" -gt 0 ]]; then
  exit 1
fi
