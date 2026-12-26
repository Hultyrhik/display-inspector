//! Unified display-server inspection data models and connection parameters.
//!
//! Shared across `core`, `cli`, and `gui` per ADR-001 (DRY, UI-independent).

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::gpu_wayland::{ClientProtocol, GpuWaylandMetrics};

/// Default socket I/O timeout protecting against frozen X servers or GPU hangs (ADR-002).
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(3);

/// Connection parameters for a display server backend.
///
/// Designed from day one for multi-display switching (task `011`) and SSH sessions (task `020`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionTarget {
    /// Optional X11 display string (e.g. `":0"`, `":1"`, `"localhost:10.0"`).
    /// When `None`, the backend resolves `$DISPLAY`.
    pub display: Option<String>,
    /// Optional explicit path to an `XAUTHORITY` cookie file.
    /// When `None`, standard `$XAUTHORITY` / `~/.Xauthority` resolution is used.
    pub xauthority: Option<PathBuf>,
    /// Read/write socket poll timeout preventing indefinite hangs on a frozen X server.
    pub io_timeout: Duration,
}

impl Default for ConnectionTarget {
    fn default() -> Self {
        Self {
            display: None,
            xauthority: None,
            io_timeout: DEFAULT_IO_TIMEOUT,
        }
    }
}

impl ConnectionTarget {
    /// Creates a target for an explicit display string with the default timeout.
    #[must_use]
    pub fn for_display(display: impl Into<String>) -> Self {
        Self {
            display: Some(display.into()),
            ..Self::default()
        }
    }

    /// Returns a human-readable display label suitable for error messages and headers.
    #[must_use]
    pub fn display_label(&self) -> String {
        self.display
            .clone()
            .or_else(|| std::env::var("DISPLAY").ok().filter(|v| !v.is_empty()))
            .unwrap_or_else(|| "<unset DISPLAY>".to_owned())
    }
}

/// Detected type of display server environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayServerKind {
    Xorg,
    XWayland,
    WaylandOnly,
    Xvnc,
    Xrdp,
    Xvfb,
    Unknown,
}

impl DisplayServerKind {
    /// Stable short label for summaries and badges.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xorg => "Xorg",
            Self::XWayland => "XWayland",
            Self::WaylandOnly => "Wayland",
            Self::Xvnc => "Xvnc",
            Self::Xrdp => "Xrdp",
            Self::Xvfb => "Xvfb",
            Self::Unknown => "Unknown",
        }
    }
}

impl fmt::Display for DisplayServerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Protocol extensions advertised by the connected X11 display server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtensionCapabilities {
    /// Negotiated `X-Resource` (`XRes`) version, e.g. `Some((1, 2))` or `Some((1, 0))`.
    pub xres_version: Option<(u16, u16)>,
    pub has_record: bool,
    pub has_randr: bool,
    pub has_xfixes: bool,
    pub has_shm: bool,
    pub has_render: bool,
}

impl ExtensionCapabilities {
    /// Returns `true` when `XRes` v1.2+ (`QueryClientIds`, `QueryResourceBytes`) is supported.
    #[must_use]
    pub const fn supports_xres_1_2(self) -> bool {
        match self.xres_version {
            Some((major, minor)) => major > 1 || (major == 1 && minor >= 2),
            None => false,
        }
    }
}

/// Non-blocking RandR (`GetScreenResourcesCurrent`) summary of connected/active monitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MonitorOutputSummary {
    pub randr_available: bool,
    pub connected_outputs: u16,
    pub active_crtcs: u16,
    pub disconnected_outputs: u16,
    /// True when connected outputs exist but none have an active CRTC (e.g. DPMS off or lid closed).
    pub dpms_sleeping: bool,
}

impl MonitorOutputSummary {
    /// Returns a compact diagnostic summary string for debug panels and reports.
    #[must_use]
    pub fn compact_label(self) -> String {
        if !self.randr_available {
            return "RandR N/A".to_owned();
        }
        let sleep_tag = if self.dpms_sleeping {
            " (DPMS/sleep)"
        } else {
            ""
        };
        format!(
            "{} connected, {} active, {} disconnected{sleep_tag}",
            self.connected_outputs, self.active_crtcs, self.disconnected_outputs
        )
    }
}

/// Metadata and health status of the inspected display server at a snapshot instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayServerInfo {
    pub kind: DisplayServerKind,
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_session_type: Option<String>,
    pub xdg_current_desktop: Option<String>,
    /// True when an X11 socket exists for socket-activated XWayland, but no `Xwayland` process is running yet.
    pub xwayland_on_demand_idle: bool,
    pub vendor: String,
    pub release_number: u32,
    pub protocol_version: (u16, u16),
    pub resource_id_base: u32,
    pub resource_id_mask: u32,
    pub extensions: ExtensionCapabilities,
    /// Non-blocking monitor/output summary from `RandR GetScreenResourcesCurrent`.
    pub monitor_summary: Option<MonitorOutputSummary>,
    /// Snapshot timestamp with second precision (`YYYY-MM-DD HH:MM:SS` UTC).
    pub timestamp: String,
    /// End-to-end poll duration in milliseconds.
    pub poll_duration_ms: u64,
    /// Non-fatal collection warnings (e.g. client exited mid-poll, `/proc` EACCES).
    pub warnings: Vec<String>,
}

/// Sandbox or container runtime detected for a client process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ContainerKind {
    #[default]
    Native,
    Snap,
    Flatpak,
    Container,
}

impl ContainerKind {
    /// Concise badge label (`None` for native processes).
    #[must_use]
    pub const fn badge(self) -> Option<&'static str> {
        match self {
            Self::Native => None,
            Self::Snap => Some("Snap"),
            Self::Flatpak => Some("Flatpak"),
            Self::Container => Some("Container"),
        }
    }
}

/// Unique process instance identity protecting against Linux PID reuse (ADR-005).
///
/// A process is considered the same instance only while both `pid` and `starttime_ticks`
/// (field 22 of `/proc/<pid>/stat`) remain unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub starttime_ticks: u64,
}

/// Lifecycle state of the client process owning an X11 connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessStatus {
    Running,
    Sleeping,
    Stopped,
    Zombie,
    UninterruptibleDiskGpu,
    ExitedOrphaned,
    RetainedNoPid,
    RemoteOrRestricted,
}

impl ProcessStatus {
    /// Short canonical status label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Sleeping => "Sleeping",
            Self::Stopped => "Stopped",
            Self::Zombie => "Zombie",
            Self::UninterruptibleDiskGpu => "Uninterruptible (D)",
            Self::ExitedOrphaned => "Exited / Orphaned",
            Self::RetainedNoPid => "Retained (No PID)",
            Self::RemoteOrRestricted => "Remote / Restricted",
        }
    }

    /// Returns `true` if the underlying process is dead or detached while resources remain.
    #[must_use]
    pub const fn is_orphaned_or_retained(self) -> bool {
        matches!(self, Self::ExitedOrphaned | Self::RetainedNoPid)
    }
}

impl fmt::Display for ProcessStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Method used to associate an X11 client slot with an OS process ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PidSource {
    /// Kernel-verified host PID via `XRes` v1.2 `QueryClientIds(LocalClientPID)` (`SO_PEERCRED`).
    XResLocalClientPid,
    /// Fallback from window property `_NET_WM_PID` (validated against hostname and `pid > 2`).
    EwmhNetWmPid,
    /// PID could not be resolved reliably (remote client, retained resources, or restricted `/proc`).
    #[default]
    Unknown,
}

impl PidSource {
    /// Human-readable debug label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::XResLocalClientPid => "XResLocalClientPid",
            Self::EwmhNetWmPid => "EwmhNetWmPid",
            Self::Unknown => "Unknown",
        }
    }
}

/// Severity classification produced by the multi-level leak detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum LeakStatus {
    #[default]
    Ok,
    Growing,
    SuspectedLeak,
    OrphanedLeak,
}

impl LeakStatus {
    /// Short canonical badge text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Growing => "GROWING",
            Self::SuspectedLeak => "SUSPECTED LEAK",
            Self::OrphanedLeak => "ORPHANED LEAK",
        }
    }
}

impl fmt::Display for LeakStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Categorized X11 server resource type with deterministic ordering.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Window,
    Pixmap,
    Gc,
    Font,
    Cursor,
    Colormap,
    Picture,
    GlyphSet,
    PictFormat,
    ShmSeg,
    Damage,
    Fence,
    SyncCounter,
    PassiveGrab,
    Other(Arc<str>),
}

impl ResourceKind {
    /// Canonical display name for tables and reports.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Window => "Window",
            Self::Pixmap => "Pixmap",
            Self::Gc => "GC",
            Self::Font => "Font",
            Self::Cursor => "Cursor",
            Self::Colormap => "Colormap",
            Self::Picture => "Picture",
            Self::GlyphSet => "GlyphSet",
            Self::PictFormat => "PictFormat",
            Self::ShmSeg => "ShmSeg",
            Self::Damage => "Damage",
            Self::Fence => "Fence",
            Self::SyncCounter => "SyncCounter",
            Self::PassiveGrab => "PassiveGrab",
            Self::Other(name) => name.as_ref(),
        }
    }

    /// Maps an X11 resource type atom name (e.g. `"PIXMAP"`, `"CURSOR"`, `"SHM SEG"`)
    /// into a normalized [`ResourceKind`].
    #[must_use]
    pub fn from_atom_name(name: &str) -> Self {
        let trimmed = name.trim();
        let normalized: String = trimmed
            .chars()
            .filter(|c| !matches!(c, ' ' | '_' | '-'))
            .map(|c| c.to_ascii_uppercase())
            .collect();

        match normalized.as_str() {
            "WINDOW" => Self::Window,
            "PIXMAP" => Self::Pixmap,
            "GC" | "GCONTEXT" => Self::Gc,
            "FONT" => Self::Font,
            "CURSOR" => Self::Cursor,
            "COLORMAP" => Self::Colormap,
            "PICTURE" | "RENDERPICTURE" => Self::Picture,
            "GLYPHSET" | "RENDERGLYPHSET" => Self::GlyphSet,
            "PICTFORMAT" | "RENDERPICTFORMAT" => Self::PictFormat,
            "SHMSEG" | "MITSHMSEG" => Self::ShmSeg,
            "DAMAGE" => Self::Damage,
            "FENCE" | "SYNCFENCE" => Self::Fence,
            "SYNCCOUNTER" => Self::SyncCounter,
            "PASSIVEGRAB" => Self::PassiveGrab,
            _ => Self::Other(Arc::from(trimmed)),
        }
    }

    const fn sort_rank(&self) -> u8 {
        match self {
            Self::Window => 0,
            Self::Pixmap => 1,
            Self::Gc => 2,
            Self::Font => 3,
            Self::Cursor => 4,
            Self::Colormap => 5,
            Self::Picture => 6,
            Self::GlyphSet => 7,
            Self::PictFormat => 8,
            Self::ShmSeg => 9,
            Self::Damage => 10,
            Self::Fence => 11,
            Self::SyncCounter => 12,
            Self::PassiveGrab => 13,
            Self::Other(_) => 14,
        }
    }
}

impl Ord for ResourceKind {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.sort_rank()
            .cmp(&other.sort_rank())
            .then_with(|| self.as_str().cmp(other.as_str()))
    }
}

impl PartialOrd for ResourceKind {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Single row in a client's resource breakdown table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceBreakdownRow {
    pub kind: ResourceKind,
    pub count: u64,
    /// Server-reported bytes for this resource type.
    /// `None` means the server does not report per-type bytes (e.g. `XRes` v1.0);
    /// `Some(0)` means `XRes` v1.2 explicitly reported `0 B` (common for `Cursor`).
    pub bytes: Option<u64>,
    pub delta_count: i64,
    pub delta_bytes: Option<i64>,
}

/// Summary of a top-level X11 window belonging to a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub xid: u32,
    pub title: Option<String>,
    /// ICCCM `WM_CLASS` pair: `(instance, class)`.
    pub wm_class: Option<(String, String)>,
    pub wm_pid: Option<u32>,
    pub wm_client_machine: Option<String>,
}

/// Row representing one display server client in the application list table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppResourceSummary {
    pub app_name: String,
    /// Marks `display-inspector`'s own X11 connection (`[self]`); excluded from auto-leak alerts.
    pub is_self: bool,
    pub container: ContainerKind,
    /// Display server protocol (`[X11]`, `[XWayland]`, or `[Wayland]`).
    pub protocol: ClientProtocol,
    /// Client XID base (e.g. `0x02400000`).
    pub client_id: u32,
    /// Client XID resource mask (e.g. `0x001fffff`).
    pub client_mask: u32,
    pub pid: Option<u32>,
    pub process_identity: Option<ProcessIdentity>,
    pub process_status: ProcessStatus,
    pub total_objects: u64,
    pub pixmap_bytes: u64,
    pub other_resource_bytes: u64,
    pub total_estimated_bytes: u64,
    pub leak_status: LeakStatus,
    pub leak_reason: Option<String>,
}

impl AppResourceSummary {
    /// Formats `client_id` in canonical 8-digit hex (`0x02400000`).
    #[must_use]
    pub fn client_id_hex(&self) -> String {
        format_client_id(self.client_id)
    }

    /// Formats the application display name including `[self]` and container badges when applicable.
    #[must_use]
    pub fn display_name(&self) -> String {
        let mut out = self.app_name.clone();
        if self.is_self {
            out.push_str(" [self]");
        }
        if let Some(badge) = self.container.badge() {
            out.push_str(" [");
            out.push_str(badge);
            out.push(']');
        }
        out
    }
}

/// Extensible summary for optional X11 `RECORD` XID tracing (populated in task `014`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TraceSummary {
    pub enabled: bool,
    pub active_tracked_xids: usize,
    pub total_events: u64,
    pub note: Option<String>,
}

/// Full inspection snapshot for a single selected application/client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDetailedSnapshot {
    pub summary: AppResourceSummary,
    /// Snapshot timestamp with second precision (`YYYY-MM-DD HH:MM:SS` UTC).
    pub timestamp: String,
    pub ppid: Option<u32>,
    pub uid: Option<u32>,
    pub user_name: Option<String>,
    pub exe_path: Option<PathBuf>,
    /// Redacted process command line (secrets/tokens masked via [`crate::redact_sensitive_cmdline`]).
    pub cmdline: Option<String>,
    pub proc_state_char: Option<char>,
    pub vm_rss_bytes: Option<u64>,
    pub windows: Vec<WindowInfo>,
    /// Deterministically sorted breakdown across all resource types held by this client.
    pub resources: Vec<ResourceBreakdownRow>,
    pub leak_explanations: Vec<String>,
    pub pid_source: PidSource,
    pub open_x11_sockets: Vec<String>,
    pub debug_notes: Vec<String>,
    /// Reserved hook for task `014` (`RECORD` XID trace summary) to keep the model extensible.
    pub trace_summary: Option<TraceSummary>,
    /// Optional pure-Rust GPU / DRM / DMA-BUF / Wayland socket metrics (task `016`).
    pub gpu_metrics: Option<GpuWaylandMetrics>,
}

impl AppDetailedSnapshot {
    /// Computes `delta_count` and `delta_bytes` on `self.resources` relative to `previous`.
    pub fn apply_deltas_from(&mut self, previous: &Self) {
        let prev_map: BTreeMap<&ResourceKind, (u64, Option<u64>)> = previous
            .resources
            .iter()
            .map(|r| (&r.kind, (r.count, r.bytes)))
            .collect();

        for row in &mut self.resources {
            let (prev_count, prev_bytes) = prev_map.get(&row.kind).copied().unwrap_or((0, None));
            row.delta_count = signed_diff(row.count, prev_count);
            row.delta_bytes = match (row.bytes, prev_bytes) {
                (Some(cur), Some(prev)) => Some(signed_diff(cur, prev)),
                (Some(cur), None) => i64::try_from(cur).ok(),
                (None, _) => None,
            };
        }
    }
}

/// Result of polling the full list of display server clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientListSnapshot {
    pub server: DisplayServerInfo,
    pub clients: Vec<AppResourceSummary>,
    /// Per-client resource breakdowns captured in the same pipelined poll.
    pub details_by_client: BTreeMap<u32, AppDetailedSnapshot>,
}

/// Formats an X11 client ID base in canonical `0x00000000` hex notation.
#[must_use]
pub fn format_client_id(client_id: u32) -> String {
    format!("0x{client_id:08x}")
}

/// Computes `current - previous` as a saturating `i64`.
#[must_use]
pub fn signed_diff(current: u64, previous: u64) -> i64 {
    if current >= previous {
        i64::try_from(current - previous).unwrap_or(i64::MAX)
    } else {
        let diff = previous - current;
        i64::try_from(diff).map(|v| -v).unwrap_or(i64::MIN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_kind_maps_common_x11_atoms_and_sorts_deterministically() {
        assert_eq!(ResourceKind::from_atom_name("WINDOW"), ResourceKind::Window);
        assert_eq!(ResourceKind::from_atom_name("PIXMAP"), ResourceKind::Pixmap);
        assert_eq!(ResourceKind::from_atom_name("GC"), ResourceKind::Gc);
        assert_eq!(ResourceKind::from_atom_name("CURSOR"), ResourceKind::Cursor);
        assert_eq!(
            ResourceKind::from_atom_name("SHM SEG"),
            ResourceKind::ShmSeg
        );
        assert_eq!(
            ResourceKind::from_atom_name("SYNC COUNTER"),
            ResourceKind::SyncCounter
        );
        assert_eq!(
            ResourceKind::from_atom_name("PASSIVE GRAB"),
            ResourceKind::PassiveGrab
        );
        assert_eq!(
            ResourceKind::from_atom_name("CUSTOM_EXT"),
            ResourceKind::Other(Arc::from("CUSTOM_EXT"))
        );

        let mut kinds = vec![
            ResourceKind::Other(Arc::from("Zebra")),
            ResourceKind::Cursor,
            ResourceKind::Window,
            ResourceKind::Other(Arc::from("Alpha")),
            ResourceKind::Pixmap,
        ];
        kinds.sort();
        assert_eq!(
            kinds,
            vec![
                ResourceKind::Window,
                ResourceKind::Pixmap,
                ResourceKind::Cursor,
                ResourceKind::Other(Arc::from("Alpha")),
                ResourceKind::Other(Arc::from("Zebra")),
            ]
        );
    }

    #[test]
    fn signed_diff_handles_positive_negative_and_extremes() {
        assert_eq!(signed_diff(15, 10), 5);
        assert_eq!(signed_diff(10, 15), -5);
        assert_eq!(signed_diff(u64::MAX, 0), i64::MAX);
        assert_eq!(signed_diff(0, u64::MAX), i64::MIN);
    }

    #[test]
    fn app_summary_display_name_includes_self_and_container_badges() {
        let summary = AppResourceSummary {
            app_name: "display-inspector".to_owned(),
            is_self: true,
            container: ContainerKind::Flatpak,
            protocol: ClientProtocol::X11,
            client_id: 0x0240_0000,
            client_mask: 0x001f_ffff,
            pid: Some(1234),
            process_identity: Some(ProcessIdentity {
                pid: 1234,
                starttime_ticks: 999,
            }),
            process_status: ProcessStatus::Running,
            total_objects: 5,
            pixmap_bytes: 0,
            other_resource_bytes: 0,
            total_estimated_bytes: 0,
            leak_status: LeakStatus::Ok,
            leak_reason: None,
        };
        assert_eq!(summary.client_id_hex(), "0x02400000");
        assert_eq!(summary.display_name(), "display-inspector [self] [Flatpak]");
    }
}
