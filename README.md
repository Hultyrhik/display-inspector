# display-inspector

**English** · [Русский](README.ru.md)

A standalone single-binary Rust utility (CLI, TUI, and GUI) for inspecting Linux Xorg/X11 and XWayland clients, diagnosing Wayland and GPU stacks, capturing visual resources, and detecting server resource leaks both live and after process exit.

---

## Quickstart: Install & Run

1. Open the [GitHub Releases page](https://github.com/Hultyrhik/display-inspector/releases).
2. Copy the link to the latest `.deb` package (`display-inspector_<VERSION>_amd64.deb`).
3. Download it in your terminal:

   ```bash
   wget <paste-deb-url-here>
   ```

4. Install the package:

   ```bash
   sudo apt install ./display-inspector_*.deb
   ```

   > Optional: download `SHA256SUMS` from the same release and verify with `sha256sum -c SHA256SUMS --ignore-missing` before installing.

5. Launch using one of the main modes:

   ```bash
   # 1. Interactive TUI (live client list & leak detector)
   display-inspector
   display-inspector -a firefox

   # 2. Graphical UI (single binary; also available in the desktop app menu)
   display-inspector --gui

   # 3. One-shot CLI snapshot (great for SSH, pipes, and scripts)
   display-inspector -a myapp --once
   display-inspector --leaks-only --once

   # 4. Non-intrusive environment self-check
   display-inspector doctor
   ```

   Check your installation with `display-inspector --version` and `man display-inspector`.

---

## Quickstart: Development

### Setup & First Build

```bash
# Bootstrap Rust toolchain and build dependencies (or use: make install-dependencies)
./scripts/bootstrap-dev.sh
source "$HOME/.cargo/env"   # if rustup was just installed

make check-dependencies     # verify system packages and Cargo tools
make install-hooks          # install pre-commit hooks
make build                  # release build -> bin/display-inspector
```

### Useful `make` Targets

| Target | Purpose |
| --- | --- |
| `make check` | Full suite: `fmt`, strict `clippy`, tests, hygiene/link checks, `shellcheck`, build, smoke test |
| `make fmt` | Format workspace with `cargo fmt --all` |
| `make lint` | Strict `clippy` (both `--all-features` and headless `--no-default-features`) |
| `make test` | Run all unit and integration tests |
| `make build` / `make build-dev` | Compile release or debug binary to `bin/display-inspector` |
| `make run-latest` | Run `./bin/display-inspector` |
| `make smoke` | Execute smoke-run checks against `bin/display-inspector` |
| `make deb` | Build `.deb` (`-Zxz`, Astra Linux 1.7 compatible) and verify structure/ABI |
| `make src-archive` | Create source tarball and update `dist/SHA256SUMS` |
| `make verify-abi` | Check `DT_NEEDED` and `GLIBC` symbol versions on `bin/display-inspector` |
| `make next-version` | Print next automatic release version (`0.1` → `0.2` → …) |
| `make local-matrix` | Run local multi-scenario test matrix |
| `make virtual-lab-dry` | Validate Docker/Podman OS & display-server matrix (`virtual-lab`, `virtual-lab-x11`, `virtual-lab-wayland`) |
| `make install-dependencies` | Install dev apt packages, `rustup`, `cargo-zigbuild`, and `cargo-deny` (Ubuntu/Debian) |
| `make check-dependencies` | Check which dev dependencies are installed |

For a local `.deb` targeting Astra Linux 1.7 (`glibc <= 2.28`, requires `zig` and `cargo-zigbuild`):

```bash
make deb ARGS="--zigbuild --lintian"
```

<details>
<summary>Optional debug-only comparison targets (not required for build, tests, or release)</summary>

| Target | Purpose |
| --- | --- |
| `make check-debug-alternatives` | Show status of installed reference CLI tools (`xrestop`, `xlsclients`, etc.) |
| `make install-debug-alternatives` | Install optional reference tools (preview with `install-debug-alternatives-dry`) |
| `make compare-alternatives` | Differential check against reference tools under isolated `Xvfb` |
| `make compare-alternatives-live` | Read-only differential check on the current `DISPLAY` / `WAYLAND_DISPLAY` |

</details>

---

## Project Reference

**Contents:** [Features](#features) · [Compatibility](#compatibility) · [Usage Recipes](#usage-recipes) · [TUI Modes & Keybindings](#tui-modes--keybindings) · [Architecture](#architecture) · [QA / CI Watchdog](#qa--ci-watchdog) · [CI/CD & Packaging](#cicd--packaging) · [Troubleshooting](#troubleshooting) · [Documentation](#documentation)

### Features

- **Single binary, no hard GUI deps:** X11 inspection uses pure-Rust `x11rb` and `/proc` without linking `libX11.so`/`libxcb.so`. `--gui` loads graphics libraries via `dlopen` with software fallback (`llvmpipe`), so CLI/TUI works over minimal SSH sessions.
- **Live & post-exit leak detection:**
  - *Live:* rolling-floor algorithm flags sustained and staircase leaks (`Cursor`, `Pixmap`, `GC`, `Window`) while ignoring render caches.
  - *Post-exit:* detects `SetCloseDownMode(RetainPermanent/RetainTemporary)`, inherited X11 sockets missing `FD_CLOEXEC`, `Zombie`/`D` states, and WM/compositor proxy retention.
- **History, baselines & exports:** ring buffer up to **10,000 snapshots** (< 5 MiB RAM), newest-first, second-precision timestamps (`YYYY-MM-DD HH:MM:SS`), unchanged-row filter/purge, baseline diffs, and atomic export to `.txt`, `.json`, `.csv`, `.md`, or sanitized `.tar.gz` diagnostic bundles (`--anonymize`).
- **X11 `RECORD` & visual inspector:** opt-in live `Create*`/`Free*` XID lifecycle tracing (`--trace-xid`) and 1:1 RGBA capture/PNG dump of windows, pixmaps, and the active cursor (`--inspect-visual`).
- **Self-check & bilingual UI:** built-in `display-inspector doctor` diagnostics, `demo-leak` generator, and runtime `EN` ↔ `RU` UI toggle (`L` in TUI; auto-detected from locale).
- **Safe by default:** runs without `root`, tracks `(pid, starttime)` to prevent PID-reuse bugs, labels its own connections `[self]`, enforces X11 socket timeouts, and redacts secrets/cookies on export.

### Compatibility

| OS | `glibc` | Environment / Notes | Display Servers | Status |
| --- | --- | --- | --- | --- |
| **Astra Linux 1.7** | 2.28 | Fly, PARSEC / ZPS, `dpkg` 1.19 (`-Zxz`) | Xorg / X11 | Supported (`.deb` `amd64`) |
| **Astra Linux 1.8** | 2.36 | Fly, PARSEC / ZPS | Xorg / X11, XWayland | Supported (`.deb` `amd64`) |
| **Ubuntu 24.04 LTS** | 2.39 | GNOME / Wayland | XWayland, Xorg / X11, Wayland diagnostics | Supported (`.deb` `amd64`) |
| **Ubuntu 26.04 LTS** | ≥ 2.39 | GNOME / Wayland (XWayland on-demand) | XWayland, Xorg / X11, Wayland diagnostics | Supported (`.deb` `amd64`) |

Prebuilt `.deb` packages target `amd64`. Source builds also support `arm64` (e.g. Baikal-M) and `e2k` (Elbrus).

### Usage Recipes

```bash
# Disambiguate multiple clients with the same name
display-inspector -a firefox --pid 12345
display-inspector -a firefox --id 0x00400000

# One-shot snapshot with extended debug output
display-inspector -a myapp --once --debug

# Export history (txt, json, csv, md) or a sanitized bug-report bundle
display-inspector -a demo --pid 12345 -o report.txt
display-inspector -a demo -o report.json --anonymize
display-inspector -a demo --export-bundle diag.tar.gz --anonymize

# Baseline capture and diff
display-inspector -a myapp --save-baseline before.json
display-inspector -a myapp --diff-baseline before.json

# Live X11 RECORD XID lifecycle trace (Create*/Free*)
display-inspector -a myapp --trace-xid

# Inspect OS, display stack, output pipeline, and data sources
display-inspector --system-info --debug

# Discover displays without waking on-demand XWayland; connect explicitly
display-inspector --list-displays
display-inspector --display :0 --xauthority /run/user/$(id -u)/.mutter-Xwaylandauth.XXXXXX

# Probe a display or dump visual elements as 1:1 PNGs
display-inspector --probe-display --display :99
display-inspector -a demo --inspect-visual --dump-visual ./visual-dump

# Generate shell completions (bash, zsh, fish)
display-inspector completions bash
```

**Built-in leak self-test (`demo-leak`):**

```bash
# Terminal 1: leak 30 cursors at 5/s, hold 5s
display-inspector demo-leak --resource cursor --count 30 --rate 5 --hold-seconds 5

# Terminal 2: watch the leak live
display-inspector -a demo-leak --debug
```

Useful `demo-leak` flags (`display-inspector demo-leak --help`): `--resource <cursor|pixmap|gc|window|mixed>`, `--pixmap-size 64x64`, `--staircase-interval-secs <S>`, `--retain-after-exit`, `--inherit-fd-seconds <S>`, `--cleanup` (clean control), `--cleanup-xid <XID>`.

### TUI Modes & Keybindings

| Mode | Refresh | History |
| --- | --- | --- |
| **Client list (`AppList`)** | Optional auto-refresh (default **2s**, pause with `p`/`Space`) or manual (`r`/`F5`) | Current snapshot |
| **App watch (`AppWatch`)** | Monotonic **1s** auto-refresh (pause with `p`/`Space`) or manual (`r`/`F5`) | Up to **10,000** newest-first rows (`YYYY-MM-DD HH:MM:SS`) |

| Context | Key | Action |
| --- | --- | --- |
| Global | `q` / `Ctrl+C` | Quit (always restores terminal) |
| Global | `d` | Toggle debug panel (`Debug Info` & poll timings) |
| Global | `D` | Open display picker and switch live |
| Global | `L` | Toggle UI language (`EN` ↔ `RU`) |
| Global | `b` / `B` / `f` | Capture baseline / clear baseline / filter changed rows (`Δ ≠ 0`) |
| Global | `?` | Toggle help overlay |
| `AppList` | `r` / `F5` | Refresh client list now |
| `AppList` | `p` / `Space` | Pause / resume 2s list auto-refresh |
| `AppList` | `↑`/`↓` (`k`/`j`), `PgUp`/`PgDn`, `Home`/`End` | Move selection |
| `AppList` | `/` | Search by name, `WM_CLASS`, or title |
| `AppList` | `l` | Filter leaks / orphans only (excludes `[self]`) |
| `AppList` | `s` / `S` | Change sort column / direction |
| `AppList` | `Enter` | Open selected app in `AppWatch` |
| `AppWatch` | `Esc` / `Backspace` | Return to `AppList` |
| `AppWatch` | `p` / `Space` | Pause / resume 1s watch refresh |
| `AppWatch` | `r` / `F5` | Poll immediately |
| `AppWatch` | `t` / `u` | Toggle X11 `RECORD` XID trace / filter unfreed XIDs only |
| `AppWatch` | `c` | Hide / show unchanged snapshots |
| `AppWatch` | `X` | Purge unchanged snapshots (with confirmation) |
| `AppWatch` | `w` / `e` | Export history (`txt`/`json`/`csv`/`md`) |

Legacy terminal support: `--color <auto|always|never>`, `--ascii`, and `NO_COLOR`.

### Architecture

```mermaid
flowchart TD
    subgraph OS["Linux Environment (Xorg / XWayland / Wayland / /proc)"]
        X11["X11 socket / XRes v1.2 / XComposite / XFixes / RECORD"]
        PROC["/proc/<pid> (stat, cmdline, fd, status)"]
    end

    subgraph Core["crates/core (display-inspector-core, UI-free)"]
        BE["X11Backend (pure-Rust x11rb, timeouts, AtomCache)"]
        LEAK["LeakDetector (rolling floor + 4 post-exit cases)"]
        REC["RecordSession (Create*/Free* XID tracing)"]
        SYS["SystemDisplayProfile & doctor"]
        VIS["VisualCapture (1:1 RGBA + built-in PNG)"]
        SESS["SessionController & HistoryBuffer (10k rows, < 5 MiB)"]
        EXP["Export (txt/json/csv/md, .tar.gz bundle, baseline)"]
    end

    subgraph Front["Single binary src/ (display-inspector)"]
        CLI["cli / TUI (clap, ratatui, watchdog, completions, manpage)"]
        GUI["gui (eframe/egui + glow, dlopen + software fallback)"]
    end

    X11 --> BE
    X11 --> REC
    PROC --> BE
    PROC --> SYS
    X11 --> VIS
    BE --> LEAK
    LEAK --> SESS
    REC --> CLI
    REC --> GUI
    SESS --> EXP
    SESS --> CLI
    SESS --> GUI
    SYS --> CLI
    SYS --> GUI
    VIS --> CLI
    VIS --> GUI
```

- **`crates/core`:** UI-free core (`unsafe_code = deny`, no `unwrap()`/`expect()`). Houses the pure-Rust `x11rb` backend (`XRes` v1.2/v1.0), `(pid, starttime)` tracking, `[self]` marking, leak detection, `RECORD` XID tracer, `doctor`, visual capture + zero-dep PNG encoder, `SessionController`/`HistoryBuffer`, baseline diff, exporters, and test fixtures.
- **`src/cli`:** `clap` CLI, `ratatui` TUI with `TerminalGuard`, non-interactive QA/CI Watchdog, shell completions, and manpage generation (`--generate-manpage`).
- **`src/gui`:** `eframe`/`egui` + `glow` interface loaded via `dlopen` (zero hard GUI `DT_NEEDED` deps) with software fallback, bundled Cyrillic font (`DejaVuSansMono.ttf`), top tabs (*Applications*, *System & Display*), watch sub-tabs (*Overview*, *Visual Elements*, *RECORD Lifecycle*), virtualized 10k-row history table, and fast min/max-downsampled plots.

### QA / CI Watchdog

Run `display-inspector` alongside GUI integration tests with `--warmup-seconds`, `--until-exit`, `--post-exit-grace-secs` (default `3`), threshold checks, and guaranteed report/JUnit XML output even on `SIGTERM`/`SIGINT`.

| Exit Code | Verdict | Meaning |
| --- | --- | --- |
| `0` | `PASS` | No leaks or threshold violations |
| `1` | `ERROR` | System, X11 connection, or report-write error |
| `2` | `ERROR` | Bad CLI arguments, ambiguous `-a`, or app did not appear within `--wait-for-app-secs` |
| `10` | `FAIL` | `SuspectedLeak` / `OrphanedLeak` detected or threshold exceeded |
| `124` | `TIMEOUT` | `--max-wait-seconds` expired in `--until-exit` mode |
| `130` | `INTERRUPTED` | Interrupted by `SIGINT`/`SIGTERM` (reports still flushed) |

<details>
<summary>GitHub Actions & GitLab CI examples</summary>

**GitHub Actions**

```yaml
- name: Check X11 resource leaks
  run: |
    xvfb-run -a bash -c '
      ./my-gui-app --test-scenario &
      APP_PID=$!
      display-inspector -p "$APP_PID" \
        --wait-for-app-secs 10 \
        --warmup-seconds 2 \
        --until-exit \
        --max-wait-seconds 120 \
        --post-exit-grace-secs 3 \
        --fail-on-leak \
        --max-resource-growth Cursor=+2 \
        -o leak-report.json \
        --junit-xml leak-junit.xml
    '
```

**GitLab CI**

```yaml
gui_leak_check:
  script:
    - |
      xvfb-run -a bash -c '
        ./my-gui-app --smoke &
        display-inspector -a my-gui-app \
          --wait-for-app-secs 10 \
          --until-exit \
          --fail-on-leak \
          --quiet \
          -o leak-report.json \
          --junit-xml leak-junit.xml
      '
  artifacts:
    when: always
    paths:
      - leak-report.json
    reports:
      junit: leak-junit.xml
```

</details>

### CI/CD & Packaging

- Pushes to `main` (without `[skip release]`) trigger [`.github/workflows/release.yml`](.github/workflows/release.yml) (also manually dispatchable).
- [`scripts/next-version.sh`](scripts/next-version.sh) auto-increments the minor version (`0.1` → `0.2` → … → `0.10`).
- Binaries are built with `cargo-zigbuild` (`glibc <= 2.28` for Astra Linux 1.7) and packaged with `dpkg-deb --root-owner-group -Zxz` (no `zstd`, for `dpkg` 1.19 compatibility).
- [`scripts/verify-binary-abi.sh`](scripts/verify-binary-abi.sh) plus container install tests (`debian:10`, `debian:12`, `ubuntu:24.04`, `ubuntu:rolling`) gate every release.
- Releases publish atomically (draft → upload `.deb`, `-src.tar.gz`, `SHA256SUMS` → verify → publish).

### Troubleshooting

- **Ubuntu 24.04 / 26.04 (Wayland / XWayland):** GNOME starts `XWayland` lazily on the first X11 app. `XAUTHORITY` is auto-discovered strictly within your user permissions (`--xauthority` → `$XAUTHORITY` → `~/.Xauthority` → `/run/user/$UID/.mutter-Xwaylandauth.*` → `xauth_*` → DM paths → own process env). Cookie bytes are never logged. Native Wayland clients are not in `XRes`; use `--system-info` or `doctor` for full stack visibility.
- **Astra Linux 1.7 / 1.8 (PARSEC, ZPS, VM):** Under `hidepid=2` or lower PARSEC levels, foreign `/proc/<pid>` entries are hidden (X11 clients still appear by XID). With ZPS enabled, sign the binary/`.deb` with your org key. VMs without 3D acceleration fall back to `llvmpipe` (requires `libgl1-mesa-dri`); otherwise use TUI or `--once`.
- **SSH / `sudo` / constrained TTY:** Run as the graphical session owner (without `sudo`) or pass `DISPLAY` / `XAUTHORITY` explicitly: `display-inspector --display :0`. For SSH without X11 forwarding, use `--list-displays`, `--once`, `--ascii`, and `--color never`. On disconnect, `SessionController` keeps all history in `DISCONNECTED` state.

<details>
<summary>Xorg 29-bit XID limits & <code>MaxClients</code> table</summary>

X11 resource IDs (`XID`) are 29 bits wide (`0x1FFF_FFFF`). `resource_id_mask` divides the space into client slots:

| `resource_id_mask` | XIDs per Client | Total Slots | Usable Slots |
| --- | --- | --- | --- |
| `0x007fffff` | `8,388,608` | `64` | `63` |
| `0x003fffff` | `4,194,304` | `128` | `127` |
| `0x001fffff` | `2,097,152` | `256` | `255` |
| `0x000fffff` | `1,048,576` | `512` | `511` |
| `0x0007ffff` | `524,288` | `1024` | `1023` |
| `0x0003ffff` | `262,144` | `2048` | `2047` |

Raise the client cap in Xorg with `-maxclients <64..2048>` (or `Option "MaxClients"` in `xorg.conf.d`). Note: more slots shrink each client's XID pool. The inspector also tracks WM/compositor proxy growth (`Pixmap`/`Picture`) and classifies server health as `HEALTHY` (< 70%), `WARNING` (70–89% or XID/WM pressure), or `CRITICAL` (≥ 90% or orphaned slots).

</details>

<details>
<summary>Error codes</summary>

| Code | Meaning | What to check |
| --- | --- | --- |
| `E_DISPLAY_CONNECT` | Display connection failed | `DISPLAY`, `/tmp/.X11-unix/`, `-D` |
| `E_AUTH` | X11 authorization rejected | `XAUTHORITY`, file permissions, session owner |
| `E_SERVER_TIMEOUT` | X server timed out | Hung Xorg/GPU or slow SSH/VPN |
| `E_MISSING_EXTENSION` | Required extension missing (`XRes`, etc.) | `xdpyinfo`, `Xvnc`/`xrdp`/XWayland support |
| `E_IO` | I/O or export failure | Write permissions and free disk space |
| `E_CONFIG` | Invalid flags or config | `display-inspector --help` |
| `E_UNEXPECTED_PROTOCOL` | Unexpected X11 protocol reply | Retry with `--debug` and check `Debug Info` |
| `E_UNEXPECTED` | Internal error | Retry with `--debug` and save a bundle |

</details>

### Documentation

Detailed design docs (in Russian):

- [Architecture overview (`docs/architecture/README.md`)](docs/architecture/README.md)
  - [OS matrix (`os-matrix.md`)](docs/architecture/os-matrix.md)
  - [Window servers & protocols (`window-servers-and-protocols.md`)](docs/architecture/window-servers-and-protocols.md)
  - [Libraries & alternatives (`libraries-and-alternatives.md`)](docs/architecture/libraries-and-alternatives.md)
  - [Risks & packaging (`risks-and-packaging.md`)](docs/architecture/risks-and-packaging.md)
  - [Virtual lab Docker/Podman (`virtual-lab.md`)](docs/architecture/virtual-lab.md)
  - [Alternatives parity report (`alternatives-parity-report.md`)](docs/architecture/alternatives-parity-report.md)
- [Roadmap & tasks (`docs/plan/README.md`)](docs/plan/README.md)

### License

[MIT](LICENSE)
