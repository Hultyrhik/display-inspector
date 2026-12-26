//! Display server collector backends: [`DisplayBackend`] trait, pipelined pure-Rust
//! [`X11Backend`] (with socket timeouts and `AtomCache`), and deterministic [`MockBackend`].
//!
//! Follows ADR-002 (pure Rust `x11rb` with explicit poll timeouts, zero `libX11`/`libxcb`
//! linkage), ADR-005 (`LocalClientPID` priority over `_NET_WM_PID`), and ADR-008 (`[self]`
//! tagging, safe non-root reads, no secret leakage).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::env;
use std::fs::File;
use std::io::{self, BufReader, IoSlice};
use std::os::unix::io::AsFd;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustix::event::{poll as rustix_poll, PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use x11rb::connection::Connection;
use x11rb::errors::{ConnectError, ConnectionError, ReplyError};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::res::{
    self, Client as XResClient, ClientIdMask, ClientIdSpec, ConnectionExt as _, ResourceIdSpec,
};
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Window};
use x11rb::protocol::ErrorKind as X11ErrorKind;
use x11rb::rust_connection::{DefaultStream, PollMode, RustConnection, Stream};
use x11rb::utils::RawFdContainer;
use x11rb_protocol::parse_display::{parse_display, ConnectAddress};
use x11rb_protocol::xauth::{get_auth, Family};

use crate::display_discovery::{read_matching_xauth_entry, resolve_xauthority_for_display};
#[cfg(test)]
use crate::display_discovery::{read_xauth_bytes, MAX_XAUTH_FIELD_BYTES};
use crate::error::InspectorError;
use crate::gpu_wayland::{
    build_wayland_detailed_snapshot, collect_process_gpu_wayland_metrics,
    discover_native_wayland_clients, find_wayland_socket_paths, load_wayland_socket_inodes,
    pid_from_synthetic_wayland_client_id, poll_single_native_wayland_client, read_kernel_release,
    ClientProtocol,
};
use crate::leak::LeakDetector;
use crate::logging::current_timestamp_utc;
use crate::model::{
    AppDetailedSnapshot, AppResourceSummary, ClientListSnapshot, ConnectionTarget, ContainerKind,
    DisplayServerInfo, DisplayServerKind, ExtensionCapabilities, LeakStatus, MonitorOutputSummary,
    PidSource, ProcessStatus, ResourceBreakdownRow, ResourceKind, WindowInfo,
};
use crate::procfs::{
    load_display_unix_socket_inodes, local_hostname, probe_process, resolve_app_name,
    ProcessDetails, ProcessProbeResult,
};
use crate::visual::{
    capture_client_visuals_on_conn, ClientVisualSnapshot, ElementLeakTracker, VisualCaptureConfig,
};

/// Upper bound on cached X11 atoms per session (prevents unbounded inspector RAM growth).
pub const MAX_ATOM_CACHE_ENTRIES: usize = 65_536;

/// Abstract display server inspection backend isolating X11 I/O from session/UI logic.
pub trait DisplayBackend {
    /// Returns the connection target configuration for this backend.
    fn target(&self) -> &ConnectionTarget;

    /// Performs a full pipelined poll of all display server clients and their resource breakdowns.
    fn poll_clients(&mut self) -> Result<ClientListSnapshot, InspectorError>;

    /// Performs a focused poll for a single client XID base (used by 1-second watch mode).
    /// Returns `Ok(None)` when the client slot no longer exists on the server.
    fn poll_client_detail(
        &mut self,
        client_id: u32,
    ) -> Result<Option<AppDetailedSnapshot>, InspectorError>;
}

/// Session-scoped bounded cache mapping X11 `Atom -> Arc<str>`.
#[derive(Debug, Clone)]
pub struct AtomCache {
    max_entries: usize,
    entries: HashMap<u32, Arc<str>>,
}

impl Default for AtomCache {
    fn default() -> Self {
        Self::new(MAX_ATOM_CACHE_ENTRIES)
    }
}

impl AtomCache {
    /// Creates an `AtomCache` pre-seeded with predefined core X11 resource atoms.
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        let mut cache = Self {
            max_entries,
            entries: HashMap::new(),
        };
        // Pre-populate well-known core X11 atoms to avoid unnecessary `GetAtomName` round-trips.
        for (atom, name) in [
            (u32::from(AtomEnum::WINDOW), "WINDOW"),
            (u32::from(AtomEnum::PIXMAP), "PIXMAP"),
            (u32::from(AtomEnum::FONT), "FONT"),
            (u32::from(AtomEnum::CURSOR), "CURSOR"),
            (u32::from(AtomEnum::COLORMAP), "COLORMAP"),
            (u32::from(AtomEnum::DRAWABLE), "DRAWABLE"),
        ] {
            cache.insert(atom, Arc::from(name));
        }
        cache
    }

    /// Looks up an atom name in the cache.
    #[must_use]
    pub fn get(&self, atom: u32) -> Option<Arc<str>> {
        self.entries.get(&atom).cloned()
    }

    /// Inserts an atom name while enforcing `max_entries`.
    pub fn insert(&mut self, atom: u32, name: Arc<str>) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.entries.entry(atom) {
            entry.insert(name);
            return;
        }
        if self.entries.len() < self.max_entries {
            self.entries.insert(atom, name);
        }
    }

    /// Number of currently cached atoms.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no atoms are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Safe `x11rb` [`Stream`] wrapper enforcing bounded poll timeouts on every read/write wait.
///
/// `x11rb::rust_connection::DefaultStream::poll` waits indefinitely (`timeout = None`), which
/// would hang forever on a frozen Xorg server or GPU driver lockup. `TimedStream` uses
/// `rustix::event::poll` with a bounded `Timespec` (100% safe Rust, zero `unsafe`).
#[derive(Debug)]
pub(crate) struct TimedStream {
    inner: DefaultStream,
    timeout: Duration,
}

impl TimedStream {
    fn new(inner: DefaultStream, timeout: Duration) -> Self {
        Self {
            inner,
            timeout: timeout.max(Duration::from_millis(50)),
        }
    }
}

impl Stream for TimedStream {
    fn poll(&self, mode: PollMode) -> io::Result<()> {
        let mut flags = PollFlags::empty();
        if mode.readable() {
            flags |= PollFlags::IN;
        }
        if mode.writable() {
            flags |= PollFlags::OUT;
        }

        let deadline = Instant::now() + self.timeout;
        let fd = self.inner.as_fd();
        let mut poll_fds = [PollFd::from_borrowed_fd(fd, flags)];

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "X11 socket I/O timed out",
                ));
            }
            let ts = Timespec::try_from(remaining).unwrap_or(Timespec {
                tv_sec: 3,
                tv_nsec: 0,
            });
            match rustix_poll(&mut poll_fds, Some(&ts)) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "X11 socket I/O timed out",
                    ));
                }
                Ok(_) => return Ok(()),
                Err(Errno::INTR) => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }

    fn read(&self, buf: &mut [u8], fd_storage: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.inner.read(buf, fd_storage)
    }

    fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
        self.inner.write(buf, fds)
    }

    fn write_vectored(
        &self,
        bufs: &[IoSlice<'_>],
        fds: &mut Vec<RawFdContainer>,
    ) -> io::Result<usize> {
        self.inner.write_vectored(bufs, fds)
    }
}

/// Decision produced by [`select_client_pid`] enforcing ADR-005 PID-source priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedPid {
    pub pid: Option<u32>,
    pub source: PidSource,
    pub rejected_container_wm_pid: Option<u32>,
}

/// Resolves a client's host PID strictly following ADR-005 priority:
/// 1. `XRes` v1.2 `LocalClientPID` (`SO_PEERCRED`) whenever present and `> 0`.
/// 2. Fallback to `_NET_WM_PID` ONLY when `_NET_WM_CLIENT_MACHINE` matches `local_host`
///    (or is unset on a local connection) AND `wm_pid > 2` AND `is_user_pid(wm_pid)` is true
///    (rejecting container-namespaced `PID 2` / `kthreadd`!).
#[must_use]
pub fn select_client_pid<F>(
    local_client_pid: Option<u32>,
    windows: &[WindowInfo],
    local_host: Option<&str>,
    is_local_connection: bool,
    mut is_valid_user_process: F,
) -> ResolvedPid
where
    F: FnMut(u32) -> bool,
{
    if let Some(pid) = local_client_pid.filter(|&p| p > 0) {
        return ResolvedPid {
            pid: Some(pid),
            source: PidSource::XResLocalClientPid,
            rejected_container_wm_pid: None,
        };
    }

    let mut rejected = None;
    for win in windows {
        let Some(wm_pid) = win.wm_pid else {
            continue;
        };

        // Check client machine matches local host when provided.
        let machine_ok = match (&win.wm_client_machine, local_host) {
            (Some(machine), Some(host)) => {
                let m = machine.trim();
                let h = host.trim();
                m.eq_ignore_ascii_case(h)
                    || m.split('.').next().map(str::to_ascii_lowercase)
                        == h.split('.').next().map(str::to_ascii_lowercase)
            }
            (Some(_), None) => false,
            (None, _) => is_local_connection,
        };

        if !machine_ok {
            continue;
        }

        // ADR-005: Reject PID <= 2 (init/kthreadd from Flatpak/Docker PID namespaces)
        // and any kernel thread.
        if wm_pid <= 2 || !is_valid_user_process(wm_pid) {
            rejected = Some(wm_pid);
            continue;
        }

        return ResolvedPid {
            pid: Some(wm_pid),
            source: PidSource::EwmhNetWmPid,
            rejected_container_wm_pid: None,
        };
    }

    ResolvedPid {
        pid: None,
        source: PidSource::Unknown,
        rejected_container_wm_pid: rejected,
    }
}

/// Checks whether an `x11rb` reply error is a benign mid-poll race (client/window vanished).
#[must_use]
pub fn is_transient_x11_error(err: &ReplyError) -> bool {
    matches!(
        err,
        ReplyError::X11Error(xerr)
            if matches!(
                xerr.error_kind,
                X11ErrorKind::Value
                    | X11ErrorKind::Window
                    | X11ErrorKind::Drawable
                    | X11ErrorKind::Match
                    | X11ErrorKind::Atom
            )
    )
}

#[derive(Debug, Clone, Copy)]
struct InternedAtoms {
    net_client_list: Option<Atom>,
    net_wm_name: Option<Atom>,
    net_wm_pid: Option<Atom>,
    wm_client_machine: Atom,
    utf8_string: Option<Atom>,
}

/// Pure-Rust pipelined X11/XWayland collector backend using `x11rb` + `XRes` v1.2/v1.0.
pub struct X11Backend {
    target: ConnectionTarget,
    conn: RustConnection<TimedStream>,
    root_window: Window,
    is_local_connection: bool,
    local_host: Option<String>,
    server_kind: DisplayServerKind,
    extensions: ExtensionCapabilities,
    atoms: InternedAtoms,
    atom_cache: AtomCache,
    detector: LeakDetector,
    started_at: Instant,
    prev_details: BTreeMap<u32, AppDetailedSnapshot>,
}

/// Opens a pure-Rust timeout-guarded X11 connection using the project's shared
/// `unix:/` transport, `XAUTHORITY` discovery, and `TimedStream` wrapper.
///
/// Returns `(connection, screen_index, is_local_connection)`.
pub(crate) fn connect_timed_x11(
    target: &ConnectionTarget,
) -> Result<(RustConnection<TimedStream>, usize, bool), InspectorError> {
    let display_label = target.display_label();
    let timeout_ms = u64::try_from(target.io_timeout.as_millis()).unwrap_or(u64::MAX);

    let mut last_io_err: Option<io::Error> = None;
    let mut connected: Option<(RustConnection<TimedStream>, usize)> = None;
    let is_local_connection: bool;

    if let Some(raw_unix_path) = target
        .display
        .as_deref()
        .and_then(|spec| spec.strip_prefix("unix:"))
        .filter(|path| path.starts_with('/'))
    {
        is_local_connection = true;
        let addr = ConnectAddress::Socket(raw_unix_path.to_owned());
        match DefaultStream::connect(&addr) {
            Ok((raw_stream, (family, address))) => {
                let stream = TimedStream::new(raw_stream, target.io_timeout);
                let (auth_name, auth_data) =
                    load_xauth_credentials(target.xauthority.as_deref(), family, &address, 0)?;
                match RustConnection::connect_to_stream_with_auth_info(
                    stream, 0, auth_name, auth_data,
                ) {
                    Ok(conn) => {
                        connected = Some((conn, 0));
                    }
                    Err(err) => {
                        return Err(map_connect_error(err, &display_label, timeout_ms));
                    }
                }
            }
            Err(err) => {
                last_io_err = Some(err);
            }
        }
    } else {
        let parsed = parse_display(target.display.as_deref()).map_err(|err| {
            InspectorError::DisplayConnect {
                target: display_label.clone(),
                detail: format!("failed to parse DISPLAY: {err}"),
            }
        })?;
        let screen_num = usize::from(parsed.screen);
        is_local_connection =
            parsed.host.is_empty() || parsed.host == "unix" || parsed.host == "localhost";

        for addr in parsed.connect_instruction() {
            match DefaultStream::connect(&addr) {
                Ok((raw_stream, (family, address))) => {
                    let stream = TimedStream::new(raw_stream, target.io_timeout);
                    let (auth_name, auth_data) = load_xauth_credentials(
                        target.xauthority.as_deref(),
                        family,
                        &address,
                        parsed.display,
                    )?;
                    match RustConnection::connect_to_stream_with_auth_info(
                        stream, screen_num, auth_name, auth_data,
                    ) {
                        Ok(conn) => {
                            connected = Some((conn, screen_num));
                            break;
                        }
                        Err(err) => {
                            return Err(map_connect_error(err, &display_label, timeout_ms));
                        }
                    }
                }
                Err(err) => {
                    last_io_err = Some(err);
                }
            }
        }
    }

    let (conn, screen_idx) = match connected {
        Some(pair) => pair,
        None => {
            let detail = last_io_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no reachable X11 socket or address".to_owned());
            return Err(InspectorError::DisplayConnect {
                target: display_label,
                detail,
            });
        }
    };

    Ok((conn, screen_idx, is_local_connection))
}

impl X11Backend {
    /// Connects to the X11 display described by `target`, negotiates `XRes` (v1.2 or v1.0),
    /// and probes available display extensions.
    pub fn connect(target: ConnectionTarget) -> Result<Self, InspectorError> {
        let display_label = target.display_label();
        let timeout_ms = u64::try_from(target.io_timeout.as_millis()).unwrap_or(u64::MAX);
        let (conn, screen_idx, is_local_connection) = connect_timed_x11(&target)?;

        let root_window = conn
            .setup()
            .roots
            .get(screen_idx)
            .map(|s| s.root)
            .ok_or_else(|| InspectorError::DisplayConnect {
                target: display_label.clone(),
                detail: format!("screen {screen_idx} not present in X11 setup"),
            })?;

        // Pipeline extension queries and EWMH atom interning in one flush!
        let c_xres = conn
            .query_extension(res::X11_EXTENSION_NAME.as_bytes())
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_record = conn
            .query_extension(b"RECORD")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_randr = conn
            .query_extension(b"RANDR")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_xfixes = conn
            .query_extension(b"XFIXES")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_shm = conn
            .query_extension(b"MIT-SHM")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_render = conn
            .query_extension(b"RENDER")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

        let c_net_client_list = conn
            .intern_atom(true, b"_NET_CLIENT_LIST")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_net_wm_name = conn
            .intern_atom(true, b"_NET_WM_NAME")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_net_wm_pid = conn
            .intern_atom(true, b"_NET_WM_PID")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_utf8_string = conn
            .intern_atom(true, b"UTF8_STRING")
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

        conn.flush()
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

        let xres_present = c_xres
            .reply()
            .map_err(|e| map_reply_error(e, &display_label, timeout_ms))?
            .present;
        if !xres_present {
            return Err(InspectorError::MissingExtension {
                extension: res::X11_EXTENSION_NAME.to_owned(),
                target: display_label,
            });
        }

        let xres_ver = conn
            .res_query_version(1, 2)
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?
            .reply()
            .map_err(|e| map_reply_error(e, &display_label, timeout_ms))?;

        let extensions = ExtensionCapabilities {
            xres_version: Some((xres_ver.server_major, xres_ver.server_minor)),
            has_record: c_record.reply().map(|r| r.present).unwrap_or(false),
            has_randr: c_randr.reply().map(|r| r.present).unwrap_or(false),
            has_xfixes: c_xfixes.reply().map(|r| r.present).unwrap_or(false),
            has_shm: c_shm.reply().map(|r| r.present).unwrap_or(false),
            has_render: c_render.reply().map(|r| r.present).unwrap_or(false),
        };

        let atom_or_none = |a: Atom| if a == 0 { None } else { Some(a) };
        let atoms = InternedAtoms {
            net_client_list: c_net_client_list
                .reply()
                .ok()
                .and_then(|r| atom_or_none(r.atom)),
            net_wm_name: c_net_wm_name
                .reply()
                .ok()
                .and_then(|r| atom_or_none(r.atom)),
            net_wm_pid: c_net_wm_pid.reply().ok().and_then(|r| atom_or_none(r.atom)),
            wm_client_machine: u32::from(AtomEnum::WM_CLIENT_MACHINE),
            utf8_string: c_utf8_string
                .reply()
                .ok()
                .and_then(|r| atom_or_none(r.atom)),
        };

        let vendor = String::from_utf8_lossy(&conn.setup().vendor).into_owned();
        let env_display = env::var("DISPLAY").ok();
        let effective_display = target.display.as_deref().or(env_display.as_deref());
        let server_comm = detect_local_x_server_comm(effective_display, is_local_connection);
        let server_kind = detect_display_server_kind(
            &vendor,
            env::var("WAYLAND_DISPLAY").ok().as_deref(),
            env::var("XDG_SESSION_TYPE").ok().as_deref(),
            effective_display,
            server_comm.as_deref(),
        );

        tracing::info!(
            display = %display_label,
            server_kind = server_kind.as_str(),
            xres = ?extensions.xres_version,
            "connected to X11 display server"
        );

        Ok(Self {
            target,
            conn,
            root_window,
            is_local_connection,
            local_host: local_hostname(),
            server_kind,
            extensions,
            atoms,
            atom_cache: AtomCache::default(),
            detector: LeakDetector::default(),
            started_at: Instant::now(),
            prev_details: BTreeMap::new(),
        })
    }

    /// Returns a reference to the internal [`LeakDetector`].
    #[must_use]
    pub const fn leak_detector(&self) -> &LeakDetector {
        &self.detector
    }

    /// Returns a mutable reference to the internal [`LeakDetector`].
    pub fn leak_detector_mut(&mut self) -> &mut LeakDetector {
        &mut self.detector
    }

    /// Returns the number of cached X11 atoms.
    #[must_use]
    pub fn atom_cache_len(&self) -> usize {
        self.atom_cache.len()
    }

    /// Captures visual output (windows, offscreen/orphaned pixmaps, active cursor) and element
    /// leak attributions for `client_id` on demand.
    pub fn capture_client_visuals(
        &mut self,
        client_id: u32,
        config: &VisualCaptureConfig,
        tracker: &mut ElementLeakTracker,
    ) -> Result<Option<ClientVisualSnapshot>, InspectorError> {
        let Some(detail) = self.poll_client_detail(client_id)? else {
            return Ok(None);
        };
        let elapsed_secs = self.started_at.elapsed().as_secs();
        let snap = capture_client_visuals_on_conn(
            &self.conn,
            self.root_window,
            self.extensions.supports_xres_1_2(),
            self.extensions.has_xfixes,
            &detail.summary,
            Some(&detail),
            config,
            tracker,
            elapsed_secs,
        );
        Ok(Some(snap))
    }

    fn timeout_ms(&self) -> u64 {
        u64::try_from(self.target.io_timeout.as_millis()).unwrap_or(u64::MAX)
    }

    fn query_monitor_summary_randr_current(&self) -> MonitorOutputSummary {
        if !self.extensions.has_randr {
            return MonitorOutputSummary {
                randr_available: false,
                ..MonitorOutputSummary::default()
            };
        }
        // Strictly use GetScreenResourcesCurrent (never GetScreenResources) to avoid
        // slow DDC/I2C EDID re-probing and screen micro-freezes.
        let Ok(res_cookie) = self
            .conn
            .randr_get_screen_resources_current(self.root_window)
        else {
            return MonitorOutputSummary {
                randr_available: false,
                ..MonitorOutputSummary::default()
            };
        };
        let Ok(resources) = res_cookie.reply() else {
            return MonitorOutputSummary {
                randr_available: false,
                ..MonitorOutputSummary::default()
            };
        };

        let mut output_cookies = Vec::with_capacity(resources.outputs.len());
        for &output in &resources.outputs {
            if let Ok(cookie) = self
                .conn
                .randr_get_output_info(output, resources.config_timestamp)
            {
                output_cookies.push(cookie);
            }
        }
        let mut crtc_cookies = Vec::with_capacity(resources.crtcs.len());
        for &crtc in &resources.crtcs {
            if let Ok(cookie) = self
                .conn
                .randr_get_crtc_info(crtc, resources.config_timestamp)
            {
                crtc_cookies.push(cookie);
            }
        }
        let _ = self.conn.flush();

        let mut connected_outputs = 0u16;
        let mut disconnected_outputs = 0u16;
        for cookie in output_cookies {
            if let Ok(info) = cookie.reply() {
                match info.connection {
                    randr::Connection::CONNECTED => {
                        connected_outputs = connected_outputs.saturating_add(1);
                    }
                    randr::Connection::DISCONNECTED => {
                        disconnected_outputs = disconnected_outputs.saturating_add(1);
                    }
                    _ => {}
                }
            }
        }

        let mut active_crtcs = 0u16;
        for cookie in crtc_cookies {
            if let Ok(info) = cookie.reply() {
                if info.mode != 0 && info.width > 0 && info.height > 0 {
                    active_crtcs = active_crtcs.saturating_add(1);
                }
            }
        }

        let dpms_sleeping = connected_outputs > 0 && active_crtcs == 0;
        MonitorOutputSummary {
            randr_available: true,
            connected_outputs,
            active_crtcs,
            disconnected_outputs,
            dpms_sleeping,
        }
    }

    fn build_server_info(&self, poll_duration_ms: u64, warnings: Vec<String>) -> DisplayServerInfo {
        let setup = self.conn.setup();
        let display = self
            .target
            .display
            .clone()
            .or_else(|| env::var("DISPLAY").ok().filter(|v| !v.is_empty()));
        let wayland_display = env::var("WAYLAND_DISPLAY").ok().filter(|v| !v.is_empty());
        let xdg_session_type = env::var("XDG_SESSION_TYPE").ok().filter(|v| !v.is_empty());
        let xdg_current_desktop = env::var("XDG_CURRENT_DESKTOP")
            .ok()
            .filter(|v| !v.is_empty());
        let monitor_summary = Some(self.query_monitor_summary_randr_current());

        DisplayServerInfo {
            kind: self.server_kind,
            display,
            wayland_display,
            xdg_session_type,
            xdg_current_desktop,
            xwayland_on_demand_idle: false,
            vendor: String::from_utf8_lossy(&setup.vendor).into_owned(),
            release_number: setup.release_number,
            protocol_version: (setup.protocol_major_version, setup.protocol_minor_version),
            resource_id_base: setup.resource_id_base,
            resource_id_mask: setup.resource_id_mask,
            extensions: self.extensions,
            monitor_summary,
            timestamp: current_timestamp_utc(),
            poll_duration_ms,
            warnings,
        }
    }

    fn resolve_atoms(
        &mut self,
        atoms: &HashSet<u32>,
        warnings: &mut Vec<String>,
    ) -> Result<(), InspectorError> {
        let display_label = self.target.display_label();
        let timeout_ms = self.timeout_ms();

        let missing: Vec<u32> = atoms
            .iter()
            .copied()
            .filter(|&a| a != 0 && self.atom_cache.get(a).is_none())
            .collect();

        if missing.is_empty() {
            return Ok(());
        }

        let mut cookies = Vec::with_capacity(missing.len());
        for atom in missing {
            let cookie = self
                .conn
                .get_atom_name(atom)
                .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
            cookies.push((atom, cookie));
        }
        self.conn
            .flush()
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

        for (atom, cookie) in cookies {
            match cookie.reply() {
                Ok(reply) => {
                    let name = String::from_utf8_lossy(&reply.name).into_owned();
                    self.atom_cache.insert(atom, Arc::from(name));
                }
                Err(err) if is_transient_x11_error(&err) => {
                    warnings.push(format!("failed to resolve resource atom {atom}: {err}"));
                }
                Err(err) => return Err(map_reply_error(err, &display_label, timeout_ms)),
            }
        }
        Ok(())
    }

    fn collect_windows_by_client(
        &self,
        filter_client_id: Option<u32>,
        warnings: &mut Vec<String>,
    ) -> Result<BTreeMap<u32, Vec<WindowInfo>>, InspectorError> {
        let display_label = self.target.display_label();
        let timeout_ms = self.timeout_ms();
        let mask = self.conn.setup().resource_id_mask;

        // Gather top-level windows from both `_NET_CLIENT_LIST` (when WM supports EWMH)
        // and `QueryTree(root)` so WM-less servers (like Xvfb or bare Xorg) work seamlessly.
        let c_tree = self
            .conn
            .query_tree(self.root_window)
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
        let c_net_list = match self.atoms.net_client_list {
            Some(atom) => Some(
                self.conn
                    .get_property(false, self.root_window, atom, AtomEnum::WINDOW, 0, 4096)
                    .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?,
            ),
            None => None,
        };
        self.conn
            .flush()
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

        let mut window_ids: Vec<Window> = Vec::new();
        let mut seen = HashSet::new();

        if let Some(cookie) = c_net_list {
            if let Ok(reply) = cookie.reply() {
                if let Some(iter) = reply.value32() {
                    for win in iter {
                        if seen.insert(win) {
                            window_ids.push(win);
                        }
                    }
                }
            }
        }

        match c_tree.reply() {
            Ok(reply) => {
                for win in reply.children {
                    if seen.insert(win) {
                        window_ids.push(win);
                    }
                }
            }
            Err(err) if is_transient_x11_error(&err) => {
                warnings.push(format!("root query_tree transient error: {err}"));
            }
            Err(err) => return Err(map_reply_error(err, &display_label, timeout_ms)),
        }

        // Filter down to the target client if requested, and cap for safety on pathological servers.
        let target_windows: Vec<Window> = window_ids
            .into_iter()
            .filter(|&win| match filter_client_id {
                Some(cid) => (win & !mask) == cid,
                None => true,
            })
            .take(1024)
            .collect();

        if target_windows.is_empty() {
            return Ok(BTreeMap::new());
        }

        // Pipeline all property reads across all candidate windows in one flush!
        let mut prop_cookies = Vec::with_capacity(target_windows.len());
        for &win in &target_windows {
            let c_net_name = match (self.atoms.net_wm_name, self.atoms.utf8_string) {
                (Some(prop), Some(ty)) => Some(
                    self.conn
                        .get_property(false, win, prop, ty, 0, 256)
                        .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?,
                ),
                _ => None,
            };
            let c_wm_name = self
                .conn
                .get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
                .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
            let c_wm_class = self
                .conn
                .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
                .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
            let c_wm_pid = match self.atoms.net_wm_pid {
                Some(prop) => Some(
                    self.conn
                        .get_property(false, win, prop, AtomEnum::CARDINAL, 0, 1)
                        .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?,
                ),
                None => None,
            };
            let c_wm_machine = self
                .conn
                .get_property(
                    false,
                    win,
                    self.atoms.wm_client_machine,
                    AtomEnum::STRING,
                    0,
                    256,
                )
                .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

            prop_cookies.push((
                win,
                c_net_name,
                c_wm_name,
                c_wm_class,
                c_wm_pid,
                c_wm_machine,
            ));
        }
        self.conn
            .flush()
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

        let mut grouped: BTreeMap<u32, Vec<WindowInfo>> = BTreeMap::new();
        for (win, c_net_name, c_wm_name, c_wm_class, c_wm_pid, c_wm_machine) in prop_cookies {
            let mut title = c_net_name
                .and_then(|c| c.reply().ok())
                .and_then(|r| non_empty_utf8(&r.value));
            if title.is_none() {
                title = c_wm_name
                    .reply()
                    .ok()
                    .and_then(|r| non_empty_utf8(&r.value));
            }
            let wm_class = c_wm_class
                .reply()
                .ok()
                .and_then(|r| parse_wm_class(&r.value));
            let wm_pid = c_wm_pid
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32().and_then(|mut it| it.next()));
            let wm_client_machine = c_wm_machine
                .reply()
                .ok()
                .and_then(|r| non_empty_utf8(&r.value));

            let client_base = win & !mask;
            grouped.entry(client_base).or_default().push(WindowInfo {
                xid: win,
                title,
                wm_class,
                wm_pid,
                wm_client_machine,
            });
        }

        Ok(grouped)
    }

    fn poll_selected_clients(
        &mut self,
        clients: &[XResClient],
        filter_client_id: Option<u32>,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<AppDetailedSnapshot>, InspectorError> {
        let display_label = self.target.display_label();
        let timeout_ms = self.timeout_ms();
        let supports_v1_2 = self.extensions.supports_xres_1_2();

        struct ResourceSizeReport {
            bytes_by_atom: HashMap<u32, u64>,
            max_ref_count: u32,
            total_use_count: u64,
            cross_references: u64,
        }

        struct RawClientData {
            client: XResClient,
            counts_by_atom: Vec<(u32, u64)>,
            pixmap_bytes: u64,
            resource_sizes: Option<ResourceSizeReport>,
        }

        // Scope all X11 request cookies so immutable borrows of `self.conn` end before
        // `self.resolve_atoms` mutably borrows `self.atom_cache`.
        let (local_pids, raw_clients, all_atoms) = {
            // Step 1: Pipeline QueryClientIds (XRes v1.2) + per-client resources/pixmap/bytes!
            let c_ids = if supports_v1_2 && !clients.is_empty() {
                let specs: Vec<ClientIdSpec> = clients
                    .iter()
                    .map(|c| ClientIdSpec {
                        client: c.resource_base,
                        mask: ClientIdMask::LOCAL_CLIENT_PID,
                    })
                    .collect();
                Some(
                    self.conn
                        .res_query_client_ids(&specs)
                        .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?,
                )
            } else {
                None
            };

            let mut per_client_cookies = Vec::with_capacity(clients.len());
            let all_resources_spec = [ResourceIdSpec {
                resource: 0,
                type_: 0,
            }];

            for client in clients {
                let c_res = self
                    .conn
                    .res_query_client_resources(client.resource_base)
                    .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
                let c_pix = self
                    .conn
                    .res_query_client_pixmap_bytes(client.resource_base)
                    .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;
                // XRes v1.2 per-resource byte query (skip client 0 server pseudo-slot if unsupported).
                let c_bytes = if supports_v1_2 && client.resource_base != 0 {
                    Some(
                        self.conn
                            .res_query_resource_bytes(client.resource_base, &all_resources_spec)
                            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?,
                    )
                } else {
                    None
                };
                per_client_cookies.push((*client, c_res, c_pix, c_bytes));
            }

            // Single flush for the entire batch!
            self.conn
                .flush()
                .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?;

            // Collect PID map from QueryClientIds (XRes v1.2).
            let mut local_pids: HashMap<u32, u32> = HashMap::new();
            if let Some(cookie) = c_ids {
                match cookie.reply() {
                    Ok(reply) => {
                        for id_val in reply.ids {
                            if let Some(&pid) = id_val.value.first() {
                                if pid > 0 {
                                    local_pids.insert(id_val.spec.client, pid);
                                }
                            }
                        }
                    }
                    Err(err) if is_transient_x11_error(&err) => {
                        warnings.push(format!("XResQueryClientIds transient error: {err}"));
                    }
                    Err(err) => return Err(map_reply_error(err, &display_label, timeout_ms)),
                }
            }

            let mut raw_clients = Vec::with_capacity(per_client_cookies.len());
            let mut all_atoms = HashSet::new();

            for (client, c_res, c_pix, c_bytes) in per_client_cookies {
                let res_reply = match c_res.reply() {
                    Ok(r) => r,
                    Err(err) if is_transient_x11_error(&err) => {
                        warnings.push(format!(
                            "client 0x{:08x} vanished during QueryClientResources: {err}",
                            client.resource_base
                        ));
                        continue;
                    }
                    Err(err) => return Err(map_reply_error(err, &display_label, timeout_ms)),
                };

                let pix_bytes = match c_pix.reply() {
                    Ok(r) => u64::from(r.bytes) | (u64::from(r.bytes_overflow) << 32),
                    Err(err) if is_transient_x11_error(&err) => {
                        warnings.push(format!(
                            "client 0x{:08x} vanished during QueryClientPixmapBytes: {err}",
                            client.resource_base
                        ));
                        0
                    }
                    Err(err) => return Err(map_reply_error(err, &display_label, timeout_ms)),
                };

                let resource_sizes = match c_bytes {
                    Some(cookie) => match cookie.reply() {
                        Ok(reply) => {
                            let mut by_atom: HashMap<u32, u64> = HashMap::new();
                            let mut max_ref_count: u32 = 0;
                            let mut total_use_count: u64 = 0;
                            let mut cross_references: u64 = 0;
                            for size_val in reply.sizes {
                                let atom = size_val.size.spec.type_;
                                all_atoms.insert(atom);
                                let entry = by_atom.entry(atom).or_insert(0);
                                *entry = entry.saturating_add(u64::from(size_val.size.bytes));
                                max_ref_count = max_ref_count.max(size_val.size.ref_count);
                                total_use_count = total_use_count
                                    .saturating_add(u64::from(size_val.size.use_count));
                                let xrefs = u64::from(size_val.num_cross_references())
                                    .max(size_val.cross_references.len() as u64);
                                cross_references = cross_references.saturating_add(xrefs);
                            }
                            Some(ResourceSizeReport {
                                bytes_by_atom: by_atom,
                                max_ref_count,
                                total_use_count,
                                cross_references,
                            })
                        }
                        Err(err) if is_transient_x11_error(&err) => {
                            warnings.push(format!(
                                "client 0x{:08x} QueryResourceBytes skipped: {err}",
                                client.resource_base
                            ));
                            None
                        }
                        Err(err) => return Err(map_reply_error(err, &display_label, timeout_ms)),
                    },
                    None => None,
                };

                let mut counts_by_atom = Vec::with_capacity(res_reply.types.len());
                for ty in res_reply.types {
                    all_atoms.insert(ty.resource_type);
                    counts_by_atom.push((ty.resource_type, u64::from(ty.count)));
                }

                raw_clients.push(RawClientData {
                    client,
                    counts_by_atom,
                    pixmap_bytes: pix_bytes,
                    resource_sizes,
                });
            }

            (local_pids, raw_clients, all_atoms)
        };

        // Resolve any unseen resource type atoms into the bounded AtomCache.
        self.resolve_atoms(&all_atoms, warnings)?;

        // Collect top-level windows grouped by client XID base.
        let mut windows_by_client = self.collect_windows_by_client(filter_client_id, warnings)?;

        // Load `/proc/net/unix` once for open X11 socket attribution.
        let unix_sockets = load_display_unix_socket_inodes();
        let mut proc_cache: HashMap<u32, ProcessProbeResult> = HashMap::new();

        let self_base = self.conn.setup().resource_id_base;
        let self_pid = std::process::id();
        let timestamp = current_timestamp_utc();
        let elapsed_secs = self.started_at.elapsed().as_secs();

        let mut results = Vec::with_capacity(raw_clients.len());

        for raw in raw_clients {
            let client_id = raw.client.resource_base;
            let windows = windows_by_client.remove(&client_id).unwrap_or_default();

            let local_pid = local_pids.get(&client_id).copied();
            let resolved_pid = select_client_pid(
                local_pid,
                &windows,
                self.local_host.as_deref(),
                self.is_local_connection,
                |candidate_pid| {
                    let probe = proc_cache
                        .entry(candidate_pid)
                        .or_insert_with(|| probe_process(candidate_pid, &unix_sockets));
                    match probe {
                        ProcessProbeResult::Alive(details) => !details.is_kernel_thread,
                        ProcessProbeResult::Restricted => true,
                        ProcessProbeResult::Exited => false,
                    }
                },
            );

            let mut debug_notes = Vec::new();
            if let Some(bad_wm_pid) = resolved_pid.rejected_container_wm_pid {
                debug_notes.push(format!(
                    "ignored container/kernel _NET_WM_PID={bad_wm_pid} (ADR-005 protection)"
                ));
            }

            let proc_probe = resolved_pid.pid.map(|pid| {
                proc_cache
                    .entry(pid)
                    .or_insert_with(|| probe_process(pid, &unix_sockets))
                    .clone()
            });

            // Scenario C helper: check if a window's _NET_WM_PID differs from the socket holder and exited.
            if let Some(holder_pid) = resolved_pid.pid {
                for win in &windows {
                    if let Some(wm_pid) = win.wm_pid {
                        if wm_pid > 2 && wm_pid != holder_pid {
                            let wm_probe = proc_cache
                                .entry(wm_pid)
                                .or_insert_with(|| probe_process(wm_pid, &unix_sockets));
                            if matches!(wm_probe, ProcessProbeResult::Exited) {
                                debug_notes.push(format!(
                                    "wm_pid_exited: window 0x{:08x} owned by exited PID {wm_pid} while slot held by PID {holder_pid}",
                                    win.xid
                                ));
                            }
                        }
                    }
                }
            }

            let is_server_slot = client_id == 0;
            let is_self = client_id == self_base || resolved_pid.pid == Some(self_pid);

            let (process_status, proc_details): (ProcessStatus, Option<&ProcessDetails>) =
                match (&proc_probe, is_server_slot, self.is_local_connection) {
                    (Some(ProcessProbeResult::Alive(details)), _, _) => {
                        (details.status, Some(details.as_ref()))
                    }
                    (Some(ProcessProbeResult::Exited), _, _) => {
                        (ProcessStatus::ExitedOrphaned, None)
                    }
                    (Some(ProcessProbeResult::Restricted), _, _) => {
                        (ProcessStatus::RemoteOrRestricted, None)
                    }
                    (None, true, _) => (ProcessStatus::Running, None),
                    (None, false, true) => (ProcessStatus::RetainedNoPid, None),
                    (None, false, false) => (ProcessStatus::RemoteOrRestricted, None),
                };

            // Aggregate resource counts & bytes by normalized `ResourceKind`.
            let mut by_kind: BTreeMap<ResourceKind, (u64, Option<u64>)> = BTreeMap::new();
            let mut qrb_pixmap_bytes: Option<u64> = None;
            for (atom, count) in &raw.counts_by_atom {
                let kind = self
                    .atom_cache
                    .get(*atom)
                    .map(|name| ResourceKind::from_atom_name(name.as_ref()))
                    .unwrap_or_else(|| ResourceKind::Other(Arc::from(format!("Atom({atom})"))));

                let reported_bytes = raw
                    .resource_sizes
                    .as_ref()
                    .map(|report| report.bytes_by_atom.get(atom).copied().unwrap_or(0));

                if kind == ResourceKind::Pixmap {
                    if let Some(b) = reported_bytes {
                        qrb_pixmap_bytes = Some(qrb_pixmap_bytes.unwrap_or(0).saturating_add(b));
                    }
                }

                let entry = by_kind.entry(kind).or_insert((0, None));
                entry.0 = entry.0.saturating_add(*count);
                entry.1 = match (entry.1, reported_bytes) {
                    (Some(a), Some(b)) => Some(a.saturating_add(b)),
                    (None, Some(b)) => Some(b),
                    (Some(a), None) => Some(a),
                    (None, None) => None,
                };
            }

            if !supports_v1_2 {
                debug_notes.push(
                    "xres_1_0: per-type bytes unavailable (requires XRes v1.2 QueryResourceBytes); using QueryClientPixmapBytes fallback"
                        .to_owned(),
                );
            } else if let Some(report) = &raw.resource_sizes {
                if report.max_ref_count > 1 || report.cross_references > 0 {
                    debug_notes.push(format!(
                        "xres_1_2: max_ref_count={}, use_count={}, cross_references={}",
                        report.max_ref_count, report.total_use_count, report.cross_references
                    ));
                }
            }
            if let Some(qrb_pix) = qrb_pixmap_bytes {
                if qrb_pix != raw.pixmap_bytes {
                    debug_notes.push(format!(
                        "pixmap_bytes_diff: QueryClientPixmapBytes={} B vs QueryResourceBytes={} B (using max without double-counting; shared ref_count>1 or cross_references may cause this)",
                        raw.pixmap_bytes, qrb_pix
                    ));
                }
            }

            // Ensure Pixmap bytes from QueryClientPixmapBytes are reflected even in XRes v1.0.
            if raw.pixmap_bytes > 0 {
                let entry = by_kind.entry(ResourceKind::Pixmap).or_insert((0, None));
                let cur = entry.1.unwrap_or(0);
                entry.1 = Some(cur.max(raw.pixmap_bytes));
            }

            let mut resources: Vec<ResourceBreakdownRow> = by_kind
                .into_iter()
                .map(|(kind, (count, bytes))| ResourceBreakdownRow {
                    kind,
                    count,
                    bytes,
                    delta_count: 0,
                    delta_bytes: None,
                })
                .collect();
            resources.sort_by(|a, b| a.kind.cmp(&b.kind));

            let total_objects: u64 = resources.iter().map(|r| r.count).sum();
            let other_resource_bytes: u64 = resources
                .iter()
                .filter(|r| r.kind != ResourceKind::Pixmap)
                .filter_map(|r| r.bytes)
                .sum();
            let pixmap_bytes = resources
                .iter()
                .find(|r| r.kind == ResourceKind::Pixmap)
                .and_then(|r| r.bytes)
                .unwrap_or(raw.pixmap_bytes);
            let total_estimated_bytes = pixmap_bytes.saturating_add(other_resource_bytes);

            let app_name = resolve_app_name(
                &windows,
                proc_details.map(|d| d.stat.comm.as_str()),
                proc_details.and_then(|d| d.exe_path.as_deref()),
                proc_details
                    .map(|d| d.cmdline_args.as_slice())
                    .unwrap_or(&[]),
                client_id,
                is_server_slot,
            );

            let protocol = match self.server_kind {
                DisplayServerKind::XWayland => ClientProtocol::XWayland,
                _ => ClientProtocol::X11,
            };

            let gpu_metrics = if self.is_local_connection {
                resolved_pid.pid.map(|pid| {
                    let proc_root = Path::new("/proc");
                    let wayland_paths = find_wayland_socket_paths(None);
                    let wayland_inodes = load_wayland_socket_inodes(proc_root, &wayland_paths);
                    let (m, _) = collect_process_gpu_wayland_metrics(
                        proc_root,
                        pid,
                        &HashSet::new(),
                        &wayland_inodes,
                    );
                    if m.drm_fd_count > 0 && !m.has_drm_memory_stats {
                        let kver =
                            read_kernel_release(proc_root).unwrap_or_else(|| "unknown".to_owned());
                        debug_notes.push(format!(
                            "Kernel DRM fdinfo memory stats: N/A on kernel {kver}"
                        ));
                    }
                    m
                })
            } else {
                None
            };

            let summary = AppResourceSummary {
                app_name,
                is_self,
                container: proc_details
                    .map(|d| d.container)
                    .unwrap_or(ContainerKind::Native),
                protocol,
                client_id,
                client_mask: raw.client.resource_mask,
                pid: resolved_pid.pid,
                process_identity: proc_details.map(|d| d.identity),
                process_status,
                total_objects,
                pixmap_bytes,
                other_resource_bytes,
                total_estimated_bytes,
                leak_status: LeakStatus::Ok,
                leak_reason: None,
            };

            let mut detail = AppDetailedSnapshot {
                summary,
                timestamp: timestamp.clone(),
                ppid: proc_details.map(|d| d.stat.ppid),
                uid: proc_details.and_then(|d| d.uid),
                user_name: proc_details.and_then(|d| d.user_name.clone()),
                exe_path: proc_details.and_then(|d| d.exe_path.clone()),
                cmdline: proc_details.and_then(|d| d.redacted_cmdline.clone()),
                proc_state_char: proc_details.map(|d| d.stat.state),
                vm_rss_bytes: proc_details.and_then(|d| d.vm_rss_bytes),
                windows,
                resources,
                leak_explanations: Vec::new(),
                pid_source: resolved_pid.source,
                open_x11_sockets: proc_details
                    .map(|d| d.open_x11_sockets.clone())
                    .unwrap_or_default(),
                debug_notes,
                trace_summary: None,
                gpu_metrics,
            };

            if let Some(prev) = self.prev_details.get(&client_id) {
                detail.apply_deltas_from(prev);
            }

            let _ =
                self.detector
                    .evaluate_client(&mut detail, elapsed_secs, self.is_local_connection);

            self.prev_details.insert(client_id, detail.clone());
            results.push(detail);
        }

        // Deterministic sort: highest leak severity first, then total bytes, total objects, client_id.
        results.sort_by(|a, b| {
            b.summary
                .leak_status
                .cmp(&a.summary.leak_status)
                .then_with(|| {
                    b.summary
                        .total_estimated_bytes
                        .cmp(&a.summary.total_estimated_bytes)
                })
                .then_with(|| b.summary.total_objects.cmp(&a.summary.total_objects))
                .then_with(|| a.summary.client_id.cmp(&b.summary.client_id))
        });

        Ok(results)
    }
}

impl DisplayBackend for X11Backend {
    fn target(&self) -> &ConnectionTarget {
        &self.target
    }

    fn poll_clients(&mut self) -> Result<ClientListSnapshot, InspectorError> {
        let start = Instant::now();
        let display_label = self.target.display_label();
        let timeout_ms = self.timeout_ms();

        let clients_reply = self
            .conn
            .res_query_clients()
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?
            .reply()
            .map_err(|e| map_reply_error(e, &display_label, timeout_ms))?;

        let mut warnings = Vec::new();
        let mut detailed_list =
            self.poll_selected_clients(&clients_reply.clients, None, &mut warnings)?;

        // Append native Wayland clients when inspecting a local session with Wayland sockets (task 016).
        if self.is_local_connection {
            let wayland_paths = find_wayland_socket_paths(None);
            if !wayland_paths.is_empty() {
                let proc_root = Path::new("/proc");
                let x11_pids: HashSet<u32> =
                    detailed_list.iter().filter_map(|d| d.summary.pid).collect();
                let kernel_release = read_kernel_release(proc_root);
                let timestamp = current_timestamp_utc();
                let elapsed_secs = self.started_at.elapsed().as_secs();
                for wl_client in
                    discover_native_wayland_clients(proc_root, &wayland_paths, &x11_pids, &[])
                {
                    let mut detail = build_wayland_detailed_snapshot(
                        &wl_client,
                        timestamp.clone(),
                        kernel_release.as_deref(),
                    );
                    let cid = detail.summary.client_id;
                    if let Some(prev) = self.prev_details.get(&cid) {
                        detail.apply_deltas_from(prev);
                    }
                    let _ = self
                        .detector
                        .evaluate_client(&mut detail, elapsed_secs, true);
                    self.prev_details.insert(cid, detail.clone());
                    detailed_list.push(detail);
                }
            }
        }

        let active_ids: HashSet<u32> = detailed_list.iter().map(|d| d.summary.client_id).collect();
        self.prev_details.retain(|id, _| active_ids.contains(id));

        let mut clients = Vec::with_capacity(detailed_list.len());
        let mut details_by_client = BTreeMap::new();
        for detail in detailed_list {
            clients.push(detail.summary.clone());
            details_by_client.insert(detail.summary.client_id, detail);
        }

        let poll_duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let server = self.build_server_info(poll_duration_ms, warnings);

        Ok(ClientListSnapshot {
            server,
            clients,
            details_by_client,
        })
    }

    fn poll_client_detail(
        &mut self,
        client_id: u32,
    ) -> Result<Option<AppDetailedSnapshot>, InspectorError> {
        if let Some(wl_pid) = pid_from_synthetic_wayland_client_id(client_id) {
            let proc_root = Path::new("/proc");
            let wayland_paths = find_wayland_socket_paths(None);
            let timestamp = current_timestamp_utc();
            let Some(mut detail) = poll_single_native_wayland_client(
                proc_root,
                wl_pid,
                &wayland_paths,
                &[],
                timestamp,
            ) else {
                self.prev_details.remove(&client_id);
                let _ = self.detector.record_client_vanished(client_id);
                return Ok(None);
            };
            if let Some(prev) = self.prev_details.get(&client_id) {
                detail.apply_deltas_from(prev);
            }
            let elapsed_secs = self.started_at.elapsed().as_secs();
            let _ = self
                .detector
                .evaluate_client(&mut detail, elapsed_secs, true);
            self.prev_details.insert(client_id, detail.clone());
            return Ok(Some(detail));
        }

        let display_label = self.target.display_label();
        let timeout_ms = self.timeout_ms();

        let clients_reply = self
            .conn
            .res_query_clients()
            .map_err(|e| map_connection_error(e, &display_label, timeout_ms))?
            .reply()
            .map_err(|e| map_reply_error(e, &display_label, timeout_ms))?;

        let Some(client) = clients_reply
            .clients
            .into_iter()
            .find(|c| c.resource_base == client_id)
        else {
            self.prev_details.remove(&client_id);
            let _ = self.detector.record_client_vanished(client_id);
            return Ok(None);
        };

        let mut warnings = Vec::new();
        let mut list = self.poll_selected_clients(&[client], Some(client_id), &mut warnings)?;
        Ok(list.pop())
    }
}

/// Deterministic mock backend for unit and integration tests across `core`, `cli`, and `gui`.
#[derive(Debug, Default)]
pub struct MockBackend {
    target: ConnectionTarget,
    client_polls: VecDeque<Result<ClientListSnapshot, InspectorError>>,
    detail_polls: VecDeque<Result<Option<AppDetailedSnapshot>, InspectorError>>,
    last_snapshot: Option<ClientListSnapshot>,
}

impl MockBackend {
    /// Creates an empty mock backend with the given target.
    #[must_use]
    pub fn new(target: ConnectionTarget) -> Self {
        Self {
            target,
            client_polls: VecDeque::new(),
            detail_polls: VecDeque::new(),
            last_snapshot: None,
        }
    }

    /// Queues the next result returned by [`DisplayBackend::poll_clients`].
    pub fn push_client_poll(&mut self, result: Result<ClientListSnapshot, InspectorError>) {
        self.client_polls.push_back(result);
    }

    /// Queues the next result returned by [`DisplayBackend::poll_client_detail`].
    pub fn push_detail_poll(
        &mut self,
        result: Result<Option<AppDetailedSnapshot>, InspectorError>,
    ) {
        self.detail_polls.push_back(result);
    }
}

impl DisplayBackend for MockBackend {
    fn target(&self) -> &ConnectionTarget {
        &self.target
    }

    fn poll_clients(&mut self) -> Result<ClientListSnapshot, InspectorError> {
        if let Some(next) = self.client_polls.pop_front() {
            if let Ok(ref snap) = next {
                self.last_snapshot = Some(snap.clone());
            }
            return next;
        }
        if let Some(ref snap) = self.last_snapshot {
            return Ok(snap.clone());
        }
        Err(InspectorError::DisplayConnect {
            target: self.target.display_label(),
            detail: "mock backend has no queued client snapshot".to_owned(),
        })
    }

    fn poll_client_detail(
        &mut self,
        client_id: u32,
    ) -> Result<Option<AppDetailedSnapshot>, InspectorError> {
        if let Some(next) = self.detail_polls.pop_front() {
            return next;
        }
        Ok(self
            .last_snapshot
            .as_ref()
            .and_then(|snap| snap.details_by_client.get(&client_id).cloned()))
    }
}

pub(crate) fn load_xauth_credentials(
    explicit_path: Option<&Path>,
    family: Family,
    address: &[u8],
    display: u16,
) -> Result<(Vec<u8>, Vec<u8>), InspectorError> {
    if let Some(path) = explicit_path {
        let file = File::open(path).map_err(|source| InspectorError::Auth {
            target: path.display().to_string(),
            detail: format!("failed to open explicit XAUTHORITY file: {source}"),
        })?;
        let mut reader = BufReader::new(file);
        if let Some((name, cookie)) =
            read_matching_xauth_entry(&mut reader, family, address, display)
        {
            return Ok((name, cookie.into_bytes()));
        }
        return Ok((Vec::new(), Vec::new()));
    }

    if let Ok(Some((name, data))) = get_auth(family, address, display) {
        if !name.is_empty() && !data.is_empty() {
            return Ok((name, data));
        }
    }

    if let Some((path, name, cookie)) =
        resolve_xauthority_for_display(None, family, address, display)
    {
        let disp_num = u32::from(display);
        tracing::debug!(
            xauthority = %path.display(),
            display_num = disp_num,
            "resolved XAUTHORITY cookie via smart fallback"
        );
        return Ok((name, cookie.into_bytes()));
    }

    Ok((Vec::new(), Vec::new()))
}

fn parse_local_display_number(display: &str) -> Option<u32> {
    let trimmed = display.trim();
    let after_colon = trimmed
        .strip_prefix(':')
        .or_else(|| trimmed.strip_prefix("unix/:"))
        .or_else(|| {
            trimmed
                .strip_prefix("unix:")
                .and_then(|rest| rest.strip_prefix(':').or(Some(rest)))
        })?;
    let num_str = after_colon.split('.').next().unwrap_or(after_colon).trim();
    num_str.parse::<u32>().ok()
}

fn detect_local_x_server_comm(display: Option<&str>, is_local: bool) -> Option<String> {
    if !is_local {
        return None;
    }
    let display_num = display.and_then(parse_local_display_number)?;
    let lock_path = format!("/tmp/.X{display_num}-lock");
    let pid_text = std::fs::read_to_string(lock_path).ok()?;
    let pid: u32 = pid_text.trim().parse().ok()?;
    if pid == 0 {
        return None;
    }
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let comm_trimmed = comm.trim().to_owned();
    let lower = comm_trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "xvfb" | "xwayland" | "xorg" | "xvnc" | "x0vncserver" | "xtigervnc" | "xrdp"
    ) || lower.contains("xvfb")
        || lower.contains("xwayland")
        || lower.contains("xvnc")
        || lower.contains("xrdp")
    {
        Some(comm_trimmed)
    } else {
        None
    }
}

fn detect_display_server_kind(
    vendor: &str,
    wayland_display: Option<&str>,
    xdg_session_type: Option<&str>,
    _display: Option<&str>,
    server_comm: Option<&str>,
) -> DisplayServerKind {
    // Prefer verified server process name (e.g. from `/tmp/.X<N>-lock` + `/proc/<pid>/comm`)
    // over inherited session env vars so `Xvfb` launched inside a Wayland session is never
    // misclassified as `XWayland` (BUG-01).
    if let Some(comm) = server_comm {
        let c = comm.to_ascii_lowercase();
        if c.contains("xvfb") {
            return DisplayServerKind::Xvfb;
        }
        if c.contains("xwayland") {
            return DisplayServerKind::XWayland;
        }
        if c.contains("xvnc") || c.contains("vnc") {
            return DisplayServerKind::Xvnc;
        }
        if c.contains("xrdp") {
            return DisplayServerKind::Xrdp;
        }
        if c == "xorg" || c == "x" {
            return DisplayServerKind::Xorg;
        }
    }

    let v = vendor.to_ascii_lowercase();
    if v.contains("xvfb") {
        return DisplayServerKind::Xvfb;
    }
    if v.contains("tigervnc") || v.contains("realvnc") || v.contains("vnc") {
        return DisplayServerKind::Xvnc;
    }
    if v.contains("xrdp") || v.contains("neutrinolabs") {
        return DisplayServerKind::Xrdp;
    }
    if wayland_display.is_some()
        || xdg_session_type
            .map(|s| s.eq_ignore_ascii_case("wayland"))
            .unwrap_or(false)
    {
        return DisplayServerKind::XWayland;
    }
    if v.contains("x.org") || v.contains("xorg") || v.contains("freedesktop") {
        return DisplayServerKind::Xorg;
    }
    DisplayServerKind::Unknown
}

fn non_empty_utf8(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes)
        .trim_end_matches('\0')
        .trim()
        .to_owned();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn parse_wm_class(bytes: &[u8]) -> Option<(String, String)> {
    let mut parts = bytes.split(|&b| b == 0);
    let instance = parts
        .next()
        .map(|b| String::from_utf8_lossy(b).trim().to_owned())
        .unwrap_or_default();
    let class = parts
        .next()
        .map(|b| String::from_utf8_lossy(b).trim().to_owned())
        .unwrap_or_default();
    if instance.is_empty() && class.is_empty() {
        None
    } else {
        Some((instance, class))
    }
}

pub(crate) fn map_connect_error(
    err: ConnectError,
    target: &str,
    timeout_ms: u64,
) -> InspectorError {
    match err {
        ConnectError::SetupAuthenticate(auth) => InspectorError::Auth {
            target: target.to_owned(),
            detail: String::from_utf8_lossy(&auth.reason).into_owned(),
        },
        ConnectError::SetupFailed(failed) => {
            let reason = String::from_utf8_lossy(&failed.reason).into_owned();
            let lower = reason.to_ascii_lowercase();
            if lower.contains("auth")
                || lower.contains("protocol")
                || lower.contains("cookie")
                || lower.contains("denied")
                || lower.contains("not authorized")
            {
                InspectorError::Auth {
                    target: target.to_owned(),
                    detail: reason,
                }
            } else {
                InspectorError::DisplayConnect {
                    target: target.to_owned(),
                    detail: reason,
                }
            }
        }
        ConnectError::IoError(io_err) if io_err.kind() == io::ErrorKind::TimedOut => {
            InspectorError::ServerTimeout {
                target: target.to_owned(),
                timeout_ms,
            }
        }
        other => InspectorError::DisplayConnect {
            target: target.to_owned(),
            detail: other.to_string(),
        },
    }
}

fn map_connection_error(err: ConnectionError, target: &str, timeout_ms: u64) -> InspectorError {
    match err {
        ConnectionError::IoError(io_err) if io_err.kind() == io::ErrorKind::TimedOut => {
            InspectorError::ServerTimeout {
                target: target.to_owned(),
                timeout_ms,
            }
        }
        ConnectionError::UnsupportedExtension => InspectorError::MissingExtension {
            extension: res::X11_EXTENSION_NAME.to_owned(),
            target: target.to_owned(),
        },
        other => InspectorError::DisplayConnect {
            target: target.to_owned(),
            detail: other.to_string(),
        },
    }
}

fn map_reply_error(err: ReplyError, target: &str, timeout_ms: u64) -> InspectorError {
    match err {
        ReplyError::ConnectionError(conn_err) => map_connection_error(conn_err, target, timeout_ms),
        ReplyError::X11Error(xerr) => InspectorError::Unexpected {
            detail: format!(
                "X11 protocol error on {target}: {:?} (major={}, minor={})",
                xerr.error_kind, xerr.major_opcode, xerr.minor_opcode
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn atom_cache_respects_upper_limit() {
        let mut cache = AtomCache::new(10);
        let initial = cache.len();
        assert!(initial > 0 && initial <= 10);

        for atom in 1000..1050 {
            cache.insert(atom, Arc::from(format!("ATOM_{atom}")));
        }
        assert_eq!(cache.len(), 10);
    }

    #[test]
    fn select_client_pid_prefers_local_client_pid_over_container_wm_pid_2() {
        let windows = vec![WindowInfo {
            xid: 0x0200_0001,
            title: Some("Flatpak App".to_owned()),
            wm_class: Some(("app".to_owned(), "FlatpakApp".to_owned())),
            wm_pid: Some(2), // kthreadd PID inside container namespace!
            wm_client_machine: Some("workstation".to_owned()),
        }];

        // Case 1: XRes v1.2 LocalClientPID always wins!
        let resolved = select_client_pid(Some(45123), &windows, Some("workstation"), true, |pid| {
            pid > 2
        });
        assert_eq!(resolved.pid, Some(45123));
        assert_eq!(resolved.source, PidSource::XResLocalClientPid);

        // Case 2: XRes v1.0 fallback rejects _NET_WM_PID == 2 (kthreadd / container PID)
        let fallback_rejected =
            select_client_pid(None, &windows, Some("workstation"), true, |_| true);
        assert_eq!(fallback_rejected.pid, None);
        assert_eq!(fallback_rejected.source, PidSource::Unknown);
        assert_eq!(fallback_rejected.rejected_container_wm_pid, Some(2));

        // Case 3: XRes v1.0 fallback accepts valid local user PID > 2
        let valid_windows = vec![WindowInfo {
            xid: 0x0200_0002,
            title: Some("Native App".to_owned()),
            wm_class: None,
            wm_pid: Some(7777),
            wm_client_machine: Some("workstation".to_owned()),
        }];
        let fallback_ok =
            select_client_pid(None, &valid_windows, Some("workstation"), true, |pid| {
                pid == 7777
            });
        assert_eq!(fallback_ok.pid, Some(7777));
        assert_eq!(fallback_ok.source, PidSource::EwmhNetWmPid);

        // Case 4: XRes v1.0 fallback rejects mismatched remote hostname
        let fallback_remote =
            select_client_pid(None, &valid_windows, Some("other-host"), true, |_| true);
        assert_eq!(fallback_remote.pid, None);
        assert_eq!(fallback_remote.source, PidSource::Unknown);
    }

    #[test]
    fn xauth_reader_parses_mit_magic_cookie_record() {
        let mut raw = Vec::new();
        let push_str = |buf: &mut Vec<u8>, data: &[u8]| {
            buf.extend_from_slice(&(u16::try_from(data.len()).unwrap()).to_be_bytes());
            buf.extend_from_slice(data);
        };
        // Family::LOCAL (256)
        raw.extend_from_slice(&256u16.to_be_bytes());
        push_str(&mut raw, b"myhost");
        push_str(&mut raw, b"99");
        push_str(&mut raw, b"MIT-MAGIC-COOKIE-1");
        push_str(&mut raw, &[0xde, 0xad, 0xbe, 0xef]);

        let mut cursor = Cursor::new(raw);
        let found = read_matching_xauth_entry(&mut cursor, Family::LOCAL, b"myhost", 99).unwrap();
        assert_eq!(found.0, b"MIT-MAGIC-COOKIE-1");
        assert_eq!(found.1.into_bytes(), vec![0xde, 0xad, 0xbe, 0xef]);
    }

    #[test]
    fn transient_x11_error_recognizes_bad_value_and_bad_window() {
        let mk_err = |kind: X11ErrorKind| {
            ReplyError::X11Error(x11rb::x11_utils::X11Error {
                error_kind: kind,
                error_code: 0,
                sequence: 1,
                bad_value: 0x0240_0000,
                minor_opcode: 0,
                major_opcode: 140,
                extension_name: Some("X-Resource".to_owned()),
                request_name: Some("QueryClientResources"),
            })
        };
        assert!(is_transient_x11_error(&mk_err(X11ErrorKind::Value)));
        assert!(is_transient_x11_error(&mk_err(X11ErrorKind::Window)));
        assert!(is_transient_x11_error(&mk_err(X11ErrorKind::Drawable)));
        assert!(!is_transient_x11_error(&mk_err(X11ErrorKind::Access)));
    }

    #[test]
    fn mock_backend_returns_queued_snapshots_and_errors() {
        let mut mock = MockBackend::new(ConnectionTarget::for_display(":42"));
        mock.push_client_poll(Err(InspectorError::ServerTimeout {
            target: ":42".to_owned(),
            timeout_ms: 3000,
        }));
        let err = mock.poll_clients().unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::ServerTimeout);
    }

    #[test]
    fn timed_stream_enforces_poll_timeout_on_frozen_peer() {
        use std::os::unix::net::UnixStream;

        let (client_sock, _frozen_server_sock) = UnixStream::pair().unwrap();
        let (default_stream, _) = DefaultStream::from_unix_stream(client_sock).unwrap();
        let timed = TimedStream::new(default_stream, Duration::from_millis(80));

        let start = Instant::now();
        let err = timed.poll(PollMode::Readable).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "poll timeout should return promptly, elapsed={:?}",
            start.elapsed()
        );
    }

    #[test]
    fn detect_display_server_kind_prefers_server_comm_over_inherited_wayland_env() {
        // Regression test for BUG-01: Xvfb launched inside a Wayland session with
        // inherited XDG_SESSION_TYPE=wayland must be classified as Xvfb, not XWayland.
        assert_eq!(
            detect_display_server_kind(
                "The X.Org Foundation",
                None,
                Some("wayland"),
                Some(":96"),
                Some("Xvfb"),
            ),
            DisplayServerKind::Xvfb
        );
        assert_eq!(
            detect_display_server_kind(
                "The X.Org Foundation",
                Some("wayland-0"),
                Some("wayland"),
                Some(":0"),
                Some("Xwayland"),
            ),
            DisplayServerKind::XWayland
        );
        assert_eq!(
            detect_display_server_kind(
                "The X.Org Foundation",
                None,
                Some("x11"),
                Some(":0"),
                Some("Xorg"),
            ),
            DisplayServerKind::Xorg
        );
        // Fallback when server_comm is unavailable (remote / hidepid):
        assert_eq!(
            detect_display_server_kind(
                "The X.Org Foundation",
                Some("wayland-0"),
                Some("wayland"),
                Some(":0"),
                None,
            ),
            DisplayServerKind::XWayland
        );
    }

    #[test]
    fn parse_local_display_number_handles_standard_and_unix_forms() {
        assert_eq!(parse_local_display_number(":0"), Some(0));
        assert_eq!(parse_local_display_number(":96.0"), Some(96));
        assert_eq!(parse_local_display_number("unix/:12"), Some(12));
        assert_eq!(parse_local_display_number("localhost:10.0"), None);
    }

    #[test]
    fn xauth_reader_rejects_oversized_and_truncated_fields() {
        // Regression test for GAP-02: reject > MAX_XAUTH_FIELD_BYTES without allocating.
        let mut oversized = Vec::new();
        oversized
            .extend_from_slice(&(u16::try_from(MAX_XAUTH_FIELD_BYTES + 1).unwrap()).to_be_bytes());
        let mut cursor = Cursor::new(oversized);
        let err = read_xauth_bytes(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Truncated payload declaring 100 bytes with only 3 bytes available.
        let mut truncated = Vec::new();
        truncated.extend_from_slice(&100u16.to_be_bytes());
        truncated.extend_from_slice(b"abc");
        let mut cursor2 = Cursor::new(truncated);
        let err2 = read_xauth_bytes(&mut cursor2).unwrap_err();
        assert_eq!(err2.kind(), io::ErrorKind::UnexpectedEof);
    }
}
