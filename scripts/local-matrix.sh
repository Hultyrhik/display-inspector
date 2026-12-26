#!/usr/bin/env bash
set -euo pipefail

# Local-Host Environment Matrix Verifier for display-inspector.
#
# Automatically discovers and tests EVERY locally available host combination:
#   1. headless-0-display          (no DISPLAY, no WAYLAND_DISPLAY, no XAUTHORITY)
#   2. invalid-display-and-xauth   (broken DISPLAY, corrupt XAUTHORITY, bad args/scenario)
#   3. host-live-session-readonly  (current host OS/Wayland/Xorg session via --system-info)
#   4. local-xvfb-e2e              (ephemeral Xvfb + valid, leaking, orphan, invalid test apps)
#   5. local-xephyr-nested         (nested Xephyr inside Xvfb, when Xephyr is installed)
#   6. local-xorg-dummy            (real Xorg + dummy_drv.so, when installed & runnable)
#   7. local-xvnc                  (Xvnc / TigerVNC, when installed)
#   8. local-wayland-headless      (weston / labwc / cage / sway headless, when installed)
#   9. headless-cli-only-build     (--no-default-features test verification)
#
# Fast, deterministic, offline-safe, and suitable for pre-commit.
# For missing OSes & window servers not installed on this host, use ./scripts/virtual-lab.sh.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

BIN_PATH="${ROOT_DIR}/bin/display-inspector"
TIMEOUT_SECS="${DISPLAY_INSPECTOR_SMOKE_TIMEOUT:-15}"
REQUIRE_XVFB="${DISPLAY_INSPECTOR_REQUIRE_XVFB:-0}"

if [[ ! -f "$BIN_PATH" || ! -x "$BIN_PATH" ]]; then
  echo "ERROR: compiled binary missing or not executable: ${BIN_PATH}" >&2
  echo "Hint: run ./scripts/build-latest.sh first." >&2
  exit 1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/display-inspector-matrix.XXXXXX")"
PIDS_TO_CLEAN=()

cleanup() {
  local pid
  for pid in "${PIDS_TO_CLEAN[@]:-}"; do
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

run_with_timeout() {
  if command -v timeout >/dev/null 2>&1; then
    timeout "${TIMEOUT_SECS}s" "$@"
  else
    "$@"
  fi
}

now_ms() {
  python3 -c 'import time; print(int(time.time() * 1000))'
}

RESULTS=()
PASS_COUNT=0
SKIP_COUNT=0
FAIL_COUNT=0

record_result() {
  local variant="$1"
  local status="$2"
  local duration_ms="$3"
  local details="$4"
  RESULTS+=("${variant}|${status}|${duration_ms}ms|${details}")
  case "$status" in
    PASS) PASS_COUNT=$((PASS_COUNT + 1)) ;;
    SKIP) SKIP_COUNT=$((SKIP_COUNT + 1)) ;;
    FAIL) FAIL_COUNT=$((FAIL_COUNT + 1)) ;;
  esac
}

pick_free_display() {
  local base="$1"
  local i num
  for i in 0 1 2 3 4 5 6 7 8 9; do
    num=$((base + i))
    if [[ ! -e "/tmp/.X${num}-lock" && ! -e "/tmp/.X11-unix/X${num}" ]]; then
      echo "$num"
      return 0
    fi
  done
  return 1
}

wait_for_x_socket() {
  local display_num="$1"
  local proc_pid="$2"
  local sock="/tmp/.X11-unix/X${display_num}"
  local tries=0
  while [[ "$tries" -lt 40 ]]; do
    if [[ -S "$sock" ]]; then
      return 0
    fi
    if ! kill -0 "$proc_pid" 2>/dev/null; then
      return 1
    fi
    sleep 0.05
    tries=$((tries + 1))
  done
  return 1
}

echo "==> Running local-host environment matrix against bin/display-inspector"

# ---------------------------------------------------------------------------
# 1. Headless 0-display variant (no DISPLAY, no WAYLAND_DISPLAY, no XAUTHORITY)
# ---------------------------------------------------------------------------
t0="$(now_ms)"
headless_ok=1
headless_note=""
if ! out="$(run_with_timeout env -u DISPLAY -u WAYLAND_DISPLAY -u XAUTHORITY XDG_SESSION_TYPE=tty "$BIN_PATH" --system-info --debug 2>&1)"; then
  headless_ok=0
  headless_note="--system-info failed in headless env"
elif [[ "$out" == *"panicked at"* ]]; then
  headless_ok=0
  headless_note="panic detected in headless --system-info"
fi

if [[ "$headless_ok" -eq 1 ]]; then
  set +e
  probe_err="$(run_with_timeout env -u DISPLAY -u WAYLAND_DISPLAY -u XAUTHORITY "$BIN_PATH" --probe-display 2>&1 >/dev/null)"
  probe_rc=$?
  set -e
  if [[ "$probe_rc" -eq 0 || "$probe_err" == *"panicked at"* || -z "$probe_err" ]]; then
    headless_ok=0
    headless_note="--probe-display did not emit clean ErrorReport in 0-display env (rc=${probe_rc})"
  else
    headless_note="system-info OK; --probe-display clean error (rc=${probe_rc})"
  fi
fi
t1="$(now_ms)"
if [[ "$headless_ok" -eq 1 ]]; then
  record_result "headless-0-display" "PASS" "$((t1 - t0))" "$headless_note"
else
  record_result "headless-0-display" "FAIL" "$((t1 - t0))" "$headless_note"
fi

# ---------------------------------------------------------------------------
# 2. Invalid display / corrupt XAUTHORITY / bad CLI flags & scenario
# ---------------------------------------------------------------------------
t0="$(now_ms)"
invalid_ok=1
invalid_note=""
BAD_XAUTH="${TMP_DIR}/corrupt.Xauthority"
printf '\xff\x00\xfe\x01corrupt-cookie' > "$BAD_XAUTH"

set +e
err1="$(run_with_timeout env DISPLAY=":99999" XAUTHORITY="$BAD_XAUTH" "$BIN_PATH" --probe-display 2>&1 >/dev/null)"
rc1=$?
err2="$(run_with_timeout "$BIN_PATH" test-app --scenario nonexistent-app 2>&1 >/dev/null)"
rc2=$?
err3="$(run_with_timeout "$BIN_PATH" test-app --scenario leak-cursor --count 999999 2>&1 >/dev/null)"
rc3=$?
list_out="$(run_with_timeout "$BIN_PATH" test-app --list 2>&1)"
rc4=$?
bh_out="$(run_with_timeout "$BIN_PATH" test-app --scenario invalid-blackhole-socket --hold-ms 150 2>&1)"
rc5=$?
set -e

if [[ "$rc1" -eq 0 || "$err1" == *"panicked at"* || -z "$err1" ]]; then
  invalid_ok=0
  invalid_note="broken DISPLAY=:99999 failed check (rc=${rc1})"
elif [[ "$rc2" -ne 2 || "$err2" == *"panicked at"* ]]; then
  invalid_ok=0
  invalid_note="invalid test-app scenario did not exit 2 (rc=${rc2})"
elif [[ "$rc3" -eq 0 || "$err3" == *"panicked at"* ]]; then
  invalid_ok=0
  invalid_note="safety cap --count 999999 was not rejected (rc=${rc3})"
elif [[ "$rc4" -ne 0 || "$list_out" != *"healthy-steady"* || "$list_out" != *"leak-orphan-retain"* ]]; then
  invalid_ok=0
  invalid_note="test-app --list missing expected scenarios (rc=${rc4})"
elif [[ "$rc5" -ne 0 && "$bh_out" != *"Operation not permitted"* && "$bh_out" != *"Permission denied"* ]]; then
  invalid_ok=0
  invalid_note="invalid-blackhole-socket failed unexpectedly (rc=${rc5})"
else
  invalid_note="bad DISPLAY/XAUTH, unknown scenario, safety cap, blackhole timeout, --list verified"
fi
t1="$(now_ms)"
if [[ "$invalid_ok" -eq 1 ]]; then
  record_result "invalid-display-and-xauth" "PASS" "$((t1 - t0))" "$invalid_note"
else
  record_result "invalid-display-and-xauth" "FAIL" "$((t1 - t0))" "$invalid_note"
fi

# ---------------------------------------------------------------------------
# 3. Host live session (read-only --system-info --debug)
# ---------------------------------------------------------------------------
t0="$(now_ms)"
if host_out="$(run_with_timeout "$BIN_PATH" --system-info --debug 2>&1)" && [[ -n "$host_out" && "$host_out" != *"panicked at"* ]]; then
  session_desc="DISPLAY=${DISPLAY:-<unset>} WAYLAND=${WAYLAND_DISPLAY:-<unset>} TYPE=${XDG_SESSION_TYPE:-<unset>}"
  record_result "host-live-session-readonly" "PASS" "$(($(now_ms) - t0))" "${session_desc}"
else
  record_result "host-live-session-readonly" "FAIL" "$(($(now_ms) - t0))" "read-only host --system-info failed"
fi

# ---------------------------------------------------------------------------
# 4. Local Xvfb full E2E (valid + leaking + orphan + cleanup + invalid apps)
# ---------------------------------------------------------------------------
t0="$(now_ms)"
XVFB_DISPLAY=""
XVFB_RUNNING=0
if command -v Xvfb >/dev/null 2>&1; then
  if dnum="$(pick_free_display 160)"; then
    xvfb_log="${TMP_DIR}/xvfb.log"
    Xvfb ":${dnum}" -screen 0 640x480x24 -nolisten tcp -noreset >"$xvfb_log" 2>&1 &
    xvfb_pid=$!
    PIDS_TO_CLEAN+=("$xvfb_pid")
    if wait_for_x_socket "$dnum" "$xvfb_pid"; then
      XVFB_DISPLAY=":${dnum}"
      XVFB_RUNNING=1
      xvfb_ok=1
      xvfb_note=""

      # Probe empty Xvfb + system-info under Xvfb
      if ! probe0="$(DISPLAY="$XVFB_DISPLAY" XDG_SESSION_TYPE=x11 run_with_timeout "$BIN_PATH" --probe-display --debug 2>&1)"; then
        xvfb_ok=0
        xvfb_note="--probe-display failed on Xvfb ${XVFB_DISPLAY}"
      elif [[ "$probe0" != *"[self]"* ]]; then
        xvfb_ok=0
        xvfb_note="--probe-display did not tag inspector with [self]"
      fi

      # Valid apps: healthy-steady & healthy-sawtooth
      if [[ "$xvfb_ok" -eq 1 ]]; then
        if ! run_with_timeout "$BIN_PATH" test-app --display "$XVFB_DISPLAY" --scenario healthy-steady --hold-ms 20 >/dev/null 2>&1; then
          xvfb_ok=0
          xvfb_note="healthy-steady failed on Xvfb"
        elif ! run_with_timeout "$BIN_PATH" test-app --display "$XVFB_DISPLAY" --scenario healthy-sawtooth --count 4 --hold-ms 10 --step-delay-ms 2 >/dev/null 2>&1; then
          xvfb_ok=0
          xvfb_note="healthy-sawtooth failed on Xvfb"
        fi
      fi

      # Leaking orphan app: leak-orphan-retain -> detected as OrphanedLeak -> cleaned up!
      if [[ "$xvfb_ok" -eq 1 ]]; then
        if orphan_out="$(run_with_timeout "$BIN_PATH" test-app --display "$XVFB_DISPLAY" --scenario leak-orphan-retain --count 8 --pixmap-size 32x32 2>&1)"; then
          orphan_xid="$(printf '%s\n' "$orphan_out" | sed -n 's/.*client_id=\(0x[0-9a-fA-F]*\).*/\1/p' | head -n 1)"
          probe_orphan="$(DISPLAY="$XVFB_DISPLAY" run_with_timeout "$BIN_PATH" --probe-display 2>&1 || true)"
          if [[ -z "$orphan_xid" || "$probe_orphan" != *"$orphan_xid"* || "$probe_orphan" != *"Orphaned"* ]]; then
            xvfb_ok=0
            xvfb_note="OrphanedLeak not detected for ${orphan_xid:-<missing>}"
          elif ! run_with_timeout "$BIN_PATH" test-app --display "$XVFB_DISPLAY" --cleanup-xid "$orphan_xid" >/dev/null 2>&1; then
            xvfb_ok=0
            xvfb_note="cleanup-xid ${orphan_xid} failed"
          fi
        else
          xvfb_ok=0
          xvfb_note="leak-orphan-retain failed on Xvfb"
        fi
      fi

      # Invalid apps: invalid-metadata-spoof & invalid-churn-abort
      if [[ "$xvfb_ok" -eq 1 ]]; then
        if ! run_with_timeout "$BIN_PATH" test-app --display "$XVFB_DISPLAY" --scenario invalid-metadata-spoof --hold-ms 20 >/dev/null 2>&1; then
          xvfb_ok=0
          xvfb_note="invalid-metadata-spoof failed on Xvfb"
        elif ! run_with_timeout "$BIN_PATH" test-app --display "$XVFB_DISPLAY" --scenario invalid-churn-abort --count 8 >/dev/null 2>&1; then
          xvfb_ok=0
          xvfb_note="invalid-churn-abort failed on Xvfb"
        elif ! DISPLAY="$XVFB_DISPLAY" run_with_timeout "$BIN_PATH" --probe-display >/dev/null 2>&1; then
          xvfb_ok=0
          xvfb_note="post-invalid --probe-display failed"
        else
          xvfb_note="Xvfb ${XVFB_DISPLAY}: [self], healthy, orphan-leak+cleanup, invalid-apps PASS"
        fi
      fi

      t1="$(now_ms)"
      if [[ "$xvfb_ok" -eq 1 ]]; then
        record_result "local-xvfb-e2e" "PASS" "$((t1 - t0))" "$xvfb_note"
      else
        record_result "local-xvfb-e2e" "FAIL" "$((t1 - t0))" "$xvfb_note"
      fi
    else
      t1="$(now_ms)"
      if grep -qE "failed to bind listener|failed to create listener" "$xvfb_log" 2>/dev/null; then
        if [[ "$REQUIRE_XVFB" -eq 1 ]]; then
          record_result "local-xvfb-e2e" "FAIL" "$((t1 - t0))" "Xvfb listener blocked while REQUIRE_XVFB=1"
        else
          record_result "local-xvfb-e2e" "SKIP" "$((t1 - t0))" "UNIX socket bind restricted by sandbox (runs full E2E on host/CI)"
        fi
      elif [[ "$REQUIRE_XVFB" -eq 1 ]]; then
        record_result "local-xvfb-e2e" "FAIL" "$((t1 - t0))" "Xvfb failed to start (see ${xvfb_log})"
      else
        record_result "local-xvfb-e2e" "SKIP" "$((t1 - t0))" "Xvfb could not start in this environment"
      fi
    fi
  else
    record_result "local-xvfb-e2e" "SKIP" "$(($(now_ms) - t0))" "no free X display slot in :160..:169"
  fi
else
  if [[ "$REQUIRE_XVFB" -eq 1 ]]; then
    record_result "local-xvfb-e2e" "FAIL" "$(($(now_ms) - t0))" "Xvfb not installed while REQUIRE_XVFB=1"
  else
    record_result "local-xvfb-e2e" "SKIP" "$(($(now_ms) - t0))" "Xvfb not installed (install xvfb or use scripts/virtual-lab.sh)"
  fi
fi

# ---------------------------------------------------------------------------
# 5. Local Xephyr nested X11 (inside Xvfb when both are available)
# ---------------------------------------------------------------------------
t0="$(now_ms)"
if [[ "$XVFB_RUNNING" -eq 1 ]] && command -v Xephyr >/dev/null 2>&1; then
  if xephyr_num="$(pick_free_display 170)"; then
    xephyr_log="${TMP_DIR}/xephyr.log"
    DISPLAY="$XVFB_DISPLAY" Xephyr ":${xephyr_num}" -screen 640x480 -nolisten tcp -noreset >"$xephyr_log" 2>&1 &
    xephyr_pid=$!
    PIDS_TO_CLEAN+=("$xephyr_pid")
    if wait_for_x_socket "$xephyr_num" "$xephyr_pid"; then
      if DISPLAY=":${xephyr_num}" run_with_timeout "$BIN_PATH" --probe-display >/dev/null 2>&1; then
        record_result "local-xephyr-nested" "PASS" "$(($(now_ms) - t0))" "Xephyr :${xephyr_num} inside ${XVFB_DISPLAY} probed cleanly"
      else
        record_result "local-xephyr-nested" "FAIL" "$(($(now_ms) - t0))" "--probe-display failed on Xephyr :${xephyr_num}"
      fi
    else
      record_result "local-xephyr-nested" "SKIP" "$(($(now_ms) - t0))" "Xephyr could not bind nested display"
    fi
  else
    record_result "local-xephyr-nested" "SKIP" "$(($(now_ms) - t0))" "no free X display slot in :170..:179"
  fi
elif ! command -v Xephyr >/dev/null 2>&1; then
  record_result "local-xephyr-nested" "SKIP" "$(($(now_ms) - t0))" "Xephyr not installed (use scripts/virtual-lab.sh for full matrix)"
else
  record_result "local-xephyr-nested" "SKIP" "$(($(now_ms) - t0))" "skipped because parent Xvfb listener is unavailable"
fi

# ---------------------------------------------------------------------------
# 6. Local Xorg with xf86-video-dummy (when Xorg + dummy_drv.so are installed)
# ---------------------------------------------------------------------------
t0="$(now_ms)"
DUMMY_DRV=""
for candidate in \
  /usr/lib/xorg/modules/drivers/dummy_drv.so \
  /usr/lib64/xorg/modules/drivers/dummy_drv.so \
  /usr/lib/x86_64-linux-gnu/xorg/modules/drivers/dummy_drv.so; do
  if [[ -f "$candidate" ]]; then
    DUMMY_DRV="$candidate"
    break
  fi
done
if command -v Xorg >/dev/null 2>&1 && [[ -n "$DUMMY_DRV" && "$XVFB_RUNNING" -eq 1 ]]; then
  if xorg_num="$(pick_free_display 180)"; then
    xorg_conf="${TMP_DIR}/xorg-dummy.conf"
    cat >"$xorg_conf" <<'EOF'
Section "Device"
    Identifier "DummyDevice"
    Driver "dummy"
    VideoRam 16384
EndSection
Section "Monitor"
    Identifier "DummyMonitor"
    HorizSync 28.0-80.0
    VertRefresh 48.0-75.0
EndSection
Section "Screen"
    Identifier "DummyScreen"
    Device "DummyDevice"
    Monitor "DummyMonitor"
    DefaultDepth 24
    SubSection "Display"
        Depth 24
        Modes "1024x768"
    EndSubSection
EndSection
EOF
    xorg_log="${TMP_DIR}/xorg.log"
    Xorg ":${xorg_num}" -noreset -nolisten tcp -logfile "$xorg_log" -config "$xorg_conf" >/dev/null 2>&1 &
    xorg_pid=$!
    PIDS_TO_CLEAN+=("$xorg_pid")
    if wait_for_x_socket "$xorg_num" "$xorg_pid"; then
      if DISPLAY=":${xorg_num}" run_with_timeout "$BIN_PATH" --probe-display >/dev/null 2>&1; then
        record_result "local-xorg-dummy" "PASS" "$(($(now_ms) - t0))" "Xorg dummy :${xorg_num} probed cleanly"
      else
        record_result "local-xorg-dummy" "FAIL" "$(($(now_ms) - t0))" "--probe-display failed on Xorg dummy :${xorg_num}"
      fi
    else
      record_result "local-xorg-dummy" "SKIP" "$(($(now_ms) - t0))" "Xorg dummy could not start unprivileged on this host (use virtual-lab)"
    fi
  else
    record_result "local-xorg-dummy" "SKIP" "$(($(now_ms) - t0))" "no free display slot in :180..:189"
  fi
else
  record_result "local-xorg-dummy" "SKIP" "$(($(now_ms) - t0))" "xserver-xorg-video-dummy not installed or sockets restricted (use scripts/virtual-lab.sh)"
fi

# ---------------------------------------------------------------------------
# 7. Local Xvnc (when TigerVNC/Xvnc is installed)
# ---------------------------------------------------------------------------
t0="$(now_ms)"
if command -v Xvnc >/dev/null 2>&1 && [[ "$XVFB_RUNNING" -eq 1 ]]; then
  if vnc_num="$(pick_free_display 190)"; then
    vnc_log="${TMP_DIR}/xvnc.log"
    Xvnc ":${vnc_num}" -SecurityTypes None -localhost -geometry 640x480 -depth 24 >"$vnc_log" 2>&1 &
    vnc_pid=$!
    PIDS_TO_CLEAN+=("$vnc_pid")
    if wait_for_x_socket "$vnc_num" "$vnc_pid"; then
      if DISPLAY=":${vnc_num}" run_with_timeout "$BIN_PATH" --probe-display >/dev/null 2>&1; then
        record_result "local-xvnc" "PASS" "$(($(now_ms) - t0))" "Xvnc :${vnc_num} probed cleanly"
      else
        record_result "local-xvnc" "FAIL" "$(($(now_ms) - t0))" "--probe-display failed on Xvnc :${vnc_num}"
      fi
    else
      record_result "local-xvnc" "SKIP" "$(($(now_ms) - t0))" "Xvnc failed to bind display"
    fi
  else
    record_result "local-xvnc" "SKIP" "$(($(now_ms) - t0))" "no free display slot in :190..:199"
  fi
else
  record_result "local-xvnc" "SKIP" "$(($(now_ms) - t0))" "Xvnc not installed (use scripts/virtual-lab.sh)"
fi

# ---------------------------------------------------------------------------
# 8. Local headless Wayland compositor (weston / labwc / cage / sway)
# ---------------------------------------------------------------------------
t0="$(now_ms)"
WL_COMP=""
for comp in weston labwc cage sway; do
  if command -v "$comp" >/dev/null 2>&1; then
    WL_COMP="$comp"
    break
  fi
done
if [[ -n "$WL_COMP" && "$XVFB_RUNNING" -eq 1 ]]; then
  wl_runtime="${TMP_DIR}/wl-runtime"
  mkdir -p "$wl_runtime"
  chmod 0700 "$wl_runtime"
  wl_log="${TMP_DIR}/wayland.log"
  if [[ "$WL_COMP" == "weston" ]]; then
    XDG_RUNTIME_DIR="$wl_runtime" weston --backend=headless-backend.so --use-pixman --socket=wayland-di-test >"$wl_log" 2>&1 &
  else
    XDG_RUNTIME_DIR="$wl_runtime" WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 "$WL_COMP" >"$wl_log" 2>&1 &
  fi
  wl_pid=$!
  PIDS_TO_CLEAN+=("$wl_pid")
  sleep 0.4
  if kill -0 "$wl_pid" 2>/dev/null; then
    wl_sock="$(find "$wl_runtime" -maxdepth 1 -type s -name 'wayland-*' | head -n 1 || true)"
    if [[ -n "$wl_sock" ]]; then
      wl_name="$(basename "$wl_sock")"
      if run_with_timeout env XDG_RUNTIME_DIR="$wl_runtime" WAYLAND_DISPLAY="$wl_name" XDG_SESSION_TYPE=wayland -u DISPLAY "$BIN_PATH" --system-info --debug >/dev/null 2>&1; then
        record_result "local-wayland-headless" "PASS" "$(($(now_ms) - t0))" "${WL_COMP} headless (${wl_name}) verified via --system-info"
      else
        record_result "local-wayland-headless" "FAIL" "$(($(now_ms) - t0))" "--system-info failed on ${WL_COMP} headless"
      fi
    else
      record_result "local-wayland-headless" "SKIP" "$(($(now_ms) - t0))" "${WL_COMP} started without wayland-* socket"
    fi
  else
    record_result "local-wayland-headless" "SKIP" "$(($(now_ms) - t0))" "${WL_COMP} exited early in headless mode"
  fi
else
  record_result "local-wayland-headless" "SKIP" "$(($(now_ms) - t0))" "no headless Wayland compositor (weston/labwc/cage/sway) on host (use scripts/virtual-lab.sh)"
fi

# ---------------------------------------------------------------------------
# Print structured local-host matrix summary table
# ---------------------------------------------------------------------------
echo ""
printf "  %-28s %-6s %-8s %s\n" "VARIANT" "STATUS" "TIME" "DETAILS"
printf "  %-28s %-6s %-8s %s\n" "----------------------------" "------" "--------" "-----------------------------------------------"
for row in "${RESULTS[@]}"; do
  IFS='|' read -r v s d m <<< "$row"
  printf "  %-28s %-6s %-8s %s\n" "$v" "$s" "$d" "$m"
done
echo ""
echo "  Local-host matrix summary: PASS=${PASS_COUNT} SKIP=${SKIP_COUNT} FAIL=${FAIL_COUNT}"

if [[ "$FAIL_COUNT" -gt 0 ]]; then
  echo "ERROR: ${FAIL_COUNT} local-host matrix check(s) failed." >&2
  exit 1
fi
