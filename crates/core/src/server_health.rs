//! Server health and 29-bit X11 `MaxClients` / XID pool limit monitor (Task 012).
//!
//! X11 protocol invariant: resource identifiers (XIDs) are **29 bits wide**
//! (`0x1FFF_FFFF`; the top 3 bits `29..=31` are always `0`).
//! - `max_xids_per_client = 1u64 << resource_id_mask.count_ones()` (equals `mask + 1` for
//!   contiguous low-bit masks, and stays exact for arbitrary bit masks).
//! - `total_client_slots = (1u64 << 29) / max_xids_per_client` (e.g. 64, 128, 256, 512, 1024, 2048).
//! - `usable_client_slots = total_client_slots.saturating_sub(1)` because slot `0` is reserved by
//!   the X server itself.

use std::collections::BTreeMap;

use crate::leak::format_bytes_compact;
use crate::model::{
    format_client_id, ClientListSnapshot, DisplayServerInfo, LeakStatus, ResourceKind,
};

/// Total bit width of an X11 resource identifier (XID).
pub const XID_BITS: u32 = 29;
/// Total addressable values in the 29-bit X11 XID space (`536_870_912`).
pub const XID_SPACE_SIZE: u64 = 1u64 << XID_BITS;
/// Client slot utilization (`%`) triggering [`ServerHealthLevel::Warning`].
pub const SLOT_WARNING_PCT: f64 = 70.0;
/// Client slot utilization (`%`) triggering [`ServerHealthLevel::Critical`].
pub const SLOT_CRITICAL_PCT: f64 = 90.0;
/// Individual client XID pool usage (`%`) triggering [`ServerHealthLevel::Warning`].
pub const CLIENT_XID_WARNING_PCT: f64 = 5.0;
/// Individual client XID pool usage (`%`) triggering [`ServerHealthLevel::Critical`].
pub const CLIENT_XID_CRITICAL_PCT: f64 = 50.0;
/// Minimum WM/compositor `Pixmap`+`Picture` object growth before flagging proxy growth.
pub const WM_PROXY_DELTA_OBJECTS_THRESHOLD: u64 = 5;
/// Minimum WM/compositor `Pixmap`+`Picture` byte growth before flagging proxy growth (`1 MiB`).
pub const WM_PROXY_DELTA_BYTES_THRESHOLD: u64 = 1024 * 1024;
/// Number of top resource consumers captured in [`ServerHealthSnapshot`].
pub const TOP_CONSUMERS_LIMIT: usize = 5;

/// Known Linux X11 window manager and compositor process names.
const KNOWN_WM_NAMES: &[&str] = &[
    "fly-wm",
    "mutter",
    "gnome-shell",
    "kwin_x11",
    "kwin_wayland",
    "kwin",
    "xfwm4",
    "marco",
    "picom",
    "compton",
    "openbox",
    "i3",
    "bspwm",
    "sway",
    "compiz",
    "metacity",
    "fluxbox",
    "icewm",
];

/// Derived 29-bit X11 client slot and per-client XID pool geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XidSpaceInfo {
    pub resource_id_base: u32,
    pub resource_id_mask: u32,
    /// `0` when `resource_id_mask` is invalid (`0`).
    pub max_xids_per_client: u64,
    /// Total slots in the 29-bit space (including slot `0` reserved by the X server).
    pub total_client_slots: u64,
    /// Usable slots available to normal clients (`total_client_slots - 1`).
    pub usable_client_slots: u64,
    /// `true` when `resource_id_mask` defines a valid non-zero slot layout.
    pub is_valid: bool,
}

impl XidSpaceInfo {
    /// Computes the exact 29-bit XID space geometry from `Setup` reply fields.
    ///
    /// Guards against zero or oversized masks without panicking or dividing by zero.
    #[must_use]
    pub const fn from_base_and_mask(resource_id_base: u32, resource_id_mask: u32) -> Self {
        if resource_id_mask == 0 {
            return Self {
                resource_id_base,
                resource_id_mask,
                max_xids_per_client: 0,
                total_client_slots: 0,
                usable_client_slots: 0,
                is_valid: false,
            };
        }
        let mask_bits = resource_id_mask.count_ones();
        // Guard against masks >= 29 bits which cannot yield even 1 full client slot.
        if mask_bits >= XID_BITS {
            let max_xids = if mask_bits < 64 { 1u64 << mask_bits } else { 0 };
            return Self {
                resource_id_base,
                resource_id_mask,
                max_xids_per_client: max_xids,
                total_client_slots: 0,
                usable_client_slots: 0,
                is_valid: false,
            };
        }
        let max_xids_per_client = 1u64 << mask_bits;
        let total_client_slots = XID_SPACE_SIZE / max_xids_per_client;
        let usable_client_slots = total_client_slots.saturating_sub(1);
        Self {
            resource_id_base,
            resource_id_mask,
            max_xids_per_client,
            total_client_slots,
            usable_client_slots,
            is_valid: usable_client_slots > 0,
        }
    }

    /// Computes [`XidSpaceInfo`] from a [`DisplayServerInfo`] snapshot.
    #[must_use]
    pub const fn from_server_info(info: &DisplayServerInfo) -> Self {
        Self::from_base_and_mask(info.resource_id_base, info.resource_id_mask)
    }

    /// Computes percentage (`0.0..=100.0`) of a single client's XID pool consumed.
    #[must_use]
    pub fn client_pool_pct(&self, total_objects: u64) -> Option<f64> {
        if !self.is_valid || self.max_xids_per_client == 0 {
            return None;
        }
        let pct = (total_objects as f64 / self.max_xids_per_client as f64) * 100.0;
        Some(pct.clamp(0.0, 100.0))
    }

    /// Formats raw fields for debug panels and `.txt` exports.
    #[must_use]
    pub fn format_debug_line(&self) -> String {
        format!(
            "resource_id_base={} resource_id_mask=0x{:08x} max_xids_per_client={} total_client_slots={} usable_client_slots={}",
            format_client_id(self.resource_id_base),
            self.resource_id_mask,
            self.max_xids_per_client,
            self.total_client_slots,
            self.usable_client_slots
        )
    }
}

/// Overall health verdict for the Xorg / XWayland server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ServerHealthLevel {
    #[default]
    Healthy,
    Warning,
    Critical,
}

impl ServerHealthLevel {
    /// Canonical short label for badges and CLI summaries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "HEALTHY",
            Self::Warning => "WARNING",
            Self::Critical => "CRITICAL",
        }
    }
}

/// One entry in the TOP-5 consumers lists.
#[derive(Debug, Clone, PartialEq)]
pub struct TopConsumerEntry {
    pub client_id: u32,
    pub app_name: String,
    pub is_self: bool,
    pub pid: Option<u32>,
    pub total_objects: u64,
    pub total_bytes: u64,
    pub xid_pool_pct: Option<f64>,
    pub leak_status: LeakStatus,
}

/// Snapshot of a window manager / compositor's proxy resources (`Pixmap` + `Picture`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WmProxyCounts {
    pub objects: u64,
    pub bytes: u64,
}

/// Warning emitted when a WM/compositor's `Pixmap`/`Picture` count grows abnormally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WmProxyWarning {
    pub client_id: u32,
    pub app_name: String,
    pub delta_objects: i64,
    pub delta_bytes: i64,
    pub current_objects: u64,
    pub current_bytes: u64,
}

/// Aggregated server-wide health metrics derived from a [`ClientListSnapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct ServerHealthSnapshot {
    pub xid_space: XidSpaceInfo,
    pub active_clients: usize,
    pub self_clients: usize,
    pub orphaned_clients: usize,
    pub client_slot_utilization_pct: Option<f64>,
    pub total_objects: u64,
    pub total_pixmap_bytes: u64,
    pub total_estimated_bytes: u64,
    pub top_by_objects: Vec<TopConsumerEntry>,
    pub top_by_memory: Vec<TopConsumerEntry>,
    pub max_client_xid_pressure_pct: Option<f64>,
    pub max_client_xid_pressure_name: Option<String>,
    pub wm_proxy_warnings: Vec<WmProxyWarning>,
    pub level: ServerHealthLevel,
    pub reasons: Vec<String>,
}

impl ServerHealthSnapshot {
    /// Formats the compact single-line summary used in CLI/GUI headers.
    #[must_use]
    pub fn format_compact_header(&self) -> String {
        let slots_part = if self.xid_space.is_valid {
            let pct = self.client_slot_utilization_pct.unwrap_or(0.0);
            format!(
                "{} / {} ({pct:.1}%)",
                self.active_clients, self.xid_space.usable_client_slots
            )
        } else {
            format!("{} / ?", self.active_clients)
        };
        format!(
            "Clients: {slots_part} [self: {}, orphans: {}] | Objects: {} | Server Mem: {}",
            self.self_clients,
            self.orphaned_clients,
            format_number_spaced(self.total_objects),
            format_bytes_compact(self.total_estimated_bytes),
        )
    }

    /// Formats raw XID space fields for debug panels and exports.
    #[must_use]
    pub fn format_debug_line(&self) -> String {
        self.xid_space.format_debug_line()
    }
}

/// Returns `true` when `app_name` matches a known X11 window manager or compositor.
#[must_use]
pub fn is_window_manager_name(app_name: &str) -> bool {
    let lower = app_name.trim().to_ascii_lowercase();
    let basename = lower.rsplit('/').next().unwrap_or(lower.as_str());
    KNOWN_WM_NAMES
        .iter()
        .any(|wm| basename == *wm || basename.starts_with(wm))
}

/// Extracts current `Pixmap`+`Picture` counts for each detected WM/compositor client.
#[must_use]
pub fn extract_wm_proxy_counts(snapshot: &ClientListSnapshot) -> BTreeMap<u32, WmProxyCounts> {
    let mut out = BTreeMap::new();
    for client in &snapshot.clients {
        if !is_window_manager_name(&client.app_name) {
            continue;
        }
        let mut counts = WmProxyCounts::default();
        if let Some(detail) = snapshot.details_by_client.get(&client.client_id) {
            for row in &detail.resources {
                if matches!(row.kind, ResourceKind::Pixmap | ResourceKind::Picture) {
                    counts.objects = counts.objects.saturating_add(row.count);
                    counts.bytes = counts.bytes.saturating_add(row.bytes.unwrap_or(0));
                }
            }
        } else {
            counts.bytes = client.pixmap_bytes;
        }
        out.insert(client.client_id, counts);
    }
    out
}

/// Computes a client's XID pool usage percentage from its object count and server mask.
#[must_use]
pub fn client_xid_pool_pct(total_objects: u64, resource_id_mask: u32) -> Option<f64> {
    XidSpaceInfo::from_base_and_mask(0, resource_id_mask).client_pool_pct(total_objects)
}

/// Formats an unsigned integer with space thousands separators (e.g. `12450` -> `"12 450"`).
#[must_use]
pub fn format_number_spaced(value: u64) -> String {
    let raw = value.to_string();
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx) % 3 == 0 {
            out.push(' ');
        }
        out.push(b as char);
    }
    out
}

/// Computes server-wide health metrics, TOP-5 consumers, XID pool pressure, and WM proxy warnings.
#[must_use]
pub fn compute_server_health(
    snapshot: &ClientListSnapshot,
    previous_wm_counts: Option<&BTreeMap<u32, WmProxyCounts>>,
) -> ServerHealthSnapshot {
    let xid_space = XidSpaceInfo::from_server_info(&snapshot.server);
    let active_clients = snapshot.clients.len();
    let mut self_clients = 0usize;
    let mut orphaned_clients = 0usize;
    let mut total_objects = 0u64;
    let mut total_pixmap_bytes = 0u64;
    let mut total_estimated_bytes = 0u64;

    let mut max_pressure: Option<(f64, String)> = None;
    let mut consumers = Vec::with_capacity(active_clients);

    for client in &snapshot.clients {
        if client.is_self {
            self_clients += 1;
        }
        if client.leak_status == LeakStatus::OrphanedLeak
            || client.process_status.is_orphaned_or_retained()
        {
            orphaned_clients += 1;
        }
        total_objects = total_objects.saturating_add(client.total_objects);
        total_pixmap_bytes = total_pixmap_bytes.saturating_add(client.pixmap_bytes);
        total_estimated_bytes = total_estimated_bytes.saturating_add(client.total_estimated_bytes);

        let pool_pct = xid_space.client_pool_pct(client.total_objects);
        if let Some(pct) = pool_pct {
            if max_pressure
                .as_ref()
                .is_none_or(|(best_pct, _)| pct > *best_pct)
            {
                max_pressure = Some((pct, client.app_name.clone()));
            }
        }

        consumers.push(TopConsumerEntry {
            client_id: client.client_id,
            app_name: client.app_name.clone(),
            is_self: client.is_self,
            pid: client.pid,
            total_objects: client.total_objects,
            total_bytes: client.total_estimated_bytes,
            xid_pool_pct: pool_pct,
            leak_status: client.leak_status,
        });
    }

    let mut top_by_objects = consumers.clone();
    top_by_objects.sort_by(|a, b| {
        b.total_objects
            .cmp(&a.total_objects)
            .then_with(|| a.client_id.cmp(&b.client_id))
    });
    top_by_objects.truncate(TOP_CONSUMERS_LIMIT);

    let mut top_by_memory = consumers;
    top_by_memory.sort_by(|a, b| {
        b.total_bytes
            .cmp(&a.total_bytes)
            .then_with(|| a.client_id.cmp(&b.client_id))
    });
    top_by_memory.truncate(TOP_CONSUMERS_LIMIT);

    let client_slot_utilization_pct = if xid_space.is_valid {
        let pct = (active_clients as f64 / xid_space.usable_client_slots as f64) * 100.0;
        Some(pct.clamp(0.0, 100.0))
    } else {
        None
    };

    let mut wm_proxy_warnings = Vec::new();
    if let Some(prev_map) = previous_wm_counts {
        let cur_map = extract_wm_proxy_counts(snapshot);
        for (client_id, cur) in cur_map {
            if let Some(prev) = prev_map.get(&client_id) {
                let d_obj = cur.objects.saturating_sub(prev.objects);
                let d_bytes = cur.bytes.saturating_sub(prev.bytes);
                if d_obj >= WM_PROXY_DELTA_OBJECTS_THRESHOLD
                    || d_bytes >= WM_PROXY_DELTA_BYTES_THRESHOLD
                {
                    let app_name = snapshot
                        .clients
                        .iter()
                        .find(|c| c.client_id == client_id)
                        .map(|c| c.app_name.clone())
                        .unwrap_or_else(|| format_client_id(client_id));
                    wm_proxy_warnings.push(WmProxyWarning {
                        client_id,
                        app_name,
                        delta_objects: i64::try_from(d_obj).unwrap_or(i64::MAX),
                        delta_bytes: i64::try_from(d_bytes).unwrap_or(i64::MAX),
                        current_objects: cur.objects,
                        current_bytes: cur.bytes,
                    });
                }
            }
        }
    }

    let mut level = ServerHealthLevel::Healthy;
    let mut reasons = Vec::new();

    if orphaned_clients > 0 {
        level = ServerHealthLevel::Critical;
        reasons.push(format!(
            "{orphaned_clients} orphaned client slot(s) consuming MaxClients"
        ));
    }

    if let Some(pct) = client_slot_utilization_pct {
        if pct >= SLOT_CRITICAL_PCT {
            level = ServerHealthLevel::Critical;
            reasons.push(format!(
                "Client slots critical: {pct:.1}% ({active_clients}/{})",
                xid_space.usable_client_slots
            ));
        } else if pct >= SLOT_WARNING_PCT {
            if level < ServerHealthLevel::Warning {
                level = ServerHealthLevel::Warning;
            }
            reasons.push(format!(
                "Client slots elevated: {pct:.1}% ({active_clients}/{})",
                xid_space.usable_client_slots
            ));
        }
    }

    if let Some((pct, ref name)) = max_pressure {
        if pct >= CLIENT_XID_CRITICAL_PCT {
            level = ServerHealthLevel::Critical;
            reasons.push(format!(
                "Client '{name}' XID pool critical: {pct:.1}% used (BadIDChoice risk)"
            ));
        } else if pct >= CLIENT_XID_WARNING_PCT {
            if level < ServerHealthLevel::Warning {
                level = ServerHealthLevel::Warning;
            }
            reasons.push(format!("Client '{name}' XID pool elevated: {pct:.1}% used"));
        }
    }

    if !wm_proxy_warnings.is_empty() {
        if level < ServerHealthLevel::Warning {
            level = ServerHealthLevel::Warning;
        }
        for w in &wm_proxy_warnings {
            reasons.push(format!(
                "WM/compositor '{}' proxy growth: +{} Pixmap/Picture (+{})",
                w.app_name,
                w.delta_objects,
                format_bytes_compact(u64::try_from(w.delta_bytes).unwrap_or(0))
            ));
        }
    }

    ServerHealthSnapshot {
        xid_space,
        active_clients,
        self_clients,
        orphaned_clients,
        client_slot_utilization_pct,
        total_objects,
        total_pixmap_bytes,
        total_estimated_bytes,
        top_by_objects,
        top_by_memory,
        max_client_xid_pressure_pct: max_pressure.as_ref().map(|(p, _)| *p),
        max_client_xid_pressure_name: max_pressure.map(|(_, n)| n),
        wm_proxy_warnings,
        level,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AppDetailedSnapshot, AppResourceSummary, ContainerKind, DisplayServerKind,
        ExtensionCapabilities, PidSource, ProcessStatus, ResourceBreakdownRow,
    };

    fn make_server(mask: u32) -> DisplayServerInfo {
        DisplayServerInfo {
            kind: DisplayServerKind::Xorg,
            display: Some(":0".to_owned()),
            wayland_display: None,
            xdg_session_type: Some("x11".to_owned()),
            xdg_current_desktop: Some("Fly".to_owned()),
            xwayland_on_demand_idle: false,
            vendor: "The X.Org Foundation".to_owned(),
            release_number: 12_014_000,
            protocol_version: (11, 0),
            resource_id_base: 0x0040_0000,
            resource_id_mask: mask,
            extensions: ExtensionCapabilities::default(),
            monitor_summary: None,
            timestamp: "2026-12-27 00:00:00".to_owned(),
            poll_duration_ms: 12,
            warnings: Vec::new(),
        }
    }

    fn make_client(
        client_id: u32,
        name: &str,
        objects: u64,
        bytes: u64,
        status: ProcessStatus,
        leak: LeakStatus,
    ) -> AppResourceSummary {
        AppResourceSummary {
            app_name: name.to_owned(),
            is_self: false,
            container: ContainerKind::Native,
            protocol: crate::gpu_wayland::ClientProtocol::X11,
            client_id,
            client_mask: 0x001f_ffff,
            pid: Some(100 + client_id),
            process_identity: None,
            process_status: status,
            total_objects: objects,
            pixmap_bytes: bytes,
            other_resource_bytes: 0,
            total_estimated_bytes: bytes,
            leak_status: leak,
            leak_reason: None,
        }
    }

    #[test]
    fn xid_space_matches_all_standard_xorg_maxclients_masks() {
        let cases = [
            (0x007f_ffff_u32, 8_388_608_u64, 64_u64, 63_u64),
            (0x003f_ffff_u32, 4_194_304_u64, 128_u64, 127_u64),
            (0x001f_ffff_u32, 2_097_152_u64, 256_u64, 255_u64),
            (0x000f_ffff_u32, 1_048_576_u64, 512_u64, 511_u64),
            (0x0007_ffff_u32, 524_288_u64, 1024_u64, 1023_u64),
            (0x0003_ffff_u32, 262_144_u64, 2048_u64, 2047_u64),
        ];

        for (mask, expected_xids, expected_total, expected_usable) in cases {
            let info = XidSpaceInfo::from_base_and_mask(0x0040_0000, mask);
            assert!(info.is_valid, "mask 0x{mask:08x} must be valid");
            assert_eq!(info.max_xids_per_client, expected_xids);
            assert_eq!(info.total_client_slots, expected_total);
            assert_eq!(info.usable_client_slots, expected_usable);
        }
    }

    #[test]
    fn xid_space_handles_zero_arbitrary_and_oversized_masks_safely() {
        let zero = XidSpaceInfo::from_base_and_mask(0, 0);
        assert!(!zero.is_valid);
        assert_eq!(zero.max_xids_per_client, 0);
        assert_eq!(zero.total_client_slots, 0);
        assert_eq!(zero.usable_client_slots, 0);
        assert_eq!(zero.client_pool_pct(100), None);

        // Non-contiguous mask with 4 bits set -> 16 XIDs per client -> 2^25 slots.
        let non_contig = XidSpaceInfo::from_base_and_mask(0, 0b1010_1010);
        assert!(non_contig.is_valid);
        assert_eq!(non_contig.max_xids_per_client, 16);
        assert_eq!(non_contig.total_client_slots, XID_SPACE_SIZE / 16);
        assert_eq!(non_contig.usable_client_slots, (XID_SPACE_SIZE / 16) - 1);

        // Oversized mask (>= 29 bits) never panics or yields invalid negative slot counts.
        let huge = XidSpaceInfo::from_base_and_mask(0, 0xFFFF_FFFF);
        assert!(!huge.is_valid);
        assert_eq!(huge.total_client_slots, 0);
        assert_eq!(huge.usable_client_slots, 0);
    }

    #[test]
    fn health_levels_top5_and_client_xid_pressure_are_accurate() {
        // 63 usable slots with mask 0x007fffff.
        let mut clients = Vec::new();
        for i in 1..=10u32 {
            clients.push(make_client(
                i,
                &format!("app-{i}"),
                u64::from(i) * 100,
                u64::from(11 - i) * 1024 * 1024,
                ProcessStatus::Running,
                LeakStatus::Ok,
            ));
        }
        clients[0].is_self = true;

        let snap = ClientListSnapshot {
            server: make_server(0x007f_ffff),
            clients,
            details_by_client: BTreeMap::new(),
        };
        let health = compute_server_health(&snap, None);
        assert_eq!(health.level, ServerHealthLevel::Healthy);
        assert_eq!(health.active_clients, 10);
        assert_eq!(health.self_clients, 1);
        assert_eq!(health.orphaned_clients, 0);
        assert_eq!(health.top_by_objects.len(), 5);
        assert_eq!(health.top_by_objects[0].app_name, "app-10");
        assert_eq!(health.top_by_memory.len(), 5);
        assert_eq!(health.top_by_memory[0].app_name, "app-1");
        assert_eq!(health.total_objects, 5_500);

        // Warning at 70% slots (45 / 63 = 71.4%).
        let warn_clients: Vec<_> = (1..=45u32)
            .map(|i| make_client(i, "c", 1, 0, ProcessStatus::Running, LeakStatus::Ok))
            .collect();
        let warn_snap = ClientListSnapshot {
            server: make_server(0x007f_ffff),
            clients: warn_clients,
            details_by_client: BTreeMap::new(),
        };
        assert_eq!(
            compute_server_health(&warn_snap, None).level,
            ServerHealthLevel::Warning
        );

        // Critical at >= 90% slots (57 / 63 = 90.47%).
        let crit_clients: Vec<_> = (1..=57u32)
            .map(|i| make_client(i, "c", 1, 0, ProcessStatus::Running, LeakStatus::Ok))
            .collect();
        let crit_snap = ClientListSnapshot {
            server: make_server(0x007f_ffff),
            clients: crit_clients,
            details_by_client: BTreeMap::new(),
        };
        assert_eq!(
            compute_server_health(&crit_snap, None).level,
            ServerHealthLevel::Critical
        );

        // Critical whenever an orphaned leak exists.
        let orphan_snap = ClientListSnapshot {
            server: make_server(0x001f_ffff),
            clients: vec![make_client(
                1,
                "dead-app",
                10,
                1024,
                ProcessStatus::ExitedOrphaned,
                LeakStatus::OrphanedLeak,
            )],
            details_by_client: BTreeMap::new(),
        };
        assert_eq!(
            compute_server_health(&orphan_snap, None).level,
            ServerHealthLevel::Critical
        );

        // Warning when a single client uses >= 5% of its XID pool.
        let pool_warn_snap = ClientListSnapshot {
            server: make_server(0x0003_ffff), // 262_144 XIDs per client
            clients: vec![make_client(
                1,
                "leaky",
                20_000, // ~7.6%
                1024,
                ProcessStatus::Running,
                LeakStatus::Ok,
            )],
            details_by_client: BTreeMap::new(),
        };
        let pool_health = compute_server_health(&pool_warn_snap, None);
        assert_eq!(pool_health.level, ServerHealthLevel::Warning);
        let pct = pool_health.max_client_xid_pressure_pct.unwrap_or(0.0);
        assert!(pct > 7.5 && pct < 7.8, "unexpected pool pct: {pct}");
    }

    #[test]
    fn wm_proxy_growth_triggers_warning() {
        let wm = make_client(
            42,
            "fly-wm",
            100,
            2 * 1024 * 1024,
            ProcessStatus::Running,
            LeakStatus::Ok,
        );
        let mut details = BTreeMap::new();
        details.insert(
            42,
            AppDetailedSnapshot {
                summary: wm.clone(),
                timestamp: "2026-12-27 00:00:01".to_owned(),
                ppid: Some(1),
                uid: Some(1000),
                user_name: None,
                exe_path: None,
                cmdline: None,
                proc_state_char: Some('S'),
                vm_rss_bytes: None,
                windows: Vec::new(),
                resources: vec![
                    ResourceBreakdownRow {
                        kind: ResourceKind::Pixmap,
                        count: 25,
                        bytes: Some(2 * 1024 * 1024),
                        delta_count: 0,
                        delta_bytes: None,
                    },
                    ResourceBreakdownRow {
                        kind: ResourceKind::Picture,
                        count: 10,
                        bytes: Some(0),
                        delta_count: 0,
                        delta_bytes: None,
                    },
                ],
                leak_explanations: Vec::new(),
                pid_source: PidSource::XResLocalClientPid,
                open_x11_sockets: Vec::new(),
                debug_notes: Vec::new(),
                trace_summary: None,
                gpu_metrics: None,
            },
        );
        let snap = ClientListSnapshot {
            server: make_server(0x001f_ffff),
            clients: vec![wm],
            details_by_client: details,
        };
        let mut prev = BTreeMap::new();
        prev.insert(
            42,
            WmProxyCounts {
                objects: 20,
                bytes: 512 * 1024,
            },
        );

        let health = compute_server_health(&snap, Some(&prev));
        assert_eq!(health.level, ServerHealthLevel::Warning);
        assert_eq!(health.wm_proxy_warnings.len(), 1);
        assert_eq!(health.wm_proxy_warnings[0].delta_objects, 15);
    }

    #[test]
    fn format_number_spaced_and_compact_header_work() {
        assert_eq!(format_number_spaced(0), "0");
        assert_eq!(format_number_spaced(999), "999");
        assert_eq!(format_number_spaced(12_450), "12 450");
        assert_eq!(format_number_spaced(2_097_152), "2 097 152");

        let snap = ClientListSnapshot {
            server: make_server(0x001f_ffff),
            clients: vec![make_client(
                1,
                "xterm",
                12_450,
                318 * 1024 * 1024,
                ProcessStatus::Running,
                LeakStatus::Ok,
            )],
            details_by_client: BTreeMap::new(),
        };
        let health = compute_server_health(&snap, None);
        let header = health.format_compact_header();
        assert!(header.contains("Clients: 1 / 255"), "got: {header}");
        assert!(header.contains("Objects: 12 450"), "got: {header}");
        assert!(header.contains("Server Mem:"), "got: {header}");
    }
}
