//! Pure-Rust reproducible test application fixtures (valid, leaking, and invalid/fault
//! scenarios) for `pre-commit` local-host verification, Docker/Podman virtual lab (`027`),
//! interactive `demo-leak` (`010`), and visual element inspection (`028`/`029`).
//!
//! Zero `unsafe` code; strictly enforces safety caps on X11 object counts and pixmap memory
//! so test runs can never accidentally exhaust a developer's live Xorg server.

use std::fmt::Write as _;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, CloseDown, ConnectionExt as _, CreateGCAux, CreateWindowAux, ImageFormat, PropMode,
    WindowClass,
};
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::COPY_DEPTH_FROM_PARENT;
use x11rb_protocol::parse_display::parse_display;

use crate::backend::{load_xauth_credentials, map_connect_error, X11Backend};
use crate::error::InspectorError;
use crate::logging::current_timestamp_utc;
use crate::model::{format_client_id, ConnectionTarget};
use crate::time::current_local_timestamp;

/// Distinct `WM_CLASS` / `_NET_WM_NAME` used by `display-inspector demo-leak`.
pub const DEMO_LEAK_APP_NAME: &str = "display-inspector-demo-leak";

/// Default safety cap on hold / inherit-FD duration in seconds (60 seconds).
pub const DEFAULT_MAX_HOLD_SECS: u64 = DEFAULT_MAX_HOLD_MS / 1000;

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
    set_window_identity_ext(conn, window, title, wm_class, pid_override, false)
}

fn set_window_identity_ext(
    conn: &RustConnection,
    window: u32,
    title: &[u8],
    wm_class: &[u8],
    pid_override: Option<u32>,
    set_utf8_net_wm_name: bool,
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

    if set_utf8_net_wm_name {
        if let (Ok(name_cookie), Ok(utf8_cookie)) = (
            conn.intern_atom(false, b"_NET_WM_NAME"),
            conn.intern_atom(false, b"UTF8_STRING"),
        ) {
            if let (Ok(name_reply), Ok(utf8_reply)) = (name_cookie.reply(), utf8_cookie.reply()) {
                let _ = conn.change_property(
                    PropMode::REPLACE,
                    window,
                    name_reply.atom,
                    utf8_reply.atom,
                    8,
                    u32::try_from(title.len()).unwrap_or(u32::MAX),
                    title,
                );
            }
        }
    }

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

/// Resource kind generated by interactive `display-inspector demo-leak`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DemoLeakResource {
    #[default]
    Cursor,
    Pixmap,
    Gc,
    Window,
    Mixed,
}

impl DemoLeakResource {
    /// All supported `demo-leak` resource types.
    pub const ALL: &'static [Self] = &[
        Self::Cursor,
        Self::Pixmap,
        Self::Gc,
        Self::Window,
        Self::Mixed,
    ];

    /// Parses a resource name case-insensitively.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cursor" => Some(Self::Cursor),
            "pixmap" => Some(Self::Pixmap),
            "gc" => Some(Self::Gc),
            "window" => Some(Self::Window),
            "mixed" => Some(Self::Mixed),
            _ => None,
        }
    }

    /// Stable CLI identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::Pixmap => "pixmap",
            Self::Gc => "gc",
            Self::Window => "window",
            Self::Mixed => "mixed",
        }
    }
}

/// Configuration for the interactive `display-inspector demo-leak` generator (task 010).
///
/// Reuses the exact safety caps (`DEFAULT_MAX_OBJECTS`, `DEFAULT_MAX_PIXMAP_BYTES`,
/// `DEFAULT_MAX_HOLD_MS`) and pixel-pattern helpers from `core::fixtures`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoLeakConfig {
    pub display: Option<String>,
    pub resource: DemoLeakResource,
    pub count: u32,
    pub rate: u32,
    pub pixmap_width: u16,
    pub pixmap_height: u16,
    pub staircase_interval_secs: Option<u64>,
    pub hold_seconds: u64,
    pub retain_after_exit: bool,
    pub inherit_fd_seconds: Option<u64>,
    pub cleanup: bool,
    pub allow_large: bool,
}

impl Default for DemoLeakConfig {
    fn default() -> Self {
        Self {
            display: None,
            resource: DemoLeakResource::Cursor,
            count: 30,
            rate: 5,
            pixmap_width: 64,
            pixmap_height: 64,
            staircase_interval_secs: None,
            hold_seconds: 5,
            retain_after_exit: false,
            inherit_fd_seconds: None,
            cleanup: false,
            allow_large: false,
        }
    }
}

impl DemoLeakConfig {
    /// Upper-bound estimate of offscreen pixmap bytes allocated by this `demo-leak` run.
    #[must_use]
    pub fn estimated_pixmap_bytes(&self) -> u64 {
        let per_pixmap = u64::from(self.pixmap_width)
            .saturating_mul(u64::from(self.pixmap_height))
            .saturating_mul(4);
        match self.resource {
            DemoLeakResource::Pixmap => per_pixmap.saturating_mul(u64::from(self.count)),
            DemoLeakResource::Mixed => {
                // One out of every four objects is a pixmap (rounded up).
                let pixmaps = u64::from(self.count).div_ceil(4);
                per_pixmap.saturating_mul(pixmaps)
            }
            DemoLeakResource::Cursor | DemoLeakResource::Gc | DemoLeakResource::Window => 0,
        }
    }

    /// Validates safety limits so `demo-leak` cannot accidentally overwhelm a live X server.
    pub fn validate(&self) -> Result<(), InspectorError> {
        if self.count == 0 {
            return Err(InspectorError::Config {
                detail: "demo-leak --count must be >= 1".to_owned(),
            });
        }
        if self.pixmap_width == 0 || self.pixmap_height == 0 {
            return Err(InspectorError::Config {
                detail: "demo-leak --pixmap-size dimensions must be >= 1x1".to_owned(),
            });
        }
        if self.staircase_interval_secs == Some(0) {
            return Err(InspectorError::Config {
                detail: "demo-leak --staircase-interval-secs must be >= 1".to_owned(),
            });
        }
        if self.inherit_fd_seconds == Some(0) {
            return Err(InspectorError::Config {
                detail: "demo-leak --inherit-fd-seconds must be >= 1".to_owned(),
            });
        }
        if !self.allow_large {
            if self.count > DEFAULT_MAX_OBJECTS {
                return Err(InspectorError::Config {
                    detail: format!(
                        "demo-leak --count {} exceeds safety limit {} (pass --allow-large to override)",
                        self.count, DEFAULT_MAX_OBJECTS
                    ),
                });
            }
            let est_bytes = self.estimated_pixmap_bytes();
            if est_bytes > DEFAULT_MAX_PIXMAP_BYTES {
                return Err(InspectorError::Config {
                    detail: format!(
                        "estimated demo-leak pixmap memory ({est_bytes} B) exceeds safety cap ({DEFAULT_MAX_PIXMAP_BYTES} B; pass --allow-large to override)"
                    ),
                });
            }
            if self.hold_seconds > DEFAULT_MAX_HOLD_SECS {
                return Err(InspectorError::Config {
                    detail: format!(
                        "demo-leak --hold-seconds {} exceeds safety limit {} s (pass --allow-large to override)",
                        self.hold_seconds, DEFAULT_MAX_HOLD_SECS
                    ),
                });
            }
            if let Some(secs) = self.inherit_fd_seconds {
                if secs > DEFAULT_MAX_HOLD_SECS {
                    return Err(InspectorError::Config {
                        detail: format!(
                            "demo-leak --inherit-fd-seconds {secs} exceeds safety limit {DEFAULT_MAX_HOLD_SECS} s (pass --allow-large to override)"
                        ),
                    });
                }
            }
        }
        Ok(())
    }
}

/// Summary returned after running `display-inspector demo-leak`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoLeakSummary {
    pub timestamp: String,
    pub pid: u32,
    pub client_id: u32,
    pub display: String,
    pub resource: DemoLeakResource,
    pub created_windows: u32,
    pub created_pixmaps: u32,
    pub created_cursors: u32,
    pub created_gcs: u32,
    pub freed_objects: u32,
    pub retained_after_exit: bool,
    pub inherited_fd_child_pid: Option<u32>,
    pub inherited_fd_seconds: Option<u64>,
    pub cleaned_up: bool,
    pub interrupted: bool,
    pub estimated_pixmap_bytes: u64,
    pub duration_ms: u64,
    pub notes: Vec<String>,
}

/// Calculates step delay and staircase burst size for `demo-leak`.
#[must_use]
pub fn demo_leak_pacing(
    rate: u32,
    count: u32,
    staircase_interval_secs: Option<u64>,
) -> (u32, Duration) {
    if let Some(_interval) = staircase_interval_secs {
        let burst = if rate > 0 {
            rate.min(count).max(1)
        } else {
            (count / 3).max(1)
        };
        (burst, Duration::ZERO)
    } else if rate > 0 {
        let nanos = 1_000_000_000u64 / u64::from(rate);
        (1, Duration::from_nanos(nanos))
    } else {
        (count.max(1), Duration::ZERO)
    }
}

fn sleep_interruptible(duration: Duration, shutdown: &AtomicBool) -> bool {
    if duration.is_zero() {
        return shutdown.load(Ordering::Relaxed);
    }
    let deadline = Instant::now() + duration;
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

fn connect_demo_leak_x11(
    display: Option<&str>,
    clone_socket_fd: bool,
) -> Result<(RustConnection, usize, Option<OwnedFd>), InspectorError> {
    let display_label = display.unwrap_or("<env>").to_owned();
    if !clone_socket_fd {
        let (conn, screen_num) =
            RustConnection::connect(display).map_err(|err| InspectorError::DisplayConnect {
                target: display_label,
                detail: err.to_string(),
            })?;
        return Ok((conn, screen_num, None));
    }

    let parsed = parse_display(display).map_err(|err| InspectorError::DisplayConnect {
        target: display_label.clone(),
        detail: format!("failed to parse DISPLAY: {err}"),
    })?;
    let screen_num = usize::from(parsed.screen);
    let mut last_err: Option<io::Error> = None;

    for addr in parsed.connect_instruction() {
        match DefaultStream::connect(&addr) {
            Ok((raw_stream, (family, address))) => {
                let cloned_fd = raw_stream.as_fd().try_clone_to_owned().map_err(|err| {
                    InspectorError::io("clone X11 socket FD for --inherit-fd-seconds", None, err)
                })?;
                let (auth_name, auth_data) =
                    load_xauth_credentials(None, family, &address, parsed.display)?;
                let conn = RustConnection::connect_to_stream_with_auth_info(
                    raw_stream, screen_num, auth_name, auth_data,
                )
                .map_err(|err| map_connect_error(err, &display_label, 3_000))?;
                return Ok((conn, screen_num, Some(cloned_fd)));
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    Err(InspectorError::DisplayConnect {
        target: display_label,
        detail: last_err.map_or_else(
            || "no connectable X11 display address found".to_owned(),
            |e| e.to_string(),
        ),
    })
}

fn spawn_fd_holder_helper(fd: OwnedFd, seconds: u64) -> Result<u32, InspectorError> {
    let exe = std::env::current_exe().map_err(|err| {
        InspectorError::io("locate current executable for FD holder helper", None, err)
    })?;
    let child = Command::new(exe)
        .args([
            "demo-leak",
            "--internal-hold-fd-seconds",
            &seconds.to_string(),
        ])
        .stdin(Stdio::from(fd))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| {
            InspectorError::io("spawn FD holder helper for --inherit-fd-seconds", None, err)
        })?;
    Ok(child.id())
}

fn emit_demo_line(on_line: &mut dyn FnMut(&str), message: &str) {
    let line = format!("[{}] {message}", current_local_timestamp().local_formatted);
    on_line(&line);
}

fn cleanup_xid_hint(client_id: u32, display: Option<&str>) -> String {
    let xid = format_client_id(client_id);
    if let Some(d) = display {
        format!("display-inspector demo-leak --display {d} --cleanup-xid {xid}")
    } else {
        format!("display-inspector demo-leak --cleanup-xid {xid}")
    }
}

/// Runs the interactive `display-inspector demo-leak` generator with real-time timestamped logs,
/// graceful `SIGINT`/`SIGTERM` cleanup, safety caps, and optional `RetainPermanent` or inherited-FD
/// post-exit leak modes.
pub fn run_demo_leak(
    config: &DemoLeakConfig,
    shutdown: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
) -> Result<DemoLeakSummary, InspectorError> {
    config.validate()?;
    let started = Instant::now();
    let timestamp = current_local_timestamp().local_formatted;
    let pid = std::process::id();

    let display_label = config
        .display
        .clone()
        .or_else(|| std::env::var("DISPLAY").ok())
        .unwrap_or_else(|| "<unset>".to_owned());

    let (conn, screen_num, cloned_fd) = connect_demo_leak_x11(
        config.display.as_deref(),
        config.inherit_fd_seconds.is_some(),
    )?;

    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let depth = screen.root_depth;
    let client_id = conn.setup().resource_id_base;
    let client_id_str = format_client_id(client_id);

    let mut summary = DemoLeakSummary {
        timestamp,
        pid,
        client_id,
        display: display_label.clone(),
        resource: config.resource,
        created_windows: 0,
        created_pixmaps: 0,
        created_cursors: 0,
        created_gcs: 0,
        freed_objects: 0,
        retained_after_exit: false,
        inherited_fd_child_pid: None,
        inherited_fd_seconds: config.inherit_fd_seconds,
        cleaned_up: false,
        interrupted: false,
        estimated_pixmap_bytes: 0,
        duration_ms: 0,
        notes: Vec::new(),
    };

    emit_demo_line(
        on_line,
        &format!(
            "demo-leak started | app={DEMO_LEAK_APP_NAME} pid={pid} client_id={client_id_str} display={display_label}"
        ),
    );
    emit_demo_line(
        on_line,
        &format!(
            "params: resource={} count={} rate={}/s pixmap={}x{} hold={}s retain={} cleanup={} staircase={:?} inherit_fd={:?}",
            config.resource.as_str(),
            config.count,
            config.rate,
            config.pixmap_width,
            config.pixmap_height,
            config.hold_seconds,
            config.retain_after_exit,
            config.cleanup,
            config.staircase_interval_secs,
            config.inherit_fd_seconds,
        ),
    );
    emit_demo_line(
        on_line,
        &format!(
            "inspect in 2nd terminal: display-inspector -a display-inspector --pid {pid}  (or --id {client_id_str})"
        ),
    );

    if config.retain_after_exit {
        conn.set_close_down_mode(CloseDown::RETAIN_PERMANENT)
            .map_err(|e| map_x11_err("set_close_down_mode(RetainPermanent)", e))?;
        summary.retained_after_exit = true;
    }

    // Track created IDs so --cleanup and SIGINT/SIGTERM cleanly free every allocated resource.
    let mut created_cursors: Vec<u32> = Vec::new();
    let mut created_pixmaps: Vec<u32> = Vec::new();
    let mut created_gcs: Vec<u32> = Vec::new();
    let mut created_windows: Vec<u32> = Vec::new();

    // Base anchor window carrying WM_NAME, _NET_WM_NAME, WM_CLASS, and _NET_WM_PID.
    let anchor_w = config.pixmap_width.max(64);
    let anchor_h = config.pixmap_height.max(64);
    let anchor_win = conn
        .generate_id()
        .map_err(|e| map_x11_err("generate_id(anchor_window)", e))?;
    let wm_class_bytes = format!("{DEMO_LEAK_APP_NAME}\0{DEMO_LEAK_APP_NAME}\0");
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        anchor_win,
        root,
        24,
        24,
        anchor_w,
        anchor_h,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().background_pixel(screen.black_pixel),
    )
    .map_err(|e| map_x11_err("create_window(anchor)", e))?;
    set_window_identity_ext(
        &conn,
        anchor_win,
        DEMO_LEAK_APP_NAME.as_bytes(),
        wm_class_bytes.as_bytes(),
        Some(pid),
        true,
    )?;
    if matches!(
        config.resource,
        DemoLeakResource::Pixmap | DemoLeakResource::Window | DemoLeakResource::Mixed
    ) {
        conn.map_window(anchor_win)
            .map_err(|e| map_x11_err("map_window(anchor)", e))?;
        let gc = draw_pattern_to_drawable(
            &conn,
            anchor_win,
            depth,
            anchor_w,
            anchor_h,
            if config.cleanup { 3 } else { 0 },
        )?;
        let _ = conn.free_gc(gc);
        summary.created_gcs += 1;
        summary.freed_objects += 1;
    }
    created_windows.push(anchor_win);
    summary.created_windows += 1;

    // Shared 1-bit cursor mask created lazily if cursor objects are requested.
    let mut cursor_mask: Option<u32> = None;
    let mut ensure_cursor_mask =
        |summary: &mut DemoLeakSummary, pixmaps: &mut Vec<u32>| -> Result<u32, InspectorError> {
            if let Some(m) = cursor_mask {
                return Ok(m);
            }
            let mask = conn
                .generate_id()
                .map_err(|e| map_x11_err("generate_id(cursor_mask)", e))?;
            conn.create_pixmap(1, mask, root, 8, 8)
                .map_err(|e| map_x11_err("create_pixmap(cursor_mask)", e))?;
            cursor_mask = Some(mask);
            pixmaps.push(mask);
            summary.created_pixmaps += 1;
            Ok(mask)
        };

    let (burst_size, item_delay) =
        demo_leak_pacing(config.rate, config.count, config.staircase_interval_secs);

    let mut created_total = 0u32;
    let mut last_reported_sec = Instant::now();
    let per_pixmap_bytes = u64::from(config.pixmap_width)
        .saturating_mul(u64::from(config.pixmap_height))
        .saturating_mul(4);

    while created_total < config.count {
        if shutdown.load(Ordering::Relaxed) {
            summary.interrupted = true;
            break;
        }

        let batch_end = created_total.saturating_add(burst_size).min(config.count);
        while created_total < batch_end {
            if shutdown.load(Ordering::Relaxed) {
                summary.interrupted = true;
                break;
            }

            let kind = match config.resource {
                DemoLeakResource::Cursor => DemoLeakResource::Cursor,
                DemoLeakResource::Pixmap => DemoLeakResource::Pixmap,
                DemoLeakResource::Gc => DemoLeakResource::Gc,
                DemoLeakResource::Window => DemoLeakResource::Window,
                DemoLeakResource::Mixed => match created_total % 4 {
                    0 => DemoLeakResource::Cursor,
                    1 => DemoLeakResource::Pixmap,
                    2 => DemoLeakResource::Gc,
                    _ => DemoLeakResource::Window,
                },
            };

            match kind {
                DemoLeakResource::Cursor => {
                    let mask = ensure_cursor_mask(&mut summary, &mut created_pixmaps)?;
                    let cid = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(cursor)", e))?;
                    conn.create_cursor(cid, mask, mask, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0, 0)
                        .map_err(|e| map_x11_err("create_cursor", e))?;
                    created_cursors.push(cid);
                    summary.created_cursors += 1;
                }
                DemoLeakResource::Pixmap => {
                    let pix = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(pixmap)", e))?;
                    conn.create_pixmap(depth, pix, root, config.pixmap_width, config.pixmap_height)
                        .map_err(|e| map_x11_err("create_pixmap", e))?;
                    // Half identical warning stripes (variant 0) for duplicate-leak clustering,
                    // half distinct (variants 1/2/3).
                    let variant = if created_total < config.count / 2 {
                        0
                    } else {
                        u8::try_from(1 + (created_total % 3)).unwrap_or(1)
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
                    created_pixmaps.push(pix);
                    summary.created_pixmaps += 1;
                    summary.created_gcs += 1;
                    summary.freed_objects += 1;
                    summary.estimated_pixmap_bytes = summary
                        .estimated_pixmap_bytes
                        .saturating_add(per_pixmap_bytes);
                }
                DemoLeakResource::Gc => {
                    let gc = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(gc)", e))?;
                    conn.create_gc(gc, anchor_win, &CreateGCAux::new())
                        .map_err(|e| map_x11_err("create_gc", e))?;
                    created_gcs.push(gc);
                    summary.created_gcs += 1;
                }
                DemoLeakResource::Window => {
                    let child = conn
                        .generate_id()
                        .map_err(|e| map_x11_err("generate_id(child_window)", e))?;
                    let offset = i16::try_from((created_total % 12) * 6).unwrap_or(0);
                    conn.create_window(
                        COPY_DEPTH_FROM_PARENT,
                        child,
                        anchor_win,
                        offset,
                        offset,
                        24,
                        24,
                        0,
                        WindowClass::INPUT_OUTPUT,
                        screen.root_visual,
                        &CreateWindowAux::new().background_pixel(screen.black_pixel),
                    )
                    .map_err(|e| map_x11_err("create_child_window", e))?;
                    let title = format!("{DEMO_LEAK_APP_NAME}-win-{}", created_total + 1);
                    set_window_identity_ext(
                        &conn,
                        child,
                        title.as_bytes(),
                        wm_class_bytes.as_bytes(),
                        Some(pid),
                        true,
                    )?;
                    created_windows.push(child);
                    summary.created_windows += 1;
                }
                DemoLeakResource::Mixed => unreachable!("mapped to concrete resource above"),
            }

            created_total += 1;
            conn.flush().map_err(|e| map_x11_err("flush", e))?;

            if created_total == config.count
                || last_reported_sec.elapsed() >= Duration::from_secs(1)
            {
                emit_demo_line(
                    on_line,
                    &format!(
                        "created={created_total}/{} (cursors={} pixmaps={} gcs={} windows={})",
                        config.count,
                        summary.created_cursors,
                        summary.created_pixmaps,
                        summary.created_gcs,
                        summary.created_windows,
                    ),
                );
                last_reported_sec = Instant::now();
            }

            if !item_delay.is_zero()
                && created_total < config.count
                && sleep_interruptible(item_delay, shutdown)
            {
                summary.interrupted = true;
                break;
            }
        }

        if summary.interrupted {
            break;
        }
        if let Some(interval_secs) = config.staircase_interval_secs {
            if created_total < config.count {
                emit_demo_line(
                    on_line,
                    &format!(
                        "staircase pause for {interval_secs}s (rolling-floor demonstration)..."
                    ),
                );
                if sleep_interruptible(Duration::from_secs(interval_secs), shutdown) {
                    summary.interrupted = true;
                    break;
                }
            }
        }
    }

    // Ensure all buffered requests reached the X server before holding or exiting.
    let _ = conn.flush();
    if let Ok(cookie) = conn.get_input_focus() {
        let _ = cookie.reply();
    }

    if !summary.interrupted && config.hold_seconds > 0 {
        emit_demo_line(
            on_line,
            &format!(
                "holding connection for {}s (press Ctrl+C to stop)...",
                config.hold_seconds
            ),
        );
        if sleep_interruptible(Duration::from_secs(config.hold_seconds), shutdown) {
            summary.interrupted = true;
        }
    }

    // Spawn inherited-FD holder child right before parent exits (unless user interrupted non-retain mode).
    if let (Some(fd), Some(secs)) = (cloned_fd, config.inherit_fd_seconds) {
        if !config.cleanup && (!summary.interrupted || config.retain_after_exit) {
            match spawn_fd_holder_helper(fd, secs) {
                Ok(child_pid) => {
                    summary.inherited_fd_child_pid = Some(child_pid);
                    let msg = format!(
                        "spawned FD-holder child pid={child_pid} keeping X11 socket {client_id_str} open for {secs}s after parent exit"
                    );
                    emit_demo_line(on_line, &msg);
                    summary.notes.push(msg);
                }
                Err(err) => {
                    let msg = format!("failed to spawn FD-holder child: {err}");
                    emit_demo_line(on_line, &msg);
                    summary.notes.push(msg);
                }
            }
        }
    }

    let should_free = config.cleanup || (summary.interrupted && !config.retain_after_exit);
    if should_free {
        // Explicit cleanup in reverse dependency order.
        let mut freed_now = 0u32;
        for cid in created_cursors {
            let _ = conn.free_cursor(cid);
            freed_now += 1;
        }
        for gc in created_gcs {
            let _ = conn.free_gc(gc);
            freed_now += 1;
        }
        for pix in created_pixmaps {
            let _ = conn.free_pixmap(pix);
            freed_now += 1;
        }
        for win in created_windows.into_iter().rev() {
            let _ = conn.destroy_window(win);
            freed_now += 1;
        }
        let _ = conn.flush();
        if let Ok(cookie) = conn.get_input_focus() {
            let _ = cookie.reply();
        }
        summary.freed_objects = summary.freed_objects.saturating_add(freed_now);
        summary.cleaned_up = true;
        // Clear retain mode on explicit cleanup/interrupt so zero orphaned resources remain.
        if config.retain_after_exit && config.cleanup {
            let _ = conn.set_close_down_mode(CloseDown::DESTROY_ALL);
            summary.retained_after_exit = false;
        }
        let reason = if summary.interrupted {
            "signal received"
        } else {
            "--cleanup mode"
        };
        let msg =
            format!("freed {freed_now} test object(s) cleanly ({reason}; expected: 0 orphans)");
        emit_demo_line(on_line, &msg);
        summary.notes.push(msg);
    } else if summary.retained_after_exit {
        let hint = cleanup_xid_hint(client_id, config.display.as_deref());
        let warn = if summary.interrupted {
            format!(
                "WARNING: interrupted with --retain-after-exit! Resources left in X server under XID {client_id_str}. Cleanup: {hint}"
            )
        } else {
            format!(
                "WARNING: retained resources in X server after exit under XID {client_id_str}. Cleanup: {hint}"
            )
        };
        emit_demo_line(on_line, &warn);
        summary.notes.push(warn);
    } else {
        let msg = format!("demo-leak finished (client_id={client_id_str})");
        emit_demo_line(on_line, &msg);
        summary.notes.push(msg);
    }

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
            protocol: crate::gpu_wayland::ClientProtocol::X11,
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
            gpu_metrics: None,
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

    #[test]
    fn demo_leak_resource_parse_roundtrips_all_variants() {
        for &res in DemoLeakResource::ALL {
            assert_eq!(DemoLeakResource::parse(res.as_str()), Some(res));
            assert_eq!(
                DemoLeakResource::parse(&res.as_str().to_ascii_uppercase()),
                Some(res)
            );
        }
        assert_eq!(DemoLeakResource::parse("invalid"), None);
    }

    #[test]
    fn demo_leak_config_enforces_safety_caps() {
        let mut cfg = DemoLeakConfig::default();
        assert!(cfg.validate().is_ok());

        cfg.count = 0;
        assert!(cfg.validate().is_err());

        cfg.count = DEFAULT_MAX_OBJECTS + 1;
        assert!(cfg.validate().is_err());
        cfg.allow_large = true;
        assert!(cfg.validate().is_ok());

        // Pixmap memory safety cap (64 MiB).
        let mut pix_cfg = DemoLeakConfig {
            resource: DemoLeakResource::Pixmap,
            count: 200,
            pixmap_width: 512,
            pixmap_height: 512, // 200 * 1 MiB = 200 MiB > 64 MiB
            ..DemoLeakConfig::default()
        };
        assert!(pix_cfg.validate().is_err());
        pix_cfg.allow_large = true;
        assert!(pix_cfg.validate().is_ok());

        // Hold and inherit-fd caps.
        let mut hold_cfg = DemoLeakConfig {
            hold_seconds: DEFAULT_MAX_HOLD_SECS + 1,
            ..DemoLeakConfig::default()
        };
        assert!(hold_cfg.validate().is_err());
        hold_cfg.allow_large = true;
        assert!(hold_cfg.validate().is_ok());

        let mut fd_cfg = DemoLeakConfig {
            inherit_fd_seconds: Some(0),
            ..DemoLeakConfig::default()
        };
        assert!(fd_cfg.validate().is_err());
        fd_cfg.inherit_fd_seconds = Some(DEFAULT_MAX_HOLD_SECS + 1);
        assert!(fd_cfg.validate().is_err());
        fd_cfg.allow_large = true;
        assert!(fd_cfg.validate().is_ok());

        let staircase_zero = DemoLeakConfig {
            staircase_interval_secs: Some(0),
            ..DemoLeakConfig::default()
        };
        assert!(staircase_zero.validate().is_err());
    }

    #[test]
    fn demo_leak_pacing_handles_steady_instant_and_staircase() {
        let (burst, delay) = demo_leak_pacing(5, 30, None);
        assert_eq!(burst, 1);
        assert_eq!(delay, Duration::from_millis(200));

        let (burst_fast, delay_fast) = demo_leak_pacing(0, 15, None);
        assert_eq!(burst_fast, 15);
        assert_eq!(delay_fast, Duration::ZERO);

        let (burst_stair, delay_stair) = demo_leak_pacing(6, 20, Some(5));
        assert_eq!(burst_stair, 6);
        assert_eq!(delay_stair, Duration::ZERO);
    }

    #[test]
    fn demo_leak_estimated_bytes_matches_resource_type() {
        let base = DemoLeakConfig {
            count: 9,
            pixmap_width: 64,
            pixmap_height: 64, // 16,384 B
            ..DemoLeakConfig::default()
        };
        assert_eq!(
            DemoLeakConfig {
                resource: DemoLeakResource::Cursor,
                ..base.clone()
            }
            .estimated_pixmap_bytes(),
            0
        );
        assert_eq!(
            DemoLeakConfig {
                resource: DemoLeakResource::Pixmap,
                ..base.clone()
            }
            .estimated_pixmap_bytes(),
            9 * 16_384
        );
        assert_eq!(
            DemoLeakConfig {
                resource: DemoLeakResource::Mixed,
                ..base
            }
            .estimated_pixmap_bytes(),
            3 * 16_384 // ceil(9 / 4) == 3
        );
    }
}
