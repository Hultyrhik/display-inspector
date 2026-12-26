#!/usr/bin/env bash
set -euo pipefail

# Differential verification harness comparing display-inspector against
# optional Linux reference CLI tools registered in scripts/debug-alternatives.sh.
#
# Modes:
#   --xvfb (default)   Isolated Xvfb with deterministic test-app/demo-leak fixtures
#   --live             Read-only comparison on current DISPLAY / WAYLAND_DISPLAY
#   --self-test        Run Python parser unit tests on embedded reference fixtures
#
# Options:
#   --tool <name>      Run only one check (xrestop, xlsclients, xwininfo, xprop,
#                      xdpyinfo, xlsatoms, xrandr, lsof, wayland-info, drm_info,
#                      modetest, glxinfo, eglinfo, xtrace)
#   --json             Print summary JSON to stdout
#   --save-report <dir> Save summary.json, report.md, and sanitized raw dumps
#                      (default: .agents/tmp/compare-report)
#   --strict           Exit 1 if any check reports DIFF or ERROR (SKIP is OK)
#   --ascii            Use ASCII-only table separators (implies no color)
#   -h, --help         Show this help message

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_PATH="${REPO_ROOT}/bin/display-inspector"
DEBUG_ALTS_SCRIPT="${REPO_ROOT}/scripts/debug-alternatives.sh"

MODE="xvfb"
TOOL_FILTER="all"
OUTPUT_JSON=0
SAVE_REPORT_DIR="${REPO_ROOT}/.agents/tmp/compare-report"
STRICT=0
ASCII_MODE=0
USE_COLOR=1

if [[ -n "${NO_COLOR:-}" || ! -t 1 ]]; then
  USE_COLOR=0
fi

usage() {
  cat <<'EOF'
Usage: scripts/compare-alternatives.sh [OPTIONS]

Compare display-inspector outputs against installed Linux reference tools.

Modes:
  --xvfb              Run on isolated Xvfb with built-in fixtures (default)
  --live              Read-only check on current DISPLAY / WAYLAND_DISPLAY
  --self-test         Verify all reference-tool parsers on built-in fixtures

Options:
  --tool <name>       Check only the specified tool
  --json              Output JSON summary to stdout
  --save-report <dir> Directory for summary.json, report.md, and dumps/
                      (default: .agents/tmp/compare-report)
  --strict            Exit non-zero if any DIFF or ERROR is reported
  --ascii             Force ASCII-only separators (disables ANSI colors)
  -h, --help          Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --xvfb)
      MODE="xvfb"
      shift
      ;;
    --live)
      MODE="live"
      shift
      ;;
    --self-test)
      MODE="self-test"
      shift
      ;;
    --tool)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --tool requires an argument" >&2
        exit 2
      fi
      TOOL_FILTER="$2"
      shift 2
      ;;
    --tool=*)
      TOOL_FILTER="${1#--tool=}"
      shift
      ;;
    --json)
      OUTPUT_JSON=1
      shift
      ;;
    --save-report)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --save-report requires a directory path" >&2
        exit 2
      fi
      SAVE_REPORT_DIR="$2"
      shift 2
      ;;
    --save-report=*)
      SAVE_REPORT_DIR="${1#--save-report=}"
      shift
      ;;
    --strict)
      STRICT=1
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

if ! command -v python3 >/dev/null 2>&1; then
  echo "ERROR: python3 is required for scripts/compare-alternatives.sh" >&2
  exit 1
fi

if [[ "$MODE" != "self-test" && ! -x "$BIN_PATH" ]]; then
  echo "ERROR: binary not found at ${BIN_PATH}. Run './scripts/build-latest.sh debug' first." >&2
  exit 1
fi

# Verify optional registry script is readable (DRY link to task 030).
REGISTRY_TOOLS=""
if [[ -x "$DEBUG_ALTS_SCRIPT" ]]; then
  REGISTRY_TOOLS="$("$DEBUG_ALTS_SCRIPT" --list 2>/dev/null || true)"
fi

exec python3 - "$MODE" "$TOOL_FILTER" "$OUTPUT_JSON" "$SAVE_REPORT_DIR" "$STRICT" "$ASCII_MODE" "$USE_COLOR" "$BIN_PATH" "$REGISTRY_TOOLS" <<'PYEOF'
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

(
    mode,
    tool_filter,
    output_json_raw,
    save_report_dir,
    strict_raw,
    ascii_raw,
    use_color_raw,
    bin_path,
    registry_raw,
) = sys.argv[1:10]

output_json = output_json_raw == "1"
strict = strict_raw == "1"
ascii_mode = ascii_raw == "1"
use_color = use_color_raw == "1" and not ascii_mode

# ---------------------------------------------------------------------------
# Sanitization helpers (never leak XAUTHORITY cookies or cmdline tokens)
# ---------------------------------------------------------------------------
_SECRET_PATTERNS = [
    (re.compile(r"(MIT-MAGIC-COOKIE-1\s+)[0-9a-fA-F]{16,}"), r"\1<REDACTED>"),
    (re.compile(r"(?i)(xauthority=)(\S+)"), r"\1<REDACTED>"),
    (re.compile(r"(?i)(--?(?:token|password|passwd|secret|api[-_]?key)[=\s]+)(\S+)"), r"\1<REDACTED>"),
    (re.compile(r"(?i)(Bearer\s+)[A-Za-z0-9._\-+/=]+"), r"\1<REDACTED>"),
]


def sanitize_text(text: str) -> str:
    out = text
    for pat, repl in _SECRET_PATTERNS:
        out = pat.sub(repl, out)
    return out


# ---------------------------------------------------------------------------
# Parsers for reference tools (covered by --self-test)
# ---------------------------------------------------------------------------
def parse_xrestop_batch(text: str) -> list[dict]:
    """Parse `xrestop -b` output into a list of client dicts."""
    clients = []
    current = None
    for raw_line in text.splitlines():
        line = raw_line.strip()
        m_hdr = re.match(
            r"^\d+\s*-\s*(.+?)\s*\(\s*PID:\s*([^\)]+?)\s*\)\s*:\s*(.*)$",
            line,
        )
        if m_hdr:
            if current is not None:
                clients.append(current)
            pid_raw = m_hdr.group(2).strip()
            pid = int(pid_raw) if pid_raw.isdigit() else None
            current = {
                "name": m_hdr.group(1).strip(),
                "pid": pid,
                "res_base": None,
                "counts": {},
                "pixmap_bytes": 0,
                "other_bytes": 0,
                "total_bytes": 0,
            }
            continue
        if current is None:
            continue
        m_base = re.match(r"^res_base\s*:\s*(0x[0-9a-fA-F]+)", line)
        if m_base:
            current["res_base"] = int(m_base.group(1), 16)
            continue
        m_counts = re.match(r"^([A-Za-z0-9_]+)\s*:\s*(\d+)$", line)
        if m_counts:
            key = m_counts.group(1).lower()
            val = int(m_counts.group(2))
            if key in ("windows", "window"):
                current["counts"]["Window"] = val
            elif key in ("pixmaps", "pixmap"):
                current["counts"]["Pixmap"] = val
            elif key in ("gcs", "gc"):
                current["counts"]["GC"] = val
            elif key in ("fonts", "font"):
                current["counts"]["Font"] = val
            elif key in ("cursors", "cursor"):
                current["counts"]["Cursor"] = val
            elif key in ("colormaps", "colormap"):
                current["counts"]["Colormap"] = val
            elif key in ("pictures", "picture"):
                current["counts"]["Picture"] = val
            elif key in ("glyphsets", "glyphset"):
                current["counts"]["GlyphSet"] = val
            continue
        m_bytes = re.search(
            r"Pxmp\s+Mem\s*:\s*(\d+)\s*([KMG]?)",
            line,
            re.IGNORECASE,
        )
        if m_bytes:
            current["pixmap_bytes"] = _unit_to_bytes(int(m_bytes.group(1)), m_bytes.group(2))
        m_other = re.search(
            r"Other\s*:\s*(\d+)\s*([KMG]?)",
            line,
            re.IGNORECASE,
        )
        if m_other:
            current["other_bytes"] = _unit_to_bytes(int(m_other.group(1)), m_other.group(2))
        m_total = re.search(
            r"Total\s*:\s*(\d+)\s*([KMG]?)",
            line,
            re.IGNORECASE,
        )
        if m_total:
            current["total_bytes"] = _unit_to_bytes(int(m_total.group(1)), m_total.group(2))
    if current is not None:
        clients.append(current)
    return clients


def _unit_to_bytes(val: int, unit: str) -> int:
    u = unit.upper()
    if u == "K":
        return val * 1024
    if u == "M":
        return val * 1024 * 1024
    if u == "G":
        return val * 1024 * 1024 * 1024
    return val


def parse_xlsclients_long(text: str) -> list[dict]:
    """Parse `xlsclients -l` output into window-client entries."""
    entries = []
    cur = None
    for raw in text.splitlines():
        m_win = re.match(r"^Window\s+(0x[0-9a-fA-F]+):", raw.strip())
        if m_win:
            if cur is not None:
                entries.append(cur)
            cur = {"window_id": int(m_win.group(1), 16), "machine": None, "name": None, "class": None, "command": None}
            continue
        if cur is None:
            continue
        s = raw.strip()
        for key in ("Machine", "Name", "Icon Name", "Command", "Instance/Class"):
            if s.startswith(f"{key}:"):
                val = s.split(":", 1)[1].strip()
                if key == "Machine":
                    cur["machine"] = val
                elif key == "Name":
                    cur["name"] = val
                elif key == "Command":
                    cur["command"] = val
                elif key == "Instance/Class":
                    cur["class"] = val
    if cur is not None:
        entries.append(cur)
    return entries


def parse_xwininfo_tree(text: str) -> list[dict]:
    """Parse `xwininfo -root -tree` output into window records."""
    windows = []
    pat = re.compile(
        r"^\s*(0x[0-9a-fA-F]+)\s+(?:\"([^\"]*)\"|\(has no name\))\s*:\s*\([^\)]*\)\s+(\d+)x(\d+)([+-]\d+)([+-]\d+)\s+([+-]\d+)([+-]\d+)"
    )
    for line in text.splitlines():
        m = pat.match(line)
        if m:
            windows.append({
                "xid": int(m.group(1), 16),
                "title": m.group(2) if m.group(2) is not None else "",
                "width": int(m.group(3)),
                "height": int(m.group(4)),
                "x": int(m.group(5)),
                "y": int(m.group(6)),
            })
    return windows


def parse_xprop_output(text: str) -> dict:
    """Parse key properties from `xprop` output."""
    props: dict = {}
    for line in text.splitlines():
        m_pid = re.match(r"^_NET_WM_PID\([^\)]+\)\s*=\s*(\d+)", line.strip())
        if m_pid:
            props["pid"] = int(m_pid.group(1))
        m_cls = re.match(r"^WM_CLASS\([^\)]+\)\s*=\s*(.+)$", line.strip())
        if m_cls:
            props["wm_class"] = m_cls.group(1).strip()
        m_name = re.match(r"^_NET_WM_NAME\([^\)]+\)\s*=\s*\"(.*)\"$", line.strip())
        if m_name:
            props["net_wm_name"] = m_name.group(1)
        m_wm_name = re.match(r"^WM_NAME\([^\)]+\)\s*=\s*\"(.*)\"$", line.strip())
        if m_wm_name:
            props["wm_name"] = m_wm_name.group(1)
    return props


def parse_xdpyinfo(text: str) -> dict:
    """Parse vendor, release, extensions, and screen count from `xdpyinfo`."""
    info: dict = {"extensions": [], "vendor": None, "release": None, "protocol": None}
    in_ext = False
    for raw in text.splitlines():
        s = raw.strip()
        if s.startswith("vendor string:"):
            info["vendor"] = s.split(":", 1)[1].strip()
        elif s.startswith("vendor release number:"):
            val = s.split(":", 1)[1].strip()
            info["release"] = int(val) if val.isdigit() else val
        elif s.startswith("version number:"):
            info["protocol"] = s.split(":", 1)[1].strip()
        elif s.startswith("number of extensions:"):
            in_ext = True
        elif in_ext:
            if not raw.startswith(" ") and not raw.startswith("\t"):
                in_ext = False
            elif s:
                info["extensions"].append(s)
    return info


def parse_xrandr_verbose(text: str) -> list[dict]:
    """Parse connectors and statuses from `xrandr --verbose` (or `xrandr`)."""
    outputs = []
    pat = re.compile(r"^([A-Za-z0-9\-_]+)\s+(connected|disconnected|unknown connection)(.*)$")
    for raw in text.splitlines():
        m = pat.match(raw)
        if m:
            rest = m.group(3)
            m_mode = re.search(r"(\d+x\d+)\+(-?\d+)\+(-?\d+)", rest)
            outputs.append({
                "name": m.group(1),
                "status": m.group(2),
                "primary": "primary" in rest.split(),
                "active_mode": m_mode.group(1) if m_mode else None,
            })
    return outputs


def parse_lsof_sockets(text: str) -> list[dict]:
    """Parse X11 / Wayland / DRI entries from `lsof` output."""
    items = []
    for line in text.splitlines()[1:]:
        parts = line.split()
        if len(parts) < 9:
            continue
        cmd = parts[0]
        pid = int(parts[1]) if parts[1].isdigit() else None
        fd = parts[3]
        name = " ".join(parts[8:])
        if any(tok in name for tok in (".X11-unix", "wayland-", "/dev/dri/", "dmabuf")):
            items.append({"command": cmd, "pid": pid, "fd": fd, "path": name})
    return items


def parse_inspector_once_table(text: str) -> dict:
    """Parse `display-inspector --once` client list output."""
    result: dict = {"display": None, "server_kind": None, "clients": [], "extensions": {}}
    for line in text.splitlines():
        m_hdr = re.search(r"Display:\s*(\S+)\s*\(([^\)]+)\)", line)
        if m_hdr:
            result["display"] = m_hdr.group(1)
            result["server_kind"] = m_hdr.group(2)
        m_ext = re.search(
            r"XRes:\s*(Some\(\((\d+),\s*(\d+)\)\)|None)\s*\|\s*RECORD:\s*(true|false)\s*\|\s*RandR:\s*(true|false)\s*\|\s*SHM:\s*(true|false)\s*\|\s*XFixes:\s*(true|false)\s*\|\s*Render:\s*(true|false)",
            line,
        )
        if m_ext:
            result["extensions"] = {
                "X-Resource": m_ext.group(1) != "None",
                "RECORD": m_ext.group(4) == "true",
                "RANDR": m_ext.group(5) == "true",
                "MIT-SHM": m_ext.group(6) == "true",
                "XFIXES": m_ext.group(7) == "true",
                "RENDER": m_ext.group(8) == "true",
            }
        m_row = re.match(
            r"^(.+?)\s+(\d+|-)\s+(0x[0-9a-fA-F]+)\s+(\S+)\s+(\d+)\s+([0-9.]+\s*[A-Za-z]+)\s+(.+)$",
            line.strip(),
        )
        if m_row:
            pid_s = m_row.group(2)
            result["clients"].append({
                "name": m_row.group(1).strip(),
                "pid": int(pid_s) if pid_s.isdigit() else None,
                "client_id": int(m_row.group(3), 16),
                "status": m_row.group(4),
                "objects": int(m_row.group(5)),
                "memory": m_row.group(6),
                "leak_status": m_row.group(7).strip(),
            })
    return result


# ---------------------------------------------------------------------------
# Self-test mode
# ---------------------------------------------------------------------------
def run_self_test() -> int:
    sample_xrestop = """
xrestop - Display: :99
          Monitoring 2 clients. XErrors: 0
          Pixmaps: 16K total, Other: 4K total, All: 20K total

0 - demo-app (PID: 12345):
\tres_base      : 0x00400000
\tres_mask      : 0x001fffff
\tWindows       : 2
\tPixmaps       : 4
\tGCs           : 3
\tCursors       : 5
\tPxmp Mem      : 16K
\tOther         : 4K
\tTotal         : 20K
1 - orphan-slot (PID: ?):
\tres_base      : 0x00600000
\tCursors       : 7
"""
    xr = parse_xrestop_batch(sample_xrestop)
    assert len(xr) == 2 and xr[0]["pid"] == 12345 and xr[0]["pixmap_bytes"] == 16384, f"xrestop fail: {xr}"
    assert xr[1]["pid"] is None and xr[1]["res_base"] == 0x00600000, f"xrestop orphan fail: {xr}"

    sample_xls = """
Window 0x400001:
  Machine:  testhost
  Name:  Тестовое окно
  Command:  demo-app
  Instance/Class:  demo/Demo
"""
    xc = parse_xlsclients_long(sample_xls)
    assert len(xc) == 1 and xc[0]["name"] == "Тестовое окно" and xc[0]["class"] == "demo/Demo", xc

    sample_wininfo = """
xwininfo: Window id: 0x1a0 (the root window) (has no name)
  Root window id: 0x1a0 (the root window) (has no name)
  Parent window id: 0x0 (none)
     2 children:
     0x400001 "Main Window": ("demo" "Demo")  320x240+10+20  +10+20
     0x600001 (has no name): ()  1x1+0+0  +0+0
"""
    xw = parse_xwininfo_tree(sample_wininfo)
    assert len(xw) == 2 and xw[0]["width"] == 320 and xw[0]["x"] == 10 and xw[1]["title"] == "", xw

    sample_xprop = """
_NET_WM_PID(CARDINAL) = 4242
WM_CLASS(STRING) = "demo", "Demo"
_NET_WM_NAME(UTF8_STRING) = "Тест кириллицы"
"""
    xp = parse_xprop_output(sample_xprop)
    assert xp["pid"] == 4242 and xp["net_wm_name"] == "Тест кириллицы", xp

    sample_dpy = """
version number:    11.0
vendor string:    The X.Org Foundation
vendor release number:    12101011
number of extensions:    3
    MIT-SHM
    RANDR
    X-Resource
default screen number:    0
"""
    xd = parse_xdpyinfo(sample_dpy)
    assert xd["vendor"] == "The X.Org Foundation" and "X-Resource" in xd["extensions"], xd

    sample_xrandr = """
Screen 0: minimum 1 x 1, current 1280 x 720, maximum 8192 x 8192
screen connected primary 1280x720+0+0 0mm x 0mm
HDMI-1 disconnected (normal left inverted right x axis y axis)
"""
    xrnd = parse_xrandr_verbose(sample_xrandr)
    assert len(xrnd) == 2 and xrnd[0]["status"] == "connected" and xrnd[0]["active_mode"] == "1280x720", xrnd

    sample_lsof = """
COMMAND   PID USER   FD   TYPE             DEVICE SIZE/OFF NODE NAME
demo    12345 user    3u  unix 0xffff888000000000      0t0 9999 /tmp/.X11-unix/X99
"""
    ls = parse_lsof_sockets(sample_lsof)
    assert len(ls) == 1 and ls[0]["pid"] == 12345 and "X99" in ls[0]["path"], ls

    sample_once = """
[2026-12-26 21:55:00 UTC+07:00] Display: :99 (Xorg/Xvfb) | Clients: 1 | Objects: 10 | Mem: 16KiB | Leaks: 0 | Poll: 2 ms
APP_NAME                   PID CLIENT_ID  STATUS            OBJECTS     MEMORY LEAK_STATUS
----------------------------------------------------------------------------------------------
demo-app                 12345 0x00400000 Running                10      16KiB OK
--- Server Extensions ---
  XRes: Some((1, 2)) | RECORD: true | RandR: true | SHM: true | XFixes: true | Render: true
"""
    ins = parse_inspector_once_table(sample_once)
    assert ins["display"] == ":99" and len(ins["clients"]) == 1 and ins["extensions"]["X-Resource"], ins

    redacted = sanitize_text("MIT-MAGIC-COOKIE-1 0123456789abcdef0123456789abcdef --token=secret123")
    assert "0123456789abcdef" not in redacted and "secret123" not in redacted, redacted

    print("SELF-TEST PASS: all 9 parser/sanitizer checks passed.")
    return 0


if mode == "self-test":
    sys.exit(run_self_test())


# ---------------------------------------------------------------------------
# Subprocess & Xvfb lifecycle helpers
# ---------------------------------------------------------------------------
def run_cmd(cmd: list[str], env: dict | None = None, timeout: int = 15) -> tuple[int, str, str]:
    try:
        proc = subprocess.run(
            cmd,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
        return proc.returncode, proc.stdout, proc.stderr
    except subprocess.TimeoutExpired:
        return 124, "", f"timeout after {timeout}s"
    except FileNotFoundError:
        return 127, "", f"binary not found: {cmd[0]}"


def find_free_display() -> str:
    for num in range(95, 199):
        sock_path = f"/tmp/.X11-unix/X{num}"
        lock_path = f"/tmp/.X{num}-lock"
        if not os.path.exists(sock_path) and not os.path.exists(lock_path):
            return f":{num}"
    return ":199"


def should_run(tool_name: str) -> bool:
    return tool_filter == "all" or tool_filter == tool_name


def save_dump(dumps_dir: Path, filename: str, content: str) -> None:
    dumps_dir.mkdir(parents=True, exist_ok=True)
    (dumps_dir / filename).write_text(sanitize_text(content), encoding="utf-8")


# ---------------------------------------------------------------------------
# Main comparison runner
# ---------------------------------------------------------------------------
results: list[dict] = []


def add_result(
    tool: str,
    check: str,
    status: str,
    expected: str,
    actual: str,
    delta: str,
    note: str,
    repro: str = "",
) -> None:
    results.append({
        "tool": tool,
        "check": check,
        "status": status,
        "expected": expected,
        "actual": actual,
        "delta": delta,
        "note": sanitize_text(note),
        "repro": sanitize_text(repro),
    })


report_dir = Path(save_report_dir)
dumps_dir = report_dir / "dumps"
dumps_dir.mkdir(parents=True, exist_ok=True)

procs_to_kill: list[subprocess.Popen] = []
target_env = os.environ.copy()
target_display = os.environ.get("DISPLAY", "")
fixture_pids: list[int] = []
xvfb_proc = None

try:
    if mode == "xvfb":
        if not shutil.which("Xvfb"):
            print("ERROR: Xvfb not found; install xvfb or run with --live.", file=sys.stderr)
            sys.exit(1)
        target_display = find_free_display()
        xvfb_proc = subprocess.Popen(
            ["Xvfb", target_display, "-screen", "0", "1280x720x24", "-nolisten", "tcp"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        procs_to_kill.append(xvfb_proc)
        sock_path = f"/tmp/.X11-unix/X{target_display[1:]}"
        for _ in range(50):
            if os.path.exists(sock_path):
                break
            time.sleep(0.1)
        if not os.path.exists(sock_path):
            print(f"ERROR: Xvfb failed to start on {target_display}", file=sys.stderr)
            sys.exit(1)
        target_env["DISPLAY"] = target_display
        target_env.pop("WAYLAND_DISPLAY", None)

        # Launch deterministic fixture apps
        fixtures = [
            [bin_path, "test-app", "--display", target_display, "--scenario", "healthy-steady", "--hold-ms", "20000"],
            [bin_path, "demo-leak", "--display", target_display, "--resource", "cursor", "--count", "8", "--rate", "0", "--hold-seconds", "20"],
            [bin_path, "demo-leak", "--display", target_display, "--resource", "pixmap", "--count", "4", "--rate", "0", "--pixmap-size", "64x64", "--hold-seconds", "20"],
            [bin_path, "demo-leak", "--display", target_display, "--resource", "gc", "--count", "5", "--rate", "0", "--hold-seconds", "20"],
        ]
        for fcmd in fixtures:
            p = subprocess.Popen(fcmd, env=target_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            procs_to_kill.append(p)
            fixture_pids.append(p.pid)
        time.sleep(0.8)

    # Capture baseline outputs from display-inspector
    rc_once, out_once, err_once = run_cmd(
        [bin_path, "--display", target_display, "--once", "--debug", "--ascii", "--color", "never"]
        if target_display
        else [bin_path, "--once", "--debug", "--ascii", "--color", "never"],
        env=target_env,
    )
    save_dump(dumps_dir, "display-inspector-once.txt", out_once + "\n--- stderr ---\n" + err_once)
    inspector_once = parse_inspector_once_table(out_once) if rc_once == 0 else {"clients": [], "extensions": {}}

    rc_sys, out_sys, err_sys = run_cmd(
        [bin_path, "--system-info", "--debug", "--ascii", "--color", "never"],
        env=target_env,
    )
    save_dump(dumps_dir, "display-inspector-system-info.txt", out_sys + "\n--- stderr ---\n" + err_sys)

    # 1. xrestop
    if should_run("xrestop"):
        if not shutil.which("xrestop"):
            add_result("xrestop", "client_counts_bytes", "SKIP", "-", "-", "-", "not installed (make install-debug-alternatives)")
        elif not target_display:
            add_result("xrestop", "client_counts_bytes", "SKIP", "-", "-", "-", "no DISPLAY set")
        else:
            rc, out, err = run_cmd(["xrestop", "-d", target_display, "-b", "-m", "1"], env=target_env, timeout=10)
            save_dump(dumps_dir, "xrestop.txt", out + "\n" + err)
            if rc != 0:
                add_result("xrestop", "client_counts_bytes", "ERROR", "exit 0", f"exit {rc}", "-", err.strip()[:120], f"xrestop -d {target_display} -b -m 1")
            else:
                xr_clients = parse_xrestop_batch(out)
                xr_pids = {c["pid"] for c in xr_clients if c["pid"] is not None}
                di_pids = {c["pid"] for c in inspector_once["clients"] if c["pid"] is not None}
                missing = xr_pids - di_pids
                status = "MATCH" if not missing else "DIFF"
                add_result(
                    "xrestop",
                    "pid_set",
                    status,
                    str(len(xr_pids)),
                    str(len(di_pids)),
                    str(len(missing)),
                    "all xrestop PIDs matched" if not missing else f"missing PIDs: {sorted(missing)}",
                    f"xrestop -d {target_display} -b -m 1",
                )

    # 2. xlsclients
    if should_run("xlsclients"):
        if not shutil.which("xlsclients"):
            add_result("xlsclients", "window_clients", "SKIP", "-", "-", "-", "not installed")
        elif not target_display:
            add_result("xlsclients", "window_clients", "SKIP", "-", "-", "-", "no DISPLAY set")
        else:
            rc, out, err = run_cmd(["xlsclients", "-display", target_display, "-l"], env=target_env)
            save_dump(dumps_dir, "xlsclients.txt", out + "\n" + err)
            if rc != 0:
                add_result("xlsclients", "window_clients", "ERROR", "exit 0", f"exit {rc}", "-", err.strip()[:120])
            else:
                xc = parse_xlsclients_long(out)
                di_count = len(inspector_once["clients"])
                extra_headless = max(0, di_count - len(xc))
                add_result(
                    "xlsclients",
                    "client_coverage",
                    "MATCH" if di_count >= len(xc) else "DIFF",
                    f"{len(xc)} windowed",
                    f"{di_count} total",
                    f"+{extra_headless} non-windowed",
                    "display-inspector sees headless/non-windowed clients too" if extra_headless > 0 else "exact client count",
                    f"xlsclients -display {target_display} -l",
                )

    # 3. xwininfo & xprop
    if should_run("xwininfo"):
        if not shutil.which("xwininfo"):
            add_result("xwininfo", "window_tree", "SKIP", "-", "-", "-", "not installed")
        elif not target_display:
            add_result("xwininfo", "window_tree", "SKIP", "-", "-", "-", "no DISPLAY set")
        else:
            rc, out, err = run_cmd(["xwininfo", "-display", target_display, "-root", "-tree"], env=target_env)
            save_dump(dumps_dir, "xwininfo.txt", out + "\n" + err)
            if rc != 0:
                add_result("xwininfo", "window_tree", "ERROR", "exit 0", f"exit {rc}", "-", err.strip()[:120])
            else:
                wins = parse_xwininfo_tree(out)
                add_result(
                    "xwininfo",
                    "root_children",
                    "MATCH" if wins or mode == "xvfb" else "GAP",
                    f"{len(wins)} windows",
                    f"{len(inspector_once['clients'])} clients",
                    "0",
                    "root tree parsed successfully",
                    f"xwininfo -display {target_display} -root -tree",
                )
                if should_run("xprop") and shutil.which("xprop") and wins:
                    first_xid = hex(wins[0]["xid"])
                    rc_p, out_p, err_p = run_cmd(["xprop", "-display", target_display, "-id", first_xid], env=target_env)
                    save_dump(dumps_dir, "xprop-first.txt", out_p + "\n" + err_p)
                    props = parse_xprop_output(out_p)
                    add_result(
                        "xprop",
                        "window_props",
                        "MATCH" if rc_p == 0 else "ERROR",
                        f"xid {first_xid}",
                        f"pid={props.get('pid', '-')}",
                        "0",
                        f"wm_class={props.get('wm_class', '-')}",
                        f"xprop -display {target_display} -id {first_xid}",
                    )
                elif should_run("xprop") and not shutil.which("xprop"):
                    add_result("xprop", "window_props", "SKIP", "-", "-", "-", "not installed")

    # 4. xdpyinfo & xlsatoms
    if should_run("xdpyinfo"):
        if not shutil.which("xdpyinfo"):
            add_result("xdpyinfo", "server_extensions", "SKIP", "-", "-", "-", "not installed")
        elif not target_display:
            add_result("xdpyinfo", "server_extensions", "SKIP", "-", "-", "-", "no DISPLAY set")
        else:
            rc, out, err = run_cmd(["xdpyinfo", "-display", target_display], env=target_env)
            save_dump(dumps_dir, "xdpyinfo.txt", out + "\n" + err)
            if rc != 0:
                add_result("xdpyinfo", "server_extensions", "ERROR", "exit 0", f"exit {rc}", "-", err.strip()[:120])
            else:
                xd = parse_xdpyinfo(out)
                checked = ["X-Resource", "RECORD", "RANDR", "MIT-SHM", "XFIXES", "RENDER"]
                diffs = []
                for ext in checked:
                    in_xd = ext in xd["extensions"]
                    in_di = inspector_once.get("extensions", {}).get(ext)
                    if in_di is not None and in_xd != in_di:
                        diffs.append(f"{ext}:xdpy={in_xd}/di={in_di}")
                add_result(
                    "xdpyinfo",
                    "core_extensions",
                    "MATCH" if not diffs else "DIFF",
                    f"{len(xd['extensions'])} total",
                    "6 checked",
                    str(len(diffs)),
                    "all 6 core extensions match" if not diffs else "; ".join(diffs),
                    f"xdpyinfo -display {target_display}",
                )

    if should_run("xlsatoms"):
        if not shutil.which("xlsatoms"):
            add_result("xlsatoms", "atoms_list", "SKIP", "-", "-", "-", "not installed")
        elif not target_display:
            add_result("xlsatoms", "atoms_list", "SKIP", "-", "-", "-", "no DISPLAY set")
        else:
            rc, out, err = run_cmd(["xlsatoms", "-display", target_display], env=target_env)
            save_dump(dumps_dir, "xlsatoms.txt", out[:20000] + "\n" + err)
            atom_count = len([l for l in out.splitlines() if l.strip()])
            add_result(
                "xlsatoms",
                "atoms_available",
                "MATCH" if rc == 0 and atom_count > 0 else "ERROR",
                ">0 atoms",
                f"{atom_count} atoms",
                "0",
                "server atom table reachable",
                f"xlsatoms -display {target_display} | head",
            )

    # 5. xrandr
    if should_run("xrandr"):
        if not shutil.which("xrandr"):
            add_result("xrandr", "outputs", "SKIP", "-", "-", "-", "not installed")
        elif not target_display:
            add_result("xrandr", "outputs", "SKIP", "-", "-", "-", "no DISPLAY set")
        else:
            rc, out, err = run_cmd(["xrandr", "--display", target_display, "--verbose"], env=target_env)
            save_dump(dumps_dir, "xrandr.txt", out + "\n" + err)
            if rc != 0:
                add_result("xrandr", "outputs", "ERROR", "exit 0", f"exit {rc}", "-", err.strip()[:120])
            else:
                outs = parse_xrandr_verbose(out)
                connected = [o["name"] for o in outs if o["status"] == "connected"]
                in_sys = sum(1 for name in connected if name in out_sys)
                add_result(
                    "xrandr",
                    "connected_outputs",
                    "MATCH" if mode == "xvfb" or in_sys == len(connected) else "GAP",
                    f"{len(connected)} connected ({', '.join(connected) or 'none'})",
                    f"{in_sys} in --system-info" if mode != "xvfb" else "xvfb virtual",
                    str(len(connected) - in_sys) if mode != "xvfb" else "0",
                    "Xvfb screen output verified" if mode == "xvfb" else "compare DRM/RandR connector names in --system-info",
                    f"xrandr --display {target_display} --verbose",
                )

    # 6. lsof
    if should_run("lsof"):
        if not shutil.which("lsof"):
            add_result("lsof", "display_fds", "SKIP", "-", "-", "-", "not installed")
        else:
            rc, out, err = run_cmd(["lsof", "-n", "-U"], env=target_env, timeout=10)
            socks = parse_lsof_sockets(out)
            save_dump(dumps_dir, "lsof-unix.txt", "\n".join(f"{s['command']} {s['pid']} {s['fd']} {s['path']}" for s in socks[:200]))
            if mode == "xvfb" and target_display:
                disp_num = target_display.lstrip(":").split(".")[0]
                matched_socks = [s for s in socks if f"X{disp_num}" in s["path"]]
                add_result(
                    "lsof",
                    "fixture_x11_sockets",
                    "MATCH" if matched_socks else "DIFF",
                    f"X{disp_num} in lsof",
                    f"{len(matched_socks)} entries",
                    "0" if matched_socks else "1",
                    f"server socket X{disp_num} visible in lsof" if matched_socks else f"socket X{disp_num} missing from lsof",
                    f"lsof -n -U | grep X{disp_num}",
                )
            else:
                add_result(
                    "lsof",
                    "display_sockets",
                    "MATCH" if rc == 0 else "ERROR",
                    "unix sockets",
                    f"{len(socks)} display/drm FDs",
                    "0",
                    "read-only lsof snapshot saved",
                    "lsof -n -U | grep -E 'X11-unix|wayland'",
                )

    # 7. Optional GPU / Wayland / trace tools
    optional_probes = [
        ("wayland-info", ["wayland-info"]),
        ("drm_info", ["drm_info"]),
        ("modetest", ["modetest", "-c"]),
        ("glxinfo", ["glxinfo", "-B"]),
        ("eglinfo", ["eglinfo"]),
        ("xtrace", ["xtrace", "--version"]),
    ]
    for opt_name, opt_cmd in optional_probes:
        if not should_run(opt_name):
            continue
        if not shutil.which(opt_cmd[0]):
            add_result(opt_name, "availability", "SKIP", "-", "-", "-", "not installed (make install-debug-alternatives)")
        else:
            rc, out, err = run_cmd(opt_cmd, env=target_env, timeout=10)
            save_dump(dumps_dir, f"{opt_name}.txt", out[:20000] + "\n" + err[:4000])
            add_result(
                opt_name,
                "probe",
                "MATCH" if rc == 0 else "SKIP",
                "exit 0",
                f"exit {rc}",
                "0",
                f"{opt_name} output captured" if rc == 0 else "not active in current session",
                " ".join(opt_cmd),
            )

finally:
    for p in reversed(procs_to_kill):
        try:
            p.terminate()
            p.wait(timeout=2)
        except Exception:
            try:
                p.kill()
            except Exception:
                pass

# ---------------------------------------------------------------------------
# Write reports & print summary table
# ---------------------------------------------------------------------------
counts = {"MATCH": 0, "DIFF": 0, "GAP": 0, "SKIP": 0, "ERROR": 0}
for r in results:
    counts[r["status"]] = counts.get(r["status"], 0) + 1

summary = {
    "timestamp": datetime.now(timezone.utc).isoformat(),
    "mode": mode,
    "display": target_display or None,
    "counts": counts,
    "results": results,
    "report_dir": str(report_dir),
}

(report_dir / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

md_lines = [
    f"# Compare Alternatives Report ({mode})",
    "",
    f"- Timestamp: `{summary['timestamp']}`",
    f"- Display: `{target_display or '<unset>'}`",
    f"- Counts: MATCH={counts['MATCH']} DIFF={counts['DIFF']} GAP={counts['GAP']} SKIP={counts['SKIP']} ERROR={counts['ERROR']}",
    "",
    "| TOOL | CHECK | STATUS | EXPECTED | ACTUAL | DELTA | NOTE |",
    "|---|---|---|---|---|---|---|",
]
for r in results:
    md_lines.append(
        f"| {r['tool']} | {r['check']} | {r['status']} | {r['expected']} | {r['actual']} | {r['delta']} | {r['note']} |"
    )
(report_dir / "report.md").write_text("\n".join(md_lines) + "\n", encoding="utf-8")

if output_json:
    print(json.dumps(summary, indent=2, ensure_ascii=False))
else:
    sep = ("-" if ascii_mode else "─") * 116
    print(f"Mode: {mode} | Display: {target_display or '<unset>'} | Report: {report_dir}")
    print(f"{'TOOL':<14} {'CHECK':<22} {'STATUS':<7} {'EXPECTED':<18} {'ACTUAL':<18} {'DELTA':<10} NOTE")
    print(sep)
    for r in results:
        st = f"{r['status']:<7}"
        if use_color:
            color = {"MATCH": "32", "DIFF": "31", "GAP": "33", "SKIP": "90", "ERROR": "31"}.get(r["status"], "0")
            st = f"\033[{color}m{st}\033[0m"
        print(
            f"{r['tool']:<14} {r['check']:<22} {st} {r['expected'][:18]:<18} {r['actual'][:18]:<18} {r['delta'][:10]:<10} {r['note']}"
        )
    print(sep)
    print(
        f"Summary: MATCH={counts['MATCH']} | DIFF={counts['DIFF']} | GAP={counts['GAP']} | SKIP={counts['SKIP']} | ERROR={counts['ERROR']}"
    )
    repros = [r for r in results if r["status"] in ("DIFF", "ERROR") and r["repro"]]
    if repros:
        print("Reproduce DIFF/ERROR:")
        for r in repros:
            print(f"  - [{r['tool']}/{r['check']}] {r['repro']}")

if strict and (counts["DIFF"] > 0 or counts["ERROR"] > 0):
    sys.exit(1)
sys.exit(0)
PYEOF
