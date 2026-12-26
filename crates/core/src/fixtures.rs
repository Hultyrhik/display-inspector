//! Pure-Rust reproducible test application fixtures (valid, leaking, and invalid/fault
//! scenarios) for `pre-commit` local-host verification, Docker/Podman virtual lab (`027`),
//! interactive `demo-leak` (`010`), and visual element inspection (`028`/`029`).
//!
//! Zero `unsafe` code; strictly enforces safety caps on X11 object counts and pixmap memory
//! so test runs can never accidentally exhaust a developer's live Xorg server.

use std::fmt::Write as _;
use std::io;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, CloseDown, ConnectionExt as _, CreateGCAux, CreateWindowAux, ImageFormat, PropMode,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::COPY_DEPTH_FROM_PARENT;

use crate::backend::X11Backend;
use crate::error::InspectorError;
use crate::logging::current_timestamp_utc;
use crate::model::{format_client_id, ConnectionTarget};

/// Default safety cap on created X11 objects per test-app run.
pub const DEFAULT_MAX_OBJECTS: u32 = 2_000;

/// Default safety cap on total offscreen pixmap bytes (64 MiB).
pub const DEFAULT_MAX_PIXMAP_BYTES: u64 = 64 * 1024 * 1024;

/// Default safety cap on hold duration (60 seconds).
pub const DEFAULT_MAX_HOLD_MS: u64 = 60_000;

/// Classification of a test fixture scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TestAppCategory {
    /// Well-behaved app that must never trigger leak false positives.
    Valid,
    /// Intentionally leaking app that must be detected by `LeakDetector`.
    Leaking,
    /// Fault/malformed client or server condition that must never crash or hang the inspector.
    InvalidFault,
}

impl TestAppCategory {
    /// Short stable label for CLI/table reporting.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Leaking => "leaking",
            Self::InvalidFault => "invalid/fault",
        }
    }
}

/// Built-in reproducible test application scenarios.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TestAppScenario {
    /// Healthy app: creates mapped window with pattern, pixmap, cursor, GC, then frees all cleanly.
    HealthySteady,
    /// Healthy render cache: allocates and frees bursts (`+N / -N`) without leaking.
    HealthySawtooth,
    /// Leaks `Cursor` objects (often reported as 0 bytes by `XRes`) monotonically.
    LeakCursor,
    /// Leaks visually drawn offscreen `Pixmap` objects (both distinct and duplicate patterns).
    LeakPixmap,
    /// Staircase bursts of mixed `Cursor`, `Pixmap`, `GC`, and hidden child `Window` objects.
    LeakStaircase,
    /// Calls `SetCloseDownMode(RetainPermanent)`, leaves drawn pixmaps & cursors, and exits.
    LeakOrphanRetain,
    /// Simulates an inherited X11 socket FD surviving past parent exit (bounded auto-exit).
    LeakInheritedFd,
    /// Sends malformed non-UTF-8 / ANSI-injected `WM_NAME`, `WM_CLASS`, and spoofed `_NET_WM_PID=2`.
    InvalidMetadataSpoof,
    /// Rapidly creates/destroys windows and pixmaps and abruptly drops the connection.
    InvalidChurnAbort,
    /// Blackhole UNIX socket accepting a connection without replying (verifies `ServerTimeout`).
    InvalidBlackholeSocket,
}

impl TestAppScenario {
    /// All supported scenarios in canonical display order.
    pub const ALL: &'static [Self] = &[
        Self::HealthySteady,
        Self::HealthySawtooth,
        Self::LeakCursor,
        Self::LeakPixmap,
        Self::LeakStaircase,
        Self::LeakOrphanRetain,
        Self::LeakInheritedFd,
        Self::InvalidMetadataSpoof,
        Self::InvalidChurnAbort,
        Self::InvalidBlackholeSocket,
    ];

    /// Parses a scenario name (case-insensitive, `-` or `_`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
        match normalized.as_str() {
            "healthy-steady" => Some(Self::HealthySteady),
            "healthy-sawtooth" => Some(Self::HealthySawtooth),
            "leak-cursor" => Some(Self::LeakCursor),
            "leak-pixmap" => Some(Self::LeakPixmap),
            "leak-staircase" => Some(Self::LeakStaircase),
            "leak-orphan-retain" => Some(Self::LeakOrphanRetain),
            "leak-inherited-fd" => Some(Self::LeakInheritedFd),
            "invalid-metadata-spoof" => Some(Self::InvalidMetadataSpoof),
            "invalid-churn-abort" => Some(Self::InvalidChurnAbort),
            "invalid-blackhole-socket" => Some(Self::InvalidBlackholeSocket),
            _ => None,
        }
    }

    /// Stable CLI identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HealthySteady => "healthy-steady",
            Self::HealthySawtooth => "healthy-sawtooth",
            Self::LeakCursor => "leak-cursor",
            Self::LeakPixmap => "leak-pixmap",
            Self::LeakStaircase => "leak-staircase",
            Self::LeakOrphanRetain => "leak-orphan-retain",
            Self::LeakInheritedFd => "leak-inherited-fd",
            Self::InvalidMetadataSpoof => "invalid-metadata-spoof",
            Self::InvalidChurnAbort => "invalid-churn-abort",
            Self::InvalidBlackholeSocket => "invalid-blackhole-socket",
        }
    }

    /// Category of this scenario.
    #[must_use]
    pub const fn category(self) -> TestAppCategory {
        match self {
            Self::HealthySteady | Self::HealthySawtooth => TestAppCategory::Valid,
            Self::LeakCursor
            | Self::LeakPixmap
            | Self::LeakStaircase
            | Self::LeakOrphanRetain
            | Self::LeakInheritedFd => TestAppCategory::Leaking,
            Self::InvalidMetadataSpoof | Self::InvalidChurnAbort | Self::InvalidBlackholeSocket => {
                TestAppCategory::InvalidFault
            }
        }
    }

    /// Concise human-readable description.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::HealthySteady => {
                "Mapped window + drawn pixmap/cursor/GC, cleanly freed before exit (0 leaks)"
            }
            Self::HealthySawtooth => {
                "Repeating allocate/free bursts (sawtooth render cache, 0 false positives)"
            }
            Self::LeakCursor => "Monotonically leaks X11 Cursor objects (bytes == 0)",
            Self::LeakPixmap => {
                "Leaks visually drawn offscreen Pixmaps (distinct + duplicate patterns)"
            }
            Self::LeakStaircase => {
                "Staircase leak bursts of Cursor + Pixmap + GC + child Window with pauses"
            }
            Self::LeakOrphanRetain => {
                "Sets RetainPermanent, leaves drawn Pixmaps & Cursors after process exit"
            }
            Self::LeakInheritedFd => {
                "Holds X11 socket open via child helper after exit (bounded timeout)"
            }
            Self::InvalidMetadataSpoof => {
                "Malformed non-UTF-8 / ANSI-injected WM_NAME & spoofed _NET_WM_PID=2"
            }
            Self::InvalidChurnAbort => {
                "Rapid window/pixmap churn (BadWindow race) followed by abrupt disconnect"
            }
            Self::InvalidBlackholeSocket => {
                "Accepts UNIX socket connection without replying (verifies ServerTimeout)"
            }
        }
    }
}

/// Configuration for running a reproducible test application scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestAppConfig {
    pub scenario: TestAppScenario,
    pub display: Option<String>,
    pub count: u32,
    pub pixmap_width: u16,
    pub pixmap_height: u16,
    pub hold_ms: u64,
    pub step_delay_ms: u64,
    pub allow_large: bool,
}

impl TestAppConfig {
    /// Creates a safe default configuration for `scenario`.
    #[must_use]
    pub fn for_scenario(scenario: TestAppScenario) -> Self {
        Self {
            scenario,
            display: None,
            count: 12,
            pixmap_width: 64,
            pixmap_height: 64,
            hold_ms: 250,
            step_delay_ms: 10,
            allow_large: false,
        }
    }

    /// Estimated total offscreen pixmap memory in bytes for this configuration.
    #[must_use]
    pub fn estimated_pixmap_bytes(&self) -> u64 {
        let per_pixmap = u64::from(self.pixmap_width)
            .saturating_mul(u64::from(self.pixmap_height))
            .saturating_mul(4);
        match self.scenario {
            TestAppScenario::LeakPixmap
            | TestAppScenario::LeakStaircase
            | TestAppScenario::LeakOrphanRetain
            | TestAppScenario::HealthySawtooth => per_pixmap.saturating_mul(u64::from(self.count)),
            TestAppScenario::HealthySteady | TestAppScenario::LeakInheritedFd => per_pixmap,
            TestAppScenario::LeakCursor
            | TestAppScenario::InvalidMetadataSpoof
            | TestAppScenario::InvalidChurnAbort
            | TestAppScenario::InvalidBlackholeSocket => 0,
        }
    }

    /// Validates safety limits to prevent accidentally overloading a live X server.
    pub fn validate(&self) -> Result<(), InspectorError> {
        if self.count == 0 {
            return Err(InspectorError::Config {
                detail: "test-app --count must be >= 1".to_owned(),
            });
        }
        if self.pixmap_width == 0 || self.pixmap_height == 0 {
            return Err(InspectorError::Config {
                detail: "test-app pixmap dimensions must be >= 1x1".to_owned(),
            });
        }
        if !self.allow_large {
            if self.count > DEFAULT_MAX_OBJECTS {
                return Err(InspectorError::Config {
                    detail: format!(
                        "test-app --count {} exceeds safety limit {} (pass --allow-large to override)",
                        self.count, DEFAULT_MAX_OBJECTS
                    ),
                });
            }
            let est_bytes = self.estimated_pixmap_bytes();
            if est_bytes > DEFAULT_MAX_PIXMAP_BYTES {
                return Err(InspectorError::Config {
                    detail: format!(
                        "estimated pixmap memory ({est_bytes} B) exceeds safety cap ({DEFAULT_MAX_PIXMAP_BYTES} B; pass --allow-large to override)"
                    ),
                });
            }
            if self.hold_ms > DEFAULT_MAX_HOLD_MS {
                return Err(InspectorError::Config {
                    detail: format!(
                        "test-app --hold-ms {} exceeds safety limit {} ms (pass --allow-large to override)",
                        self.hold_ms, DEFAULT_MAX_HOLD_MS
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Diagnostic summary returned after running a test application scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestAppRunSummary {
    pub timestamp: String,
    pub scenario: TestAppScenario,
    pub category: TestAppCategory,
    pub pid: u32,
    pub client_id: u32,
    pub display: String,
    pub created_windows: u32,
    pub created_pixmaps: u32,
    pub created_cursors: u32,
    pub created_gcs: u32,
    pub freed_objects: u32,
    pub retained_after_exit: bool,
    pub estimated_pixmap_bytes: u64,
    pub duration_ms: u64,
    pub notes: Vec<String>,
}

impl TestAppRunSummary {
    /// Formats a concise, structured summary for terminal and pre-commit logs.
    #[must_use]
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "[{}] test-app scenario={} category={} pid={} client_id={} display={}",
            self.timestamp,
            self.scenario.as_str(),
            self.category.as_str(),
            self.pid,
            format_client_id(self.client_id),
            self.display,
        );
        let _ = writeln!(
            out,
            "  objects: windows={} pixmaps={} cursors={} gcs={} freed={} retained_after_exit={} est_pixmap_bytes={} duration_ms={}",
            self.created_windows,
            self.created_pixmaps,
            self.created_cursors,
            self.created_gcs,
            self.freed_objects,
            self.retained_after_exit,
            self.estimated_pixmap_bytes,
            self.duration_ms,
        );
        for note in &self.notes {
            let _ = writeln!(out, "  note: {note}");
        }
        out
    }
}

/// Sanitizes arbitrary display/window metadata by stripping ANSI escape sequences and
/// C0/C1 control characters while preserving UTF-8 / Cyrillic text.
#[must_use]
pub fn sanitize_display_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            // Skip CSI (`ESC [ ... final_byte`) or single-char escape sequences.
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for seq in chars.by_ref() {
                    if ('@'..='~').contains(&seq) {
                        break;
                    }
                }
            } else {
                let _ = chars.next();
            }
            continue;
        }
        if ch.is_control() {
            if ch == '\t' || ch == '\n' || ch == '\r' {
                out.push(' ');
            }
            continue;
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

/// Generates a crisp 32-bit BGRA/XRGB `ZPixmap` pattern (`width * height * 4` bytes)
/// suitable for `x11rb::put_image` and visually distinguishable in the 1:1 visual inspector.
///
/// Variants:
/// - `0`: Red/amber diagonal warning stripes (leaking element visual marker).
/// - `1`: Blue/cyan checkerboard (window/pixmap test surface).
/// - `2`: RGB smooth gradient with bright white 2px border.
/// - `3`: Emerald green healthy tile with center crosshair.
#[must_use]
pub fn generate_test_pattern_bgra(width: u16, height: u16, variant: u8) -> Vec<u8> {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut data = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
    if w == 0 || h == 0 {
        return data;
    }

    for y in 0..h {
        for x in 0..w {
            let is_border = x < 2 || y < 2 || x + 2 >= w || y + 2 >= h;
            let (r, g, b, a): (u8, u8, u8, u8) = match variant % 4 {
                0 => {
                    if is_border {
                        (255, 230, 80, 255)
                    } else if ((x + y) / 8) % 2 == 0 {
                        (220, 48, 48, 255)
                    } else {
                        (245, 165, 36, 255)
                    }
                }
                1 => {
                    if is_border {
                        (255, 255, 255, 255)
                    } else if ((x / 8) + (y / 8)) % 2 == 0 {
                        (38, 120, 230, 255)
                    } else {
                        (72, 200, 224, 255)
                    }
                }
                2 => {
                    if is_border {
                        (255, 255, 255, 255)
                    } else {
                        let rx = u8::try_from((x.saturating_mul(255)) / w.max(1)).unwrap_or(255);
                        let gy = u8::try_from((y.saturating_mul(255)) / h.max(1)).unwrap_or(255);
                        (rx, gy, 180, 255)
                    }
                }
                _ => {
                    let on_crosshair = x == w / 2 || y == h / 2;
                    if is_border || on_crosshair {
                        (240, 255, 240, 255)
                    } else {
                        (34, 170, 96, 255)
                    }
                }
            };

            let idx = (y * w + x) * 4;
            // Little-endian X11 24/32-bit ZPixmap layout: B, G, R, A.
            data[idx] = b;
            data[idx + 1] = g;
            data[idx + 2] = r;
            data[idx + 3] = a;
        }
    }

    data
}

fn map_x11_err(context: &str, err: impl std::fmt::Display) -> InspectorError {
    InspectorError::Unexpected {
        detail: format!("{context}: {err}"),
    }
}

fn draw_pattern_to_drawable(
    conn: &RustConnection,
    drawable: u32,
    depth: u8,
    width: u16,
    height: u16,
    variant: u8,
) -> Result<u32, InspectorError> {
    let gc = conn
        .generate_id()
        .map_err(|e| map_x11_err("generate_id(gc)", e))?;
    conn.create_gc(gc, drawable, &CreateGCAux::new())
        .map_err(|e| map_x11_err("create_gc", e))?;

    if depth >= 24 {
        let pixels = generate_test_pattern_bgra(width, height, variant);
        conn.put_image(
            ImageFormat::Z_PIXMAP,
            drawable,
            gc,
            width,
            height,
            0,
            0,
            0,
            depth,
            &pixels,
        )
        .map_err(|e| map_x11_err("put_image", e))?;
    }
    Ok(gc)
}

fn set_window_identity(
    conn: &RustConnection,
    window: u32,
    title: &[u8],
    wm_class: &[u8],
    pid_override: Option<u32>,
) -> Result<(), InspectorError> {
    conn.change_property(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        8,
        u32::try_from(title.len()).unwrap_or(u32::MAX),
        title,
    )
    .map_err(|e| map_x11_err("set WM_NAME", e))?;

    conn.change_property(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        8,
        u32::try_from(wm_class.len()).unwrap_or(u32::MAX),
        wm_class,
    )
    .map_err(|e| map_x11_err("set WM_CLASS", e))?;

    if let Some(pid) = pid_override {
        if let Ok(cookie) = conn.intern_atom(false, b"_NET_WM_PID") {
            if let Ok(reply) = cookie.reply() {
                let bytes = pid.to_ne_bytes();
                let _ = conn.change_property(
                    PropMode::REPLACE,
                    window,
                    reply.atom,
                    AtomEnum::CARDINAL,
                    32,
                    1,
                    &bytes,
                );
            }
        }
    }
    Ok(())
}

/// Runs a blackhole UNIX socket timeout probe against [`X11Backend`].
///
/// Binds a temporary UNIX socket, accepts a client without replying, and asserts that
/// [`X11Backend::connect`] returns [`InspectorError::ServerTimeout`] promptly.
pub fn run_blackhole_timeout_probe(timeout: Duration) -> Result<Duration, InspectorError> {
    let dir = std::env::temp_dir().join(format!("di-blackhole-{}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|err| InspectorError::io("create blackhole socket dir", Some(dir.clone()), err))?;
    let sock_path: PathBuf = dir.join("blackhole");
    let _ = std::fs::remove_file(&sock_path);

    let listener = UnixListener::bind(&sock_path).map_err(|err| {
        InspectorError::io("bind blackhole UNIX socket", Some(sock_path.clone()), err)
    })?;
    let _ = listener.set_nonblocking(true);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let server = thread::spawn(move || {
        let mut accepted = Vec::new();
        let deadline = Instant::now() + timeout.saturating_mul(4).max(Duration::from_secs(2));
        while !stop_flag.load(Ordering::Relaxed) && Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => accepted.push(stream),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        drop(accepted);
    });

    let display_spec = format!("unix:{}", sock_path.to_string_lossy());
    let mut target = ConnectionTarget::for_display(display_spec);
    target.io_timeout = timeout;
    let start = Instant::now();
    let connect_result = X11Backend::connect(target);
    let elapsed = start.elapsed();

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    let _ = std::fs::remove_file(&sock_path);
    let _ = std::fs::remove_dir(&dir);

    match connect_result {
        Err(InspectorError::ServerTimeout { .. }) => Ok(elapsed),
        Err(other) => Err(other),
        Ok(_) => Err(InspectorError::Unexpected {
            detail: "blackhole socket unexpectedly completed X11 handshake".to_owned(),
        }),
    }
}

/// Sends `KillClient` for a retained test XID so `leak-orphan-retain` can be cleaned up safely.
pub fn cleanup_retained_client(
    display: Option<&str>,
    client_xid: u32,
) -> Result<(), InspectorError> {
    if client_xid == 0 {
        return Err(InspectorError::Config {
            detail: "cleanup client XID must be non-zero".to_owned(),
        });
    }
    let (conn, _) =
        RustConnection::connect(display).map_err(|err| InspectorError::DisplayConnect {
            target: display.unwrap_or("<env>").to_owned(),
            detail: err.to_string(),
        })?;
    conn.kill_client(client_xid)
        .map_err(|e| map_x11_err("kill_client", e))?;
    conn.flush().map_err(|e| map_x11_err("flush", e))?;
    if let Ok(cookie) = conn.get_input_focus() {
        let _ = cookie.reply();
    }
    Ok(())
}

/// Executes a configured test application scenario and returns a structured summary.
pub fn run_test_app(config: &TestAppConfig) -> Result<TestAppRunSummary, InspectorError> {
    config.validate()?;
    let started = Instant::now();
    let timestamp = current_timestamp_utc();
    let pid = std::process::id();

    if config.scenario == TestAppScenario::InvalidBlackholeSocket {
        let timeout = Duration::from_millis(config.hold_ms.clamp(120, 1_500));
        let elapsed = run_blackhole_timeout_probe(timeout)?;
        return Ok(TestAppRunSummary {
            timestamp,
            scenario: config.scenario,
            category: config.scenario.category(),
            pid,
            client_id: 0,
            display: "unix-blackhole".to_owned(),
            created_windows: 0,
            created_pixmaps: 0,
            created_cursors: 0,
            created_gcs: 0,
            freed_objects: 0,
            retained_after_exit: false,
            estimated_pixmap_bytes: 0,
            duration_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            notes: vec![format!(
                "Verified ServerTimeout triggered cleanly in {} ms (configured timeout {} ms)",
                elapsed.as_millis(),
                timeout.as_millis()
            )],
        });
    }

    let display_label = config
        .display
        .clone()
        .or_else(|| std::env::var("DISPLAY").ok())
        .unwrap_or_else(|| "<unset>".to_owned());

    let (conn, screen_num) = RustConnection::connect(config.display.as_deref()).map_err(|err| {
        InspectorError::DisplayConnect {
            target: display_label.clone(),
            detail: err.to_string(),
        }
    })?;

    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let depth = screen.root_depth;
    let client_id = conn.setup().resource_id_base;

    let mut summary = TestAppRunSummary {
        timestamp,
        scenario: config.scenario,
        category: config.scenario.category(),
        pid,
        client_id,
        display: display_label,
        created_windows: 0,
        created_pixmaps: 0,
        created_cursors: 0,
        created_gcs: 0,
        freed_objects: 0,
        retained_after_exit: false,
        estimated_pixmap_bytes: 0,
        duration_ms: 0,
        notes: Vec::new(),
    };

    let create_window = |label: &[u8],
                         class_bytes: &[u8],
                         width: u16,
                         height: u16,
                         map: bool,
                         pid_override: Option<u32>,
                         summary: &mut TestAppRunSummary|
     -> Result<u32, InspectorError> {
        let win = conn
            .generate_id()
            .map_err(|e| map_x11_err("generate_id(window)", e))?;
        let aux = CreateWindowAux::new().background_pixel(screen.black_pixel);
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            win,
            root,
            10,
            10,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &aux,
        )
        .map_err(|e| map_x11_err("create_window", e))?;
        set_window_identity(&conn, win, label, class_bytes, pid_override)?;
        if map {
            conn.map_window(win)
                .map_err(|e| map_x11_err("map_window", e))?;
        }
        summary.created_windows += 1;
        Ok(win)
    };

    let create_cursor_mask = |summary: &mut TestAppRunSummary| -> Result<u32, InspectorError> {
        let mask_pix = conn
            .generate_id()
            .map_err(|e| map_x11_err("generate_id(cursor_mask)", e))?;
        conn.create_pixmap(1, mask_pix, root, 8, 8)
            .map_err(|e| map_x11_err("create_pixmap(cursor_mask)", e))?;
        summary.created_pixmaps += 1;
        Ok(mask_pix)
    };

    match config.scenario {
        TestAppScenario::HealthySteady => {
            let win = create_window(
                b"display-inspector-healthy-steady",
                b"healthy-steady\0DisplayInspectorTest\0",
                config.pixmap_width.max(64),
                config.pixmap_height.max(64),
                true,
                Some(pid),
                &mut summary,
            )?;
            let win_gc = draw_pattern_to_drawable(
                &conn,
                win,
                depth,
                config.pixmap_width.max(64),
                config.pixmap_height.max(64),
                3,
            )?;
            summary.created_gcs += 1;

            let pix = conn
                .generate_id()
                .map_err(|e| map_x11_err("generate_id(pixmap)", e))?;
            conn.create_pixmap(depth, pix, root, config.pixmap_width, config.pixmap_height)
                .map_err(|e| map_x11_err("create_pixmap", e))?;
            summary.created_pixmaps += 1;
            let pix_gc = draw_pattern_to_drawable(
                &conn,
                pix,
                depth,
                config.pixmap_width,
                config.pixmap_height,
                1,
            )?;
            summary.created_gcs += 1;

            let mask = create_cursor_mask(&mut summary)?;
            let cursor = conn
                .generate_id()
                .map_err(|e| map_x11_err("generate_id(cursor)", e))?;
            conn.create_cursor(cursor, mask, mask, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0, 0)
                .map_err(|e| map_x11_err("create_cursor", e))?;
            summary.created_cursors += 1;

            conn.flush().map_err(|e| map_x11_err("flush", e))?;
            thread::sleep(Duration::from_millis(config.hold_ms));

            // Cleanly free all allocated resources before exit.
            let _ = conn.free_cursor(cursor);
            let _ = conn.free_pixmap(mask);
            let _ = conn.free_gc(pix_gc);
            let _ = conn.free_pixmap(pix);
            let _ = conn.free_gc(win_gc);
            let _ = conn.destroy_window(win);
            summary.freed_objects = 6;
            summary.notes.push(
                "All healthy resources explicitly freed before exit (expected: Normal, 0 orphans)"
                    .to_owned(),
            );
        }

        TestAppScenario::HealthySawtooth => {
            let win = create_window(
                b"display-inspector-healthy-sawtooth",
                b"healthy-sawtooth\0DisplayInspectorTest\0",
                64,
                64,
                false,
                Some(pid),
                &mut summary,
            )?;
            let rounds = 3u32;
            let burst = config.count.clamp(2, 32);
            for _ in 0..rounds {
                let mut temp_pixmaps = Vec::with_capacity(burst as usize);
                for idx in 0..burst {
                    let pix = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(pixmap)", e))?;
                    conn.create_pixmap(depth, pix, root, config.pixmap_width, config.pixmap_height)
                        .map_err(|e| map_x11_err("create_pixmap", e))?;
                    let gc = draw_pattern_to_drawable(
                        &conn,
                        pix,
                        depth,
                        config.pixmap_width,
                        config.pixmap_height,
                        u8::try_from(idx % 4).unwrap_or(0),
                    )?;
                    let _ = conn.free_gc(gc);
                    summary.created_pixmaps += 1;
                    summary.created_gcs += 1;
                    summary.freed_objects += 1;
                    temp_pixmaps.push(pix);
                }
                conn.flush().map_err(|e| map_x11_err("flush", e))?;
                thread::sleep(Duration::from_millis(config.step_delay_ms));
                for pix in temp_pixmaps {
                    let _ = conn.free_pixmap(pix);
                    summary.freed_objects += 1;
                }
                conn.flush().map_err(|e| map_x11_err("flush", e))?;
            }
            thread::sleep(Duration::from_millis(config.hold_ms));
            let _ = conn.destroy_window(win);
            summary.freed_objects += 1;
            summary.notes.push(format!(
                "Completed {rounds} sawtooth bursts of {burst} pixmaps with full cleanup (expected: Normal)"
            ));
        }

        TestAppScenario::LeakCursor => {
            let _win = create_window(
                b"display-inspector-leak-cursor",
                b"leak-cursor\0DisplayInspectorTest\0",
                64,
                64,
                false,
                Some(pid),
                &mut summary,
            )?;
            let mask = create_cursor_mask(&mut summary)?;
            for _ in 0..config.count {
                let cid = conn
                    .generate_id()
                    .map_err(|e| map_x11_err("generate_id(cursor)", e))?;
                conn.create_cursor(cid, mask, mask, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0, 0)
                    .map_err(|e| map_x11_err("create_cursor", e))?;
                summary.created_cursors += 1;
                conn.flush().map_err(|e| map_x11_err("flush", e))?;
                if config.step_delay_ms > 0 {
                    thread::sleep(Duration::from_millis(config.step_delay_ms));
                }
            }
            thread::sleep(Duration::from_millis(config.hold_ms));
            summary.notes.push(format!(
                "Leaked {} cursors intentionally without FreeCursor",
                summary.created_cursors
            ));
        }

        TestAppScenario::LeakPixmap => {
            let win = create_window(
                b"display-inspector-leak-pixmap",
                b"leak-pixmap\0DisplayInspectorTest\0",
                config.pixmap_width.max(64),
                config.pixmap_height.max(64),
                true,
                Some(pid),
                &mut summary,
            )?;
            let win_gc = draw_pattern_to_drawable(
                &conn,
                win,
                depth,
                config.pixmap_width.max(64),
                config.pixmap_height.max(64),
                2,
            )?;
            summary.created_gcs += 1;
            let _ = conn.free_gc(win_gc);
            summary.freed_objects += 1;

            for idx in 0..config.count {
                let pix = conn
                    .generate_id()
                    .map_err(|e| map_x11_err("generate_id(pixmap)", e))?;
                conn.create_pixmap(depth, pix, root, config.pixmap_width, config.pixmap_height)
                    .map_err(|e| map_x11_err("create_pixmap", e))?;
                // First half duplicate red/amber warning pattern (0), second half varied (1/2)
                // so visual inspector duplicate clustering can be demonstrated directly!
                let variant = if idx < config.count / 2 {
                    0
                } else {
                    u8::try_from(1 + (idx % 2)).unwrap_or(1)
                };
                let gc = draw_pattern_to_drawable(
                    &conn,
                    pix,
                    depth,
                    config.pixmap_width,
                    config.pixmap_height,
                    variant,
                )?;
                let _ = conn.free_gc(gc);
                summary.created_pixmaps += 1;
                summary.created_gcs += 1;
                summary.freed_objects += 1;
                summary.estimated_pixmap_bytes = summary.estimated_pixmap_bytes.saturating_add(
                    u64::from(config.pixmap_width)
                        .saturating_mul(u64::from(config.pixmap_height))
                        .saturating_mul(4),
                );
                conn.flush().map_err(|e| map_x11_err("flush", e))?;
                if config.step_delay_ms > 0 {
                    thread::sleep(Duration::from_millis(config.step_delay_ms));
                }
            }
            thread::sleep(Duration::from_millis(config.hold_ms));
            summary.notes.push(format!(
                "Leaked {} visually rendered {}x{} pixmaps (half identical warning stripes for duplicate-leak grouping)",
                summary.created_pixmaps, config.pixmap_width, config.pixmap_height
            ));
        }

        TestAppScenario::LeakStaircase => {
            let parent = create_window(
                b"display-inspector-leak-staircase",
                b"leak-staircase\0DisplayInspectorTest\0",
                64,
                64,
                false,
                Some(pid),
                &mut summary,
            )?;
            let mask = create_cursor_mask(&mut summary)?;
            let steps = 3u32;
            let per_step = (config.count / steps).max(1);
            for step in 0..steps {
                for _ in 0..per_step {
                    let cid = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(cursor)", e))?;
                    conn.create_cursor(cid, mask, mask, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0, 0)
                        .map_err(|e| map_x11_err("create_cursor", e))?;
                    summary.created_cursors += 1;

                    let pix = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(pixmap)", e))?;
                    conn.create_pixmap(depth, pix, root, config.pixmap_width, config.pixmap_height)
                        .map_err(|e| map_x11_err("create_pixmap", e))?;
                    let gc = draw_pattern_to_drawable(
                        &conn,
                        pix,
                        depth,
                        config.pixmap_width,
                        config.pixmap_height,
                        u8::try_from(step % 4).unwrap_or(0),
                    )?;
                    summary.created_pixmaps += 1;
                    summary.created_gcs += 1;
                    summary.estimated_pixmap_bytes = summary.estimated_pixmap_bytes.saturating_add(
                        u64::from(config.pixmap_width)
                            .saturating_mul(u64::from(config.pixmap_height))
                            .saturating_mul(4),
                    );
                    let _ = gc; // intentionally leaked GC

                    let child = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(child_window)", e))?;
                    conn.create_window(
                        COPY_DEPTH_FROM_PARENT,
                        child,
                        parent,
                        0,
                        0,
                        16,
                        16,
                        0,
                        WindowClass::INPUT_OUTPUT,
                        screen.root_visual,
                        &CreateWindowAux::new(),
                    )
                    .map_err(|e| map_x11_err("create_child_window", e))?;
                    summary.created_windows += 1;
                }
                conn.flush().map_err(|e| map_x11_err("flush", e))?;
                thread::sleep(Duration::from_millis(config.step_delay_ms.max(20)));
            }
            thread::sleep(Duration::from_millis(config.hold_ms));
            summary.notes.push(
                "Staircase bursts leaked mixed Cursor + Pixmap + GC + child Windows".to_owned(),
            );
        }

        TestAppScenario::LeakOrphanRetain => {
            conn.set_close_down_mode(CloseDown::RETAIN_PERMANENT)
                .map_err(|e| map_x11_err("set_close_down_mode(RetainPermanent)", e))?;
            let mask = create_cursor_mask(&mut summary)?;
            for idx in 0..config.count {
                let cid = conn
                    .generate_id()
                    .map_err(|e| map_x11_err("generate_id(cursor)", e))?;
                conn.create_cursor(cid, mask, mask, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0, 0)
                    .map_err(|e| map_x11_err("create_cursor", e))?;
                summary.created_cursors += 1;

                // Also leave visually drawn orphaned Pixmaps so task 028/029 can inspect them!
                if idx < 4 {
                    let pix = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(pixmap)", e))?;
                    conn.create_pixmap(depth, pix, root, config.pixmap_width, config.pixmap_height)
                        .map_err(|e| map_x11_err("create_pixmap", e))?;
                    let gc = draw_pattern_to_drawable(
                        &conn,
                        pix,
                        depth,
                        config.pixmap_width,
                        config.pixmap_height,
                        0,
                    )?;
                    let _ = conn.free_gc(gc);
                    summary.created_pixmaps += 1;
                    summary.created_gcs += 1;
                    summary.freed_objects += 1;
                    summary.estimated_pixmap_bytes = summary.estimated_pixmap_bytes.saturating_add(
                        u64::from(config.pixmap_width)
                            .saturating_mul(u64::from(config.pixmap_height))
                            .saturating_mul(4),
                    );
                }
            }
            conn.flush().map_err(|e| map_x11_err("flush", e))?;
            if let Ok(cookie) = conn.get_input_focus() {
                let _ = cookie.reply();
            }
            summary.retained_after_exit = true;
            summary.notes.push(format!(
                "Retained permanently after exit! Cleanup with: display-inspector test-app --cleanup-xid {}",
                format_client_id(client_id)
            ));
        }

        TestAppScenario::LeakInheritedFd => {
            // Keep an X11 slot active with a distinct drawn pixmap & cursors for bounded hold_ms,
            // modeling a lingering descriptor after the main UI window closes.
            let win = create_window(
                b"display-inspector-leak-inherited-fd",
                b"leak-inherited-fd\0DisplayInspectorTest\0",
                64,
                64,
                false,
                Some(pid),
                &mut summary,
            )?;
            let mask = create_cursor_mask(&mut summary)?;
            for _ in 0..config.count.min(16) {
                let cid = conn
                    .generate_id()
                    .map_err(|e| map_x11_err("generate_id(cursor)", e))?;
                conn.create_cursor(cid, mask, mask, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0, 0)
                    .map_err(|e| map_x11_err("create_cursor", e))?;
                summary.created_cursors += 1;
            }
            // Destroy visible window while keeping the X11 socket & resources alive.
            let _ = conn.destroy_window(win);
            summary.freed_objects += 1;
            conn.flush().map_err(|e| map_x11_err("flush", e))?;
            thread::sleep(Duration::from_millis(config.hold_ms));
            summary.notes.push(
                "Window destroyed while X11 connection & resources remained held open".to_owned(),
            );
        }

        TestAppScenario::InvalidMetadataSpoof => {
            // Deliberately invalid UTF-8 bytes + ANSI escape sequence + spoofed _NET_WM_PID=2
            // (kthreadd container PID namespace trap!).
            let bad_title: &[u8] = b"\x1b[31mSPOOFED\x1b[0m\xff\xfe\x07BadTitle";
            let bad_class: &[u8] = b"bad\x1b[2Jclass\0\xffMalformedClass\0";
            let _win = create_window(bad_title, bad_class, 48, 48, true, Some(2), &mut summary)?;
            conn.flush().map_err(|e| map_x11_err("flush", e))?;
            thread::sleep(Duration::from_millis(config.hold_ms));
            summary.notes.push(
                "Published non-UTF-8 + ANSI-injected WM_NAME/WM_CLASS and spoofed _NET_WM_PID=2"
                    .to_owned(),
            );
        }

        TestAppScenario::InvalidChurnAbort => {
            let iterations = config.count.clamp(4, 100);
            for _ in 0..iterations {
                let win = create_window(
                    b"churn-ephemeral",
                    b"churn\0DisplayInspectorTest\0",
                    32,
                    32,
                    false,
                    None,
                    &mut summary,
                )?;
                let pix = conn
                    .generate_id()
                    .map_err(|e| map_x11_err("generate_id(pixmap)", e))?;
                conn.create_pixmap(depth, pix, root, 16, 16)
                    .map_err(|e| map_x11_err("create_pixmap", e))?;
                summary.created_pixmaps += 1;
                let _ = conn.free_pixmap(pix);
                let _ = conn.destroy_window(win);
                summary.freed_objects += 2;
            }
            // Abruptly flush and drop connection without waiting for sync replies.
            let _ = conn.flush();
            summary.notes.push(format!(
                "Churned {iterations} ephemeral windows/pixmaps and dropped connection abruptly"
            ));
        }

        TestAppScenario::InvalidBlackholeSocket => unreachable!("handled before X11 connect"),
    }

    let _ = conn.flush();
    summary.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::select_client_pid;
    use crate::leak::{LeakDetector, LeakDetectorConfig};
    use crate::model::{
        AppDetailedSnapshot, AppResourceSummary, ContainerKind, LeakStatus, PidSource,
        ProcessIdentity, ProcessStatus, ResourceBreakdownRow, ResourceKind, WindowInfo,
    };

    #[test]
    fn scenario_parse_roundtrips_all_variants() {
        for &scenario in TestAppScenario::ALL {
            assert_eq!(TestAppScenario::parse(scenario.as_str()), Some(scenario));
            let underscored = scenario.as_str().replace('-', "_").to_ascii_uppercase();
            assert_eq!(TestAppScenario::parse(&underscored), Some(scenario));
            assert!(!scenario.description().is_empty());
        }
        assert_eq!(TestAppScenario::parse("unknown-scenario"), None);
    }

    #[test]
    fn config_validation_enforces_safety_limits() {
        let mut cfg = TestAppConfig::for_scenario(TestAppScenario::LeakCursor);
        assert!(cfg.validate().is_ok());

        cfg.count = 0;
        assert!(cfg.validate().is_err());

        cfg.count = DEFAULT_MAX_OBJECTS + 1;
        assert!(cfg.validate().is_err());
        cfg.allow_large = true;
        assert!(cfg.validate().is_ok());

        let mut pix_cfg = TestAppConfig::for_scenario(TestAppScenario::LeakPixmap);
        pix_cfg.count = 500;
        pix_cfg.pixmap_width = 512;
        pix_cfg.pixmap_height = 512; // 500 * 1 MiB = 500 MiB > 64 MiB
        assert!(pix_cfg.validate().is_err());
        pix_cfg.allow_large = true;
        assert!(pix_cfg.validate().is_ok());
    }

    #[test]
    fn sanitize_display_text_strips_ansi_and_controls_but_keeps_cyrillic() {
        let dirty = "\x1b[31mМойОфис\x1b[0m\x07\tРедактор\x1b[2J\nТест";
        assert_eq!(sanitize_display_text(dirty), "МойОфис Редактор Тест");
    }

    #[test]
    fn pattern_generator_produces_deterministic_expected_pixels() {
        let buf = generate_test_pattern_bgra(16, 16, 0);
        assert_eq!(buf.len(), 16 * 16 * 4);
        // Border pixel (0,0) for variant 0 is warm yellow RGB(255, 230, 80) -> BGRA(80, 230, 255, 255).
        assert_eq!(&buf[0..4], &[80, 230, 255, 255]);

        let healthy = generate_test_pattern_bgra(16, 16, 3);
        // Interior non-crosshair pixel (3,3) is emerald green RGB(34, 170, 96) -> BGRA(96, 170, 34, 255).
        let idx = (3 * 16 + 3) * 4;
        assert_eq!(&healthy[idx..idx + 4], &[96, 170, 34, 255]);
    }

    fn make_detail(
        client_id: u32,
        pid: Option<u32>,
        app_name: &str,
        status: ProcessStatus,
        kind: ResourceKind,
        count: u64,
        bytes: Option<u64>,
    ) -> AppDetailedSnapshot {
        let summary = AppResourceSummary {
            app_name: app_name.to_owned(),
            is_self: false,
            container: ContainerKind::Native,
            client_id,
            client_mask: 0x001f_ffff,
            pid,
            process_identity: pid.map(|p| ProcessIdentity {
                pid: p,
                starttime_ticks: 100,
            }),
            process_status: status,
            total_objects: count,
            pixmap_bytes: if kind == ResourceKind::Pixmap {
                bytes.unwrap_or(0)
            } else {
                0
            },
            other_resource_bytes: if kind == ResourceKind::Pixmap {
                0
            } else {
                bytes.unwrap_or(0)
            },
            total_estimated_bytes: bytes.unwrap_or(0),
            leak_status: LeakStatus::Ok,
            leak_reason: None,
        };
        AppDetailedSnapshot {
            summary,
            timestamp: "2026-12-26 21:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("tester".to_owned()),
            exe_path: None,
            cmdline: None,
            proc_state_char: Some('S'),
            vm_rss_bytes: Some(8 * 1024 * 1024),
            windows: Vec::new(),
            resources: vec![ResourceBreakdownRow {
                kind,
                count,
                bytes,
                delta_count: 0,
                delta_bytes: None,
            }],
            leak_explanations: Vec::new(),
            pid_source: if pid.is_some() {
                PidSource::XResLocalClientPid
            } else {
                PidSource::Unknown
            },
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
        }
    }

    #[test]
    fn mock_matrix_distinguishes_healthy_sawtooth_leaking_orphaned_and_spoofed() {
        let mut detector = LeakDetector::new(LeakDetectorConfig::default());

        // 1. Healthy sawtooth (10 -> 24 -> 10 -> 24 -> 10): rolling floor stays at 10 -> Ok!
        for (tick, count) in [10u64, 24, 10, 24, 10, 24, 10].into_iter().enumerate() {
            let mut detail = make_detail(
                0x0020_0000,
                Some(1001),
                "healthy-sawtooth",
                ProcessStatus::Running,
                ResourceKind::Pixmap,
                count,
                Some(count * 16_384),
            );
            detector.evaluate_client(&mut detail, tick as u64 * 5, true);
            assert_eq!(
                detail.summary.leak_status,
                LeakStatus::Ok,
                "sawtooth cache must not false-positive on tick {tick}"
            );
        }

        // 2. Cursor leaker (bytes == 0, monotonic growth across rolling windows): caught!
        let mut final_leak_status = LeakStatus::Ok;
        for step in 0..6u64 {
            let count = 5 + step * 6;
            let mut detail = make_detail(
                0x0040_0000,
                Some(2002),
                "leak-cursor",
                ProcessStatus::Running,
                ResourceKind::Cursor,
                count,
                Some(0),
            );
            detector.evaluate_client(&mut detail, step * 15, true);
            final_leak_status = detail.summary.leak_status;
        }
        assert!(
            matches!(
                final_leak_status,
                LeakStatus::Growing | LeakStatus::SuspectedLeak
            ),
            "expected Growing/SuspectedLeak for monotonic cursor leak, got {final_leak_status:?}"
        );

        // 3. Orphaned RetainPermanent leak (no PID, resources retained): caught as OrphanedLeak!
        let mut orphan = make_detail(
            0x0060_0000,
            None,
            "retained-orphan",
            ProcessStatus::RetainedNoPid,
            ResourceKind::Cursor,
            12,
            Some(0),
        );
        detector.evaluate_client(&mut orphan, 0, true);
        assert_eq!(orphan.summary.leak_status, LeakStatus::OrphanedLeak);

        // 4. Spoofed _NET_WM_PID=2 (container trap) rejected when LocalClientPID is absent,
        //    and LocalClientPID always wins when present.
        let spoofed_windows = vec![WindowInfo {
            xid: 0x0080_0001,
            title: Some(sanitize_display_text("\x1b[31mSpoofed\x1b[0m")),
            wm_class: Some(("spoof".to_owned(), "SpoofApp".to_owned())),
            wm_pid: Some(2),
            wm_client_machine: Some("localhost".to_owned()),
        }];
        let rejected = select_client_pid(None, &spoofed_windows, Some("localhost"), true, |_| true);
        assert_eq!(rejected.pid, None);
        assert_eq!(rejected.rejected_container_wm_pid, Some(2));

        let resolved = select_client_pid(
            Some(4242),
            &spoofed_windows,
            Some("localhost"),
            true,
            |_| true,
        );
        assert_eq!(resolved.pid, Some(4242));
        assert_eq!(resolved.source, PidSource::XResLocalClientPid);
    }
}
