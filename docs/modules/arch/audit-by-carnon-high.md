# `display-inspector` — Planning Audit & Production Architecture Review

## 1. Executive Verdict on Original Plan

The initial 20-task plan had strong functional coverage (CLI + single-binary GUI, `XRes` + `RECORD`, 10,000-record 1s watch buffer, manual list refresh, `.deb` auto-releases `0.1+`, SSH/RDP/VNC, Astra Linux 1.7/1.8 + Ubuntu 24.04/26.04), **but contained critical sequencing flaws and hidden Linux/X11/packaging traps** that would have caused major rewrites or broken production builds if executed linearly via `/complete`.

All fixes and expansions have been applied directly to [docs/plan/README.md](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/README.md), [item-002](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-002-architecture-os-window-servers-research.md)–[item-022](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-022-fuzzing-soak-benchmarks-and-maintenance.md), and [SKILL.md](file:///home/hulty/01_it_all/2_my_projects/display-inspector/.agents/skills/complete/SKILL.md).

---

## 2. Critical Planning & Ordering Bugs Fixed

| # | Flaw in Original Plan | Production Impact if Left Unfixed | Fix Applied in Expanded Plan |
|---|---|---|---|
| **1** | [SKILL.md](file:///home/hulty/01_it_all/2_my_projects/display-inspector/.agents/skills/complete/SKILL.md) mandated Python checks (`.venv/bin/python src/scripts/check_runner.py`, `ruff`, `pyright`) before Task `003` could update it. | Running `/complete` on Task `002` would immediately fail Step 4.1 mandatory checks. Also `rustc`/`cargo` are not yet installed on this Ubuntu 26.04 host. | Updated [SKILL.md](file:///home/hulty/01_it_all/2_my_projects/display-inspector/.agents/skills/complete/SKILL.md) immediately for doc-only (`002`) + Rust (`003+`) checks and strict dependency checking; added `scripts/bootstrap-dev.sh` in [item-003](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-003-rust-project-setup-and-precommit.md). |
| **2** | All 19 tasks had identical priority `Критический`; Error taxonomy (`020`) and Localization/Cyrillic (`019`) were scheduled **at the very end**. | Every UI screen and error path across `004`–`018` would be written with ad-hoc errors/strings, then completely rewritten in `019`–`020`; Russian window titles on Astra Linux would render `□□□` in `007`. | Stratified into **3 priority waves** (`Критический` → `Высокий` → `Средний`). Moved `InspectorError` (3-part format), in-memory `tracing` ring buffer, and `i18n` `TextKey` foundation into [item-003](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-003-rust-project-setup-and-precommit.md), and Cyrillic font support into [item-007](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-007-single-binary-gui-application.md) from Day 1. |
| **3** | `demo-leak` (`010`) was scheduled **after** CI/CD Releases (`008`). | Early releases (`v0.1`, `v0.2`) could not run real end-to-end `Xvfb` leak regression tests in GitHub Actions, or `004`/`008` would duplicate a throwaway test client. | Added `010` as a prerequisite of [item-008](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-008-github-actions-cicd-deb-and-release.md) so `/complete` builds `demo-leak` right after `007` and runs E2E `Xvfb` tests in CI before `v0.1` is published. |
| **4** | `RECORD` X11 tracing was duplicated between `004` and `014`. | Violated DRY and risked single-connection deadlocks in `004`. | Scoped [item-004](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-004-window-server-collector-and-leak-detector.md) cleanly to pipelined `XRes` + `/proc` + EWMH, leaving the dual-connection `RECORD` lifecycle tracer exclusively in [item-014](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-014-x11-record-xid-call-inspector.md). |
| **5** | CLI and GUI could implement List/Watch refresh timers separately. | Risk of subtle divergence in 1s drift, manual refresh enforcement, or 10,000-record ordering. | Introduced a single UI-agnostic `SessionController` state machine in `core` ([item-005](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-005-monitoring-history-buffer-and-text-export.md)) shared by both TUI and GUI. |

---

## 3. High-Impact Systems & OS Traps Prevented

> [!CAUTION]
> **Trap 1 — `.deb` `zstd` Compression Breaks Astra Linux 1.7 Installation**
> Ubuntu 24.04 and 26.04 `dpkg-deb` default to `zstd` (`data.tar.zst`), which Astra Linux 1.7 (`dpkg` 1.19, Debian 10 base) **cannot unpack**.
> **Guardrail ([item-008](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-008-github-actions-cicd-deb-and-release.md)):** Mandate `dpkg-deb --root-owner-group -Zxz`, verify `ar t *.deb` contains only `.tar.xz`, enforce `GLIBC <= 2.28` via `readelf -V`, and smoke-test `dpkg -i` inside `debian:10`, `debian:12`, `ubuntu:24.04`, and `ubuntu:26.04` containers before draft-to-publish release.

> [!IMPORTANT]
> **Trap 2 — Hard-Linked GUI `.so` Libraries Break Headless SSH CLI**
> If the single binary has ELF `DT_NEEDED` entries for `libgtk-4.so`, `libX11.so`, or `libGL.so.1`, running `display-inspector --once` over SSH on a minimal headless server fails at dynamic-linker startup before `main()` even runs (and GTK4 doesn't exist on Astra 1.7).
> **Guardrail ([item-002](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-002-architecture-os-window-servers-research.md), [item-007](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-007-single-binary-gui-application.md), [item-008](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-008-github-actions-cicd-deb-and-release.md)):** Use pure-Rust `x11rb` for `core` (zero C X11 deps) and `dlopen`-based windowing/GL loading (`winit` + `glow`/software fallback) executed **only** when `--gui` is requested, verified automatically via `readelf -d` in CI.

### Additional Systems Bugs Pre-Empted in Tasks `004`–`022`
- **8x Off-by-3-Bits `MaxClients` Error ([item-012](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-012-xorg-limits-and-maxclients-monitor.md)):** X11 XIDs are **29-bit** (`0x1FFF_FFFF`), not 32-bit (`u32::MAX`), and client slot `0` is reserved by Xorg:
  $$\text{usable\_clients} = \frac{2^{29}}{\text{resource\_id\_mask} + 1} - 1$$
- **Ubuntu 24.04 / 26.04 Wayland & Snap/Flatpak Reality ([item-004](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-004-window-server-collector-and-leak-detector.md), [item-011](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-011-multi-display-and-session-switcher.md), [item-016](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-016-gpu-drm-dmabuf-and-wayland-fdinfo.md)):**
  - GNOME Wayland stores XWayland cookies in `/run/user/$UID/.mutter-Xwaylandauth.*` (KDE uses `xauth_*`), not `~/.Xauthority`, and Ubuntu 26.04 spawns `XWayland` lazily on socket activation.
  - Inside PID-namespaced Flatpak/Docker apps, `_NET_WM_PID` is often `2` (`kthreadd` on the host!). `core` strictly prioritizes `XRes` v1.2 `LocalClientPID` (kernel-translated `SO_PEERCRED` host PID).
  - Native Wayland clients are inspected via `/proc/<pid>/fd` (`wayland-*` socket correlation) + `/proc/<pid>/fdinfo` (`DRM/GEM/DMA-BUF` with **inode deduplication** so buffers shared with the compositor aren't double-counted).
- **Linux PID Reuse & `/proc/<pid>/stat` Parsing Bugs ([item-004](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-004-window-server-collector-and-leak-detector.md), [item-015](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-015-safe-orphan-client-reclaim.md)):** Track `(pid, starttime_ticks)` uniquely and split `/proc/<pid>/stat` exclusively via `rfind(')')` so process names like `(Web Content (1))` never shift columns.
- **All 4 Post-Exit X11 Leak Modes + Rolling-Floor Live Detector ([item-004](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-004-window-server-collector-and-leak-detector.md)):** Covers `RetainPermanent/Temporary`, forgotten `FD_CLOEXEC` inherited X11 sockets, `Zombie`/`D`-state hung sockets, and WM/compositor proxy growth — while a rolling-floor (`min_in_window`) live detector catches `+1 Cursor / 15s` staircase leaks even when `XRes` reports `0 B` for `Cursor`, without false alarms on window-resize `Pixmap` caches.
- **Hung X Server & Screen-Stutter Protection ([item-004](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-004-window-server-collector-and-leak-detector.md), [item-020](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-020-remote-ssh-headless-rdp-vnc-and-resilient-errors.md)):** Mandatory X11 socket I/O timeouts (`3s` default) prevent deadlocks on GPU-hung Xorg servers while preserving all 10,000 history records; monitor state uses non-blocking `RandR GetScreenResourcesCurrent` (avoiding 300ms DDC/I2C screen freezes from `GetScreenResources`).
- **Dual-Connection `RECORD` Lifecycle ([item-014](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-014-x11-record-xid-call-inspector.md)):** `RecordEnableContext` blocks its data socket, so a dedicated second control connection issues `RecordDisableContext` cleanly on stop without deadlocking or leaking `MaxClients` slots.
- **< 5 MiB RAM Budget for 10,000 Records ([item-005](file:///home/hulty/01_it_all/2_my_projects/display-inspector/docs/plan/items/item-005-monitoring-history-buffer-and-text-export.md)):** Separates copy-on-write `Arc<ProcessStaticMeta>` from compact per-tick slices keyed by interned `ResourceTypeId(u16)`, avoiding 250,000+ `String`/`HashMap` heap allocations per session.

---

## 4. Target Production Architecture & Execution Roadmap

```mermaid
flowchart TD
    subgraph BIN["Single Binary: display-inspector (glibc <= 2.28, amd64 / arm64 / e2k-ready)"]
        direction TB
        CLI["cli + TUI (clap + ratatui + crossterm)\nTerminalGuard (SIGINT/SIGHUP/panic), BrokenPipe-safe,\nNO_COLOR / --ascii, completions & manpage"]
        GUI["gui (--gui, worker thread)\ndlopen-only windowing/GL + software fallback,\nCyrillic font fallback, LTTB chart & 10k virtual table"]
        DOCTOR["doctor & demo-leak & watchdog\nPre-flight checks, safe leak generator, CI JUnit/JSON"]

        subgraph CORE["core (Zero UI crate dependencies, #![deny(unwrap_used, expect_used)])"]
            SC["SessionController\nList Mode (manual refresh ONLY) <-> Watch Mode (1s Instant ticker)\nBaseline/Diff + Disconnect History Preservation"]
            HB["HistoryBuffer (O(1) VecDeque, 10,000 newest-first)\nInterned ResourceTypeId(u16) + Arc<ProcessStaticMeta> (< 5 MiB)"]
            LD["Multi-Mode Leak Detector\n4 Post-Exit Orphan Modes + Rolling-Floor Live Detector + (pid, starttime)"]
            COL["DisplayBackend Trait\nx11rb Pipelined XRes v1.2/v1.0 + AtomCache + 3s Socket Timeout\n/proc DRM/DMA-BUF (inode-dedup) + Native Wayland + Dual-Conn RECORD"]
            CROSS["Cross-Cutting Foundation\n3-Part InspectorError | In-Memory tracing DebugLogBuffer | RU/EN TextKey | Sanitized Exporters"]
        end

        CLI --> SC
        GUI --> SC
        DOCTOR --> SC
        SC --> HB
        SC --> LD
        SC --> COL
        SC --> CROSS
    end
```

### Verified `/complete` Execution Order Across 3 Waves

```mermaid
flowchart LR
    subgraph W1["Wave 1: Критический (Foundation, MVP CLI+GUI, E2E Leak Harness & Universal .deb CI)"]
        direction LR
        T002["002 Research & ADRs"] --> T003["003 Rust Setup, Lints,\nError/Log/i18n Base"]
        T003 --> T004["004 Collector &\nLeak Detector"]
        T004 --> T005["005 SessionController &\n10k History + .txt"]
        T005 --> T006["006 CLI / TUI &\n-a Search"]
        T006 --> T007["007 Single-Binary GUI\n(dlopen + Cyrillic)"]
        T007 --> T010["010 demo-leak &\nXvfb E2E Tests"]
        T010 --> T008["008 GitHub Actions\n0.1+ .deb (-Zxz)"]
        T008 --> T009["009 README &\nOS/PARSEC Guide"]
    end

    subgraph W2["Wave 2: Высокий (Field Ops, Multi-Session, Wayland/GPU, CI Watchdog & Doctor)"]
        direction LR
        T011["011 Multi-Display &\nXAUTHORITY Resolver"] --> T012["012 29-bit MaxClients &\nWM Proxy Health"]
        T012 --> T013["013 Baseline & Diff"]
        T013 --> T016["016 GPU DRM/DMA-BUF &\nNative Wayland"]
        T016 --> T017["017 JSON/CSV & Sanitized\nBug-Report Bundle"]
        T017 --> T018["018 QA/CI Watchdog &\nJUnit XML"]
        T018 --> T020["020 SSH/VM/RDP/VNC &\nFault-Injection Matrix"]
        T020 --> T021["021 display-inspector\ndoctor"]
    end

    subgraph W3["Wave 3: Средний (Deep XID Trace, Reclaim, Config & Soak/Fuzz Hardening)"]
        direction LR
        T014["014 Dual-Conn RECORD\nPer-XID Tracer"] --> T015["015 Safe KillClient\nOrphan Reclaim"]
        T015 --> T019["019 XDG config.toml &\nLive RU/EN Switch"]
        T019 --> T022["022 Parser Fuzzing,\n100k Soak & cargo-deny"]
    end

    W1 --> W2 --> W3
```

---

## 5. Recommended Crate Stack (To Confirm in Task `002` ADRs)

- **X11 Protocol (`core`):** `x11rb` (`features = ["res", "record", "randr", "render", "shm", "xfixes"]`) — 100% pure Safe Rust, pipelined request batching, direct access to underlying `RustConnection` stream for `set_read_timeout`/`set_write_timeout`, zero `libxcb.so` link dependency.
- **CLI & TUI (`cli`):** `clap` (derive) + `clap_complete` + `clap_mangen`, `ratatui` + `crossterm` (mature virtualized tables, `TestBackend` for deterministic UI snapshot tests).
- **Single-Binary GUI (`gui`):** `eframe` / `egui` + `egui_plot` + `egui_extras` (`TableBuilder` handles 10,000 virtualized rows at 60 FPS effortlessly), using `glow` (`dlopen` OpenGL 2.0 / `llvmpipe` compatible on Astra 1.7 Mesa) with pre-flight display/GL probing and software fallback investigation in `002`.
- **Serialization & Bundles:** `serde`, `serde_json`, `toml`, `csv`, `tar` + `flate2` (pure-Rust `.tar.gz` diagnostic bundles).
- **Quality & Governance:** `thiserror`, `tracing`, `proptest` (dev-dependency for parser fuzzing in `022`), `cargo-deny` (`MIT`-compatible dependency gate).
