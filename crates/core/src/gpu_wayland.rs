//! Pure-Rust Linux GPU (`DRM` / `GEM` / `DMA-BUF`) and native Wayland client inspector.
//!
//! Reads `/proc/<pid>/fd`, `/proc/<pid>/fdinfo/<fd>`, and `/proc/net/unix` without requiring
//! `root`, `libdrm`, or `libwayland-client` (ADR-002, ADR-008):
//! - Handles `EACCES` / `ENOENT` gracefully (Astra Linux PARSEC / `hidepid=2`, Snap AppArmor).
//! - Parses Linux DRM `fdinfo` memory keys across `i915`, `xe`, `amdgpu`, `nouveau`, `virtio_gpu`,
//!   `vmwgfx`, `v3d`, and `panfrost`, degrading cleanly on older kernels (Debian 10 / Astra 1.7).
//! - Deduplicates `anon_inode:dmabuf` buffers by `inode` and tracks how many are shared with the
//!   compositor / Xorg so memory is never double-counted.
//! - Discovers native Wayland clients by matching process socket inodes against
//!   `/run/user/$UID/wayland-*` entries in `/proc/net/unix`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::model::{
    AppDetailedSnapshot, AppResourceSummary, ContainerKind, LeakStatus, PidSource, ProcessIdentity,
    ProcessStatus, ResourceBreakdownRow, ResourceKind,
};
use crate::procfs::{
    detect_container, map_proc_state, parse_proc_cmdline, parse_proc_stat, parse_proc_status,
    resolve_app_name,
};
use crate::system_info::redact_sensitive_cmdline;

/// High-bit flag marking synthetic client IDs assigned to native Wayland clients.
///
/// X11 client XID bases use the upper bits of a 29-bit space (`0x0000_0000..=0x1FFF_FFFF`),
/// so bit 31 (`0x8000_0000`) is guaranteed never to collide with any X11 client slot.
pub const SYNTHETIC_WAYLAND_CLIENT_BIT: u32 = 0x8000_0000;

/// Maximum FD entries inspected per process to keep polling bounded on extreme processes.
pub const MAX_FDS_PER_PROCESS: usize = 8_192;

/// Display server protocol used by a client entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ClientProtocol {
    #[default]
    X11,
    XWayland,
    Wayland,
}

impl ClientProtocol {
    /// Short canonical protocol label without brackets.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X11 => "X11",
            Self::XWayland => "XWayland",
            Self::Wayland => "Wayland",
        }
    }

    /// Bracketed badge label (`[X11]`, `[XWayland]`, `[Wayland]`).
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::X11 => "[X11]",
            Self::XWayland => "[XWayland]",
            Self::Wayland => "[Wayland]",
        }
    }
}

impl std::fmt::Display for ClientProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Access outcome when inspecting `/proc/<pid>/fd` and `fdinfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GpuAccessStatus {
    /// All inspected descriptors were readable.
    Full,
    /// Some descriptors returned `EACCES`/`ENOENT` while others succeeded.
    Partial,
    /// `/proc/<pid>/fd` could not be opened due to permissions (PARSEC / `hidepid=2` / AppArmor).
    AccessRestricted,
    /// Process exited or no GPU/Wayland descriptors were found.
    #[default]
    NotAvailable,
}

impl GpuAccessStatus {
    /// Human-readable status label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "OK",
            Self::Partial => "Partial",
            Self::AccessRestricted => "AccessRestricted",
            Self::NotAvailable => "N/A",
        }
    }
}

/// Parsed Linux DRM `fdinfo` record for a single open `/dev/dri/renderD*` or `card*` FD.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DrmFdInfo {
    pub driver: String,
    pub client_id: Option<u64>,
    pub vram_bytes: u64,
    pub gtt_bytes: u64,
    pub system_bytes: u64,
    pub shared_bytes: u64,
    pub resident_bytes: u64,
    pub purgeable_bytes: u64,
    /// `false` on older kernels (e.g. Debian 10 / Astra 1.7) lacking `drm-memory-*` / `drm-total-*`.
    pub has_memory_stats: bool,
}

/// Parsed metadata for a single `anon_inode:dmabuf` (or `/dmabuf*`) file descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DmaBufInfo {
    pub inode: u64,
    pub size_bytes: u64,
    pub exp_name: Option<String>,
}

/// Compact per-client GPU / DRM / DMA-BUF / Wayland metrics stored in snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GpuWaylandMetrics {
    pub access_status: GpuAccessStatus,
    pub drm_fd_count: u32,
    pub drm_driver: Option<Arc<str>>,
    pub drm_client_id: Option<u64>,
    pub drm_vram_bytes: u64,
    pub drm_gtt_bytes: u64,
    pub drm_system_bytes: u64,
    pub drm_shared_bytes: u64,
    pub drm_resident_bytes: u64,
    pub drm_purgeable_bytes: u64,
    pub has_drm_memory_stats: bool,
    pub dmabuf_fd_count: u32,
    pub unique_dmabuf_count: u32,
    pub unique_dmabuf_bytes: u64,
    pub shared_with_compositor_count: u32,
    pub wayland_socket_count: u32,
}

impl GpuWaylandMetrics {
    /// Returns `true` when any DRM, DMA-BUF, Wayland socket, or restriction status is present.
    #[must_use]
    pub const fn has_any_data(&self) -> bool {
        self.drm_fd_count > 0
            || self.dmabuf_fd_count > 0
            || self.wayland_socket_count > 0
            || matches!(self.access_status, GpuAccessStatus::AccessRestricted)
    }

    /// Combined DRM memory estimate (`VRAM + GTT + System`).
    #[must_use]
    pub const fn total_drm_memory_bytes(&self) -> u64 {
        self.drm_vram_bytes
            .saturating_add(self.drm_gtt_bytes)
            .saturating_add(self.drm_system_bytes)
    }
}

/// Entry parsed from `/proc/net/unix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnixSocketEntry {
    pub inode: u64,
    pub state: u32,
    pub socket_type: u32,
    pub path: Option<String>,
}

/// Native Wayland client discovered via `/proc/<pid>/fd` + `/proc/net/unix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeWaylandClient {
    pub pid: u32,
    pub starttime_ticks: u64,
    pub app_name: String,
    pub container: ContainerKind,
    pub process_status: ProcessStatus,
    pub proc_state_char: Option<char>,
    pub ppid: Option<u32>,
    pub uid: Option<u32>,
    pub user_name: Option<String>,
    pub exe_path: Option<PathBuf>,
    pub cmdline: Option<String>,
    pub vm_rss_bytes: Option<u64>,
    pub socket_paths: Vec<String>,
    pub gpu_metrics: GpuWaylandMetrics,
}

/// Builds a deterministic synthetic client ID for a native Wayland process PID.
#[must_use]
pub const fn build_native_wayland_client_id(pid: u32) -> u32 {
    SYNTHETIC_WAYLAND_CLIENT_BIT | (pid & 0x7FFF_FFFF)
}

/// Returns `true` when `client_id` refers to a synthetic native Wayland client entry.
#[must_use]
pub const fn is_synthetic_wayland_client_id(client_id: u32) -> bool {
    (client_id & SYNTHETIC_WAYLAND_CLIENT_BIT) != 0
}

/// Extracts the PID from a synthetic native Wayland client ID.
#[must_use]
pub const fn pid_from_synthetic_wayland_client_id(client_id: u32) -> Option<u32> {
    if is_synthetic_wayland_client_id(client_id) {
        Some(client_id & 0x7FFF_FFFF)
    } else {
        None
    }
}

/// Parses a Linux DRM `fdinfo` byte-size value with optional unit suffix (`B`, `KiB`, `MiB`, `GiB`).
#[must_use]
pub fn parse_drm_size_value(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split_whitespace();
    let num_str = parts.next()?;
    let number: u64 = num_str.parse().ok()?;
    let unit = parts.next().unwrap_or("B");
    let multiplier: u64 = match unit.to_ascii_lowercase().as_str() {
        "b" | "bytes" | "byte" => 1,
        "kib" | "k" => 1024,
        "mib" | "m" => 1024 * 1024,
        "gib" | "g" => 1024 * 1024 * 1024,
        "kb" => 1000,
        "mb" => 1000 * 1000,
        "gb" => 1000 * 1000 * 1000,
        _ => return None,
    };
    Some(number.saturating_mul(multiplier))
}

/// Parses a Linux DRM `/proc/<pid>/fdinfo/<fd>` file across common kernel drivers.
///
/// Returns `None` if the file does not look like a DRM `fdinfo` entry (no `drm-driver:` key).
#[must_use]
pub fn parse_drm_fdinfo(content: &str) -> Option<DrmFdInfo> {
    let mut info = DrmFdInfo::default();
    let mut saw_driver = false;
    let mut total_vram: Option<u64> = None;
    let mut total_gtt: Option<u64> = None;
    let mut total_system: Option<u64> = None;
    let mut mem_vram: Option<u64> = None;
    let mut mem_gtt: Option<u64> = None;
    let mut mem_system: Option<u64> = None;
    let mut resident_vram: Option<u64> = None;
    let mut resident_gtt: Option<u64> = None;
    let mut resident_system: Option<u64> = None;

    for line in content.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();

        match key {
            "drm-driver" => {
                if !val.is_empty() {
                    info.driver = val.to_owned();
                    saw_driver = true;
                }
            }
            "drm-client-id" => {
                info.client_id = val.parse().ok();
            }
            "drm-memory-vram" => {
                if let Some(bytes) = parse_drm_size_value(val) {
                    mem_vram = Some(bytes);
                    info.has_memory_stats = true;
                }
            }
            "drm-memory-gtt" => {
                if let Some(bytes) = parse_drm_size_value(val) {
                    mem_gtt = Some(bytes);
                    info.has_memory_stats = true;
                }
            }
            "drm-memory-system" | "drm-memory-cpu" => {
                if let Some(bytes) = parse_drm_size_value(val) {
                    mem_system = Some(mem_system.unwrap_or(0).saturating_add(bytes));
                    info.has_memory_stats = true;
                }
            }
            k if k.starts_with("drm-total-") => {
                if let Some(bytes) = parse_drm_size_value(val) {
                    info.has_memory_stats = true;
                    if k.contains("vram") || k.contains("local") {
                        total_vram = Some(total_vram.unwrap_or(0).saturating_add(bytes));
                    } else if k.contains("gtt") || k.contains("gds") || k.contains("gws") {
                        total_gtt = Some(total_gtt.unwrap_or(0).saturating_add(bytes));
                    } else if k.contains("system") || k.contains("shmem") || k.contains("smem") {
                        total_system = Some(total_system.unwrap_or(0).saturating_add(bytes));
                    }
                }
            }
            k if k.starts_with("drm-shared-") => {
                if let Some(bytes) = parse_drm_size_value(val) {
                    info.has_memory_stats = true;
                    info.shared_bytes = info.shared_bytes.saturating_add(bytes);
                }
            }
            k if k.starts_with("drm-resident-") => {
                if let Some(bytes) = parse_drm_size_value(val) {
                    info.has_memory_stats = true;
                    info.resident_bytes = info.resident_bytes.saturating_add(bytes);
                    if k.contains("vram") || k.contains("local") {
                        resident_vram = Some(resident_vram.unwrap_or(0).saturating_add(bytes));
                    } else if k.contains("gtt") {
                        resident_gtt = Some(resident_gtt.unwrap_or(0).saturating_add(bytes));
                    } else if k.contains("system") || k.contains("shmem") || k.contains("smem") {
                        resident_system = Some(resident_system.unwrap_or(0).saturating_add(bytes));
                    }
                }
            }
            k if k.starts_with("drm-purgeable-") => {
                if let Some(bytes) = parse_drm_size_value(val) {
                    info.has_memory_stats = true;
                    info.purgeable_bytes = info.purgeable_bytes.saturating_add(bytes);
                }
            }
            _ => {}
        }
    }

    if !saw_driver {
        return None;
    }

    // Prefer `drm-memory-*`, fall back to `drm-total-*`, then `drm-resident-*`.
    info.vram_bytes = mem_vram.or(total_vram).or(resident_vram).unwrap_or(0);
    info.gtt_bytes = mem_gtt.or(total_gtt).or(resident_gtt).unwrap_or(0);
    info.system_bytes = mem_system.or(total_system).or(resident_system).unwrap_or(0);

    Some(info)
}

/// Parses a `dmabuf` `/proc/<pid>/fdinfo/<fd>` entry using symlink metadata as fallback.
#[must_use]
pub fn parse_dmabuf_fdinfo(content: &str, fallback_inode: u64, fallback_size: u64) -> DmaBufInfo {
    let mut inode = fallback_inode;
    let mut size_bytes = fallback_size;
    let mut exp_name = None;

    for line in content.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "ino" => {
                if let Ok(parsed) = val.parse::<u64>() {
                    inode = parsed;
                }
            }
            "size" => {
                if let Some(parsed) = parse_drm_size_value(val) {
                    size_bytes = parsed;
                }
            }
            "exp_name" if !val.is_empty() => {
                exp_name = Some(val.to_owned());
            }
            _ => {}
        }
    }

    DmaBufInfo {
        inode,
        size_bytes,
        exp_name,
    }
}

/// Parses `/proc/net/unix` into structured socket entries.
#[must_use]
pub fn parse_proc_net_unix(content: &str) -> Vec<UnixSocketEntry> {
    let mut entries = Vec::new();
    for line in content.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        // Format: Num RefCount Protocol Flags Type St Inode [Path]
        if parts.len() < 7 {
            continue;
        }
        let Ok(socket_type) = u32::from_str_radix(parts[4], 16) else {
            continue;
        };
        let Ok(state) = u32::from_str_radix(parts[5], 16) else {
            continue;
        };
        let Ok(inode) = parts[6].parse::<u64>() else {
            continue;
        };
        let path = parts.get(7).map(|p| (*p).to_owned());
        entries.push(UnixSocketEntry {
            inode,
            state,
            socket_type,
            path,
        });
    }
    entries
}

/// Extracts the socket inode number from a `/proc/<pid>/fd/<fd>` symlink target (`socket:[12345]`).
#[must_use]
pub fn parse_socket_inode(target: &str) -> Option<u64> {
    let inner = target.strip_prefix("socket:[")?.strip_suffix(']')?;
    inner.parse().ok()
}

/// Returns `true` if a `/proc/<pid>/fd/<fd>` symlink target points to a DRM device node.
#[must_use]
pub fn is_drm_fd_target(target: &str) -> bool {
    target.starts_with("/dev/dri/renderD") || target.starts_with("/dev/dri/card")
}

/// Returns `true` if a `/proc/<pid>/fd/<fd>` symlink target points to a `DMA-BUF`.
#[must_use]
pub fn is_dmabuf_fd_target(target: &str) -> bool {
    target.contains("anon_inode:dmabuf") || target.starts_with("/dmabuf")
}

/// Discovers Wayland socket paths under `xdg_runtime_dir` (e.g. `/run/user/1000/wayland-0`).
#[must_use]
pub fn find_wayland_socket_paths(xdg_runtime_dir: Option<&Path>) -> Vec<PathBuf> {
    let owned_dir;
    let dir = match xdg_runtime_dir {
        Some(p) => p,
        None => match std::env::var_os("XDG_RUNTIME_DIR") {
            Some(v) if !v.is_empty() => {
                owned_dir = PathBuf::from(v);
                owned_dir.as_path()
            }
            _ => return Vec::new(),
        },
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with("wayland-") && !name.ends_with(".lock") {
            paths.push(path);
        }
    }
    paths.sort();
    paths
}

/// Returns all UNIX socket inodes in `proc_root/net/unix` connected to any of `socket_paths`.
#[must_use]
pub fn load_wayland_socket_inodes(
    proc_root: &Path,
    socket_paths: &[PathBuf],
) -> HashMap<u64, String> {
    let mut map = HashMap::new();
    if socket_paths.is_empty() {
        return map;
    }
    let path_strings: HashSet<String> = socket_paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let Ok(content) = fs::read_to_string(proc_root.join("net/unix")) else {
        return map;
    };
    for entry in parse_proc_net_unix(&content) {
        if let Some(ref sock_path) = entry.path {
            if path_strings.contains(sock_path) {
                map.insert(entry.inode, sock_path.clone());
            }
        }
    }
    map
}

/// Collects the set of `DMA-BUF` inodes currently held by compositor / Xorg PIDs.
#[must_use]
pub fn collect_compositor_dmabuf_inodes(proc_root: &Path, compositor_pids: &[u32]) -> HashSet<u64> {
    let mut inodes = HashSet::new();
    for &pid in compositor_pids {
        let fd_dir = proc_root.join(pid.to_string()).join("fd");
        let Ok(entries) = fs::read_dir(&fd_dir) else {
            continue;
        };
        for entry in entries.flatten().take(MAX_FDS_PER_PROCESS) {
            let Ok(target) = fs::read_link(entry.path()) else {
                continue;
            };
            let target_str = target.to_string_lossy();
            if !is_dmabuf_fd_target(&target_str) {
                continue;
            }
            let fallback_ino = entry.metadata().map(|m| m.ino()).unwrap_or(0);
            let fd_name = entry.file_name();
            let fdinfo_path = proc_root.join(pid.to_string()).join("fdinfo").join(fd_name);
            let info = fs::read_to_string(&fdinfo_path)
                .map(|c| parse_dmabuf_fdinfo(&c, fallback_ino, 0))
                .unwrap_or(DmaBufInfo {
                    inode: fallback_ino,
                    size_bytes: 0,
                    exp_name: None,
                });
            if info.inode != 0 {
                inodes.insert(info.inode);
            }
        }
    }
    inodes
}

/// Reads the Linux kernel release string (e.g. `"5.4.0-astra"` or `"6.8.0-45-generic"`).
#[must_use]
pub fn read_kernel_release(proc_root: &Path) -> Option<String> {
    fs::read_to_string(proc_root.join("sys/kernel/osrelease"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Collects DRM, deduplicated `DMA-BUF`, and Wayland socket metrics for a single process PID.
#[must_use]
pub fn collect_process_gpu_wayland_metrics(
    proc_root: &Path,
    pid: u32,
    compositor_dmabuf_inodes: &HashSet<u64>,
    wayland_inodes: &HashMap<u64, String>,
) -> (GpuWaylandMetrics, Vec<String>) {
    let mut metrics = GpuWaylandMetrics::default();
    let mut matched_wayland_paths = Vec::new();

    let fd_dir = proc_root.join(pid.to_string()).join("fd");
    let entries = match fs::read_dir(&fd_dir) {
        Ok(rd) => rd,
        Err(err) => {
            metrics.access_status = match err.kind() {
                ErrorKind::PermissionDenied => GpuAccessStatus::AccessRestricted,
                _ => GpuAccessStatus::NotAvailable,
            };
            return (metrics, matched_wayland_paths);
        }
    };

    let mut had_permission_error = false;
    let mut had_any_readable = false;
    let mut seen_dmabuf_inodes: HashMap<u64, u64> = HashMap::new();
    let mut shared_dmabuf_inodes: HashSet<u64> = HashSet::new();
    let mut synthetic_ino_counter: u64 = 1;

    for entry in entries.take(MAX_FDS_PER_PROCESS) {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                if err.kind() == ErrorKind::PermissionDenied {
                    had_permission_error = true;
                }
                continue;
            }
        };
        let target = match fs::read_link(entry.path()) {
            Ok(t) => t,
            Err(err) => {
                if err.kind() == ErrorKind::PermissionDenied {
                    had_permission_error = true;
                }
                continue;
            }
        };
        had_any_readable = true;
        let target_str = target.to_string_lossy();
        let fd_name = entry.file_name();
        let fdinfo_path = proc_root.join(pid.to_string()).join("fdinfo").join(fd_name);

        if let Some(inode) = parse_socket_inode(&target_str) {
            if let Some(sock_path) = wayland_inodes.get(&inode) {
                metrics.wayland_socket_count = metrics.wayland_socket_count.saturating_add(1);
                if !matched_wayland_paths.contains(sock_path) {
                    matched_wayland_paths.push(sock_path.clone());
                }
            }
        }

        if is_drm_fd_target(&target_str) {
            metrics.drm_fd_count = metrics.drm_fd_count.saturating_add(1);
            match fs::read_to_string(&fdinfo_path) {
                Ok(content) => {
                    if let Some(drm) = parse_drm_fdinfo(&content) {
                        if metrics.drm_driver.is_none() && !drm.driver.is_empty() {
                            metrics.drm_driver = Some(Arc::from(drm.driver.as_str()));
                        }
                        if metrics.drm_client_id.is_none() {
                            metrics.drm_client_id = drm.client_id;
                        }
                        metrics.drm_vram_bytes =
                            metrics.drm_vram_bytes.saturating_add(drm.vram_bytes);
                        metrics.drm_gtt_bytes = metrics.drm_gtt_bytes.saturating_add(drm.gtt_bytes);
                        metrics.drm_system_bytes =
                            metrics.drm_system_bytes.saturating_add(drm.system_bytes);
                        metrics.drm_shared_bytes =
                            metrics.drm_shared_bytes.saturating_add(drm.shared_bytes);
                        metrics.drm_resident_bytes = metrics
                            .drm_resident_bytes
                            .saturating_add(drm.resident_bytes);
                        metrics.drm_purgeable_bytes = metrics
                            .drm_purgeable_bytes
                            .saturating_add(drm.purgeable_bytes);
                        metrics.has_drm_memory_stats |= drm.has_memory_stats;
                    }
                }
                Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                    had_permission_error = true;
                }
                Err(_) => {}
            }
        } else if is_dmabuf_fd_target(&target_str) {
            metrics.dmabuf_fd_count = metrics.dmabuf_fd_count.saturating_add(1);
            let meta = fs::metadata(entry.path()).ok();
            let fallback_ino = meta.as_ref().map(|m| m.ino()).unwrap_or(0);
            let fallback_size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let info = match fs::read_to_string(&fdinfo_path) {
                Ok(content) => parse_dmabuf_fdinfo(&content, fallback_ino, fallback_size),
                Err(err) => {
                    if err.kind() == ErrorKind::PermissionDenied {
                        had_permission_error = true;
                    }
                    DmaBufInfo {
                        inode: fallback_ino,
                        size_bytes: fallback_size,
                        exp_name: None,
                    }
                }
            };
            let dedup_key = if info.inode != 0 {
                info.inode
            } else {
                let k = u64::MAX - synthetic_ino_counter;
                synthetic_ino_counter = synthetic_ino_counter.saturating_add(1);
                k
            };
            seen_dmabuf_inodes
                .entry(dedup_key)
                .and_modify(|sz| {
                    if info.size_bytes > *sz {
                        *sz = info.size_bytes;
                    }
                })
                .or_insert(info.size_bytes);
            if info.inode != 0 && compositor_dmabuf_inodes.contains(&info.inode) {
                shared_dmabuf_inodes.insert(info.inode);
            }
        }
    }

    metrics.unique_dmabuf_count = u32::try_from(seen_dmabuf_inodes.len()).unwrap_or(u32::MAX);
    metrics.unique_dmabuf_bytes = seen_dmabuf_inodes
        .values()
        .copied()
        .fold(0u64, u64::saturating_add);
    metrics.shared_with_compositor_count =
        u32::try_from(shared_dmabuf_inodes.len()).unwrap_or(u32::MAX);

    metrics.access_status = if had_permission_error && had_any_readable {
        GpuAccessStatus::Partial
    } else if had_permission_error {
        GpuAccessStatus::AccessRestricted
    } else if had_any_readable {
        GpuAccessStatus::Full
    } else {
        GpuAccessStatus::NotAvailable
    };

    matched_wayland_paths.sort();
    (metrics, matched_wayland_paths)
}

/// Discovers native Wayland clients by scanning `proc_root/<pid>/fd` against Wayland socket inodes.
#[must_use]
pub fn discover_native_wayland_clients(
    proc_root: &Path,
    wayland_socket_paths: &[PathBuf],
    exclude_pids: &HashSet<u32>,
    compositor_pids: &[u32],
) -> Vec<NativeWaylandClient> {
    let wayland_inodes = load_wayland_socket_inodes(proc_root, wayland_socket_paths);
    if wayland_inodes.is_empty() {
        return Vec::new();
    }
    let compositor_inodes = collect_compositor_dmabuf_inodes(proc_root, compositor_pids);
    let my_pid = std::process::id();

    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut clients = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == my_pid || exclude_pids.contains(&pid) {
            continue;
        }
        let (gpu_metrics, socket_paths) = collect_process_gpu_wayland_metrics(
            proc_root,
            pid,
            &compositor_inodes,
            &wayland_inodes,
        );
        if gpu_metrics.wayland_socket_count == 0 {
            continue;
        }
        let pid_dir = proc_root.join(pid.to_string());
        let Ok(stat_text) = fs::read_to_string(pid_dir.join("stat")) else {
            continue;
        };
        let Some(stat) = parse_proc_stat(&stat_text) else {
            continue;
        };
        let status_info = fs::read_to_string(pid_dir.join("status"))
            .ok()
            .map(|t| parse_proc_status(&t))
            .unwrap_or_default();
        let exe_path = fs::read_link(pid_dir.join("exe")).ok();
        let cmdline_bytes = fs::read(pid_dir.join("cmdline")).unwrap_or_default();
        let cmdline_args = parse_proc_cmdline(&cmdline_bytes).unwrap_or_default();
        let cmdline = if cmdline_args.is_empty() {
            None
        } else {
            Some(redact_sensitive_cmdline(&cmdline_args.join(" ")))
        };
        let cgroup_text = fs::read_to_string(pid_dir.join("cgroup")).ok();
        let container =
            detect_container(cgroup_text.as_deref(), exe_path.as_deref(), &cmdline_args);
        let process_status = map_proc_state(stat.state);
        let client_id = build_native_wayland_client_id(pid);
        let app_name = resolve_app_name(
            &[],
            Some(stat.comm.as_str()),
            exe_path.as_deref(),
            &cmdline_args,
            client_id,
            false,
        );
        clients.push(NativeWaylandClient {
            pid,
            starttime_ticks: stat.starttime_ticks,
            app_name,
            container,
            process_status,
            proc_state_char: Some(stat.state),
            ppid: Some(stat.ppid),
            uid: status_info.uid,
            user_name: None,
            exe_path,
            cmdline,
            vm_rss_bytes: status_info.vm_rss_bytes,
            socket_paths,
            gpu_metrics,
        });
    }
    clients.sort_by(|a, b| a.app_name.cmp(&b.app_name).then_with(|| a.pid.cmp(&b.pid)));
    clients
}

/// Converts a [`NativeWaylandClient`] into a full [`AppDetailedSnapshot`] for unified CLI/GUI display.
#[must_use]
pub fn build_wayland_detailed_snapshot(
    client: &NativeWaylandClient,
    timestamp: String,
    kernel_release: Option<&str>,
) -> AppDetailedSnapshot {
    let client_id = build_native_wayland_client_id(client.pid);
    let gpu = &client.gpu_metrics;
    let total_objects = u64::from(gpu.wayland_socket_count)
        + u64::from(gpu.drm_fd_count)
        + u64::from(gpu.dmabuf_fd_count);
    let total_estimated_bytes = gpu
        .total_drm_memory_bytes()
        .saturating_add(gpu.unique_dmabuf_bytes);

    let mut resources = Vec::new();
    if gpu.wayland_socket_count > 0 {
        resources.push(ResourceBreakdownRow {
            kind: ResourceKind::Other(Arc::from("WaylandSocket")),
            count: u64::from(gpu.wayland_socket_count),
            bytes: None,
            delta_count: 0,
            delta_bytes: None,
        });
    }
    if gpu.drm_fd_count > 0 {
        let drm_bytes = gpu
            .has_drm_memory_stats
            .then(|| gpu.total_drm_memory_bytes());
        resources.push(ResourceBreakdownRow {
            kind: ResourceKind::Other(Arc::from("DrmFd")),
            count: u64::from(gpu.drm_fd_count),
            bytes: drm_bytes,
            delta_count: 0,
            delta_bytes: None,
        });
    }
    if gpu.dmabuf_fd_count > 0 {
        resources.push(ResourceBreakdownRow {
            kind: ResourceKind::Other(Arc::from("DmaBuf")),
            count: u64::from(gpu.dmabuf_fd_count),
            bytes: Some(gpu.unique_dmabuf_bytes),
            delta_count: 0,
            delta_bytes: None,
        });
    }

    let mut debug_notes = vec![
        "Native Wayland client (no X11 XID slots); monitoring Wayland sockets, DRM/DMA-BUF metrics, and VmRSS via /proc.".to_owned(),
    ];
    if gpu.drm_fd_count > 0 && !gpu.has_drm_memory_stats {
        let kver = kernel_release.unwrap_or("unknown");
        debug_notes.push(format!(
            "Kernel DRM fdinfo memory stats: N/A on kernel {kver}"
        ));
    }
    if matches!(gpu.access_status, GpuAccessStatus::AccessRestricted) {
        debug_notes.push(
            "GPU/DRM fdinfo access restricted (EACCES: PARSEC, hidepid=2, or AppArmor).".to_owned(),
        );
    }

    let summary = AppResourceSummary {
        app_name: client.app_name.clone(),
        is_self: false,
        container: client.container,
        protocol: ClientProtocol::Wayland,
        client_id,
        client_mask: 0,
        pid: Some(client.pid),
        process_identity: Some(ProcessIdentity {
            pid: client.pid,
            starttime_ticks: client.starttime_ticks,
        }),
        process_status: client.process_status,
        total_objects,
        pixmap_bytes: gpu.unique_dmabuf_bytes,
        other_resource_bytes: gpu.total_drm_memory_bytes(),
        total_estimated_bytes,
        leak_status: LeakStatus::Ok,
        leak_reason: None,
    };

    AppDetailedSnapshot {
        summary,
        timestamp,
        ppid: client.ppid,
        uid: client.uid,
        user_name: client.user_name.clone(),
        exe_path: client.exe_path.clone(),
        cmdline: client.cmdline.clone(),
        proc_state_char: client.proc_state_char,
        vm_rss_bytes: client.vm_rss_bytes,
        windows: Vec::new(),
        resources,
        leak_explanations: Vec::new(),
        pid_source: PidSource::Unknown,
        open_x11_sockets: client.socket_paths.clone(),
        debug_notes,
        trace_summary: None,
        gpu_metrics: Some(client.gpu_metrics.clone()),
    }
}

/// Inspects a single known native Wayland PID under `proc_root`.
#[must_use]
pub fn poll_single_native_wayland_client(
    proc_root: &Path,
    pid: u32,
    wayland_socket_paths: &[PathBuf],
    compositor_pids: &[u32],
    timestamp: String,
) -> Option<AppDetailedSnapshot> {
    let wayland_inodes = load_wayland_socket_inodes(proc_root, wayland_socket_paths);
    let compositor_inodes = collect_compositor_dmabuf_inodes(proc_root, compositor_pids);
    let pid_dir = proc_root.join(pid.to_string());
    let stat_text = fs::read_to_string(pid_dir.join("stat")).ok()?;
    let stat = parse_proc_stat(&stat_text)?;
    let (gpu_metrics, socket_paths) =
        collect_process_gpu_wayland_metrics(proc_root, pid, &compositor_inodes, &wayland_inodes);
    let status_info = fs::read_to_string(pid_dir.join("status"))
        .ok()
        .map(|t| parse_proc_status(&t))
        .unwrap_or_default();
    let exe_path = fs::read_link(pid_dir.join("exe")).ok();
    let cmdline_bytes = fs::read(pid_dir.join("cmdline")).unwrap_or_default();
    let cmdline_args = parse_proc_cmdline(&cmdline_bytes).unwrap_or_default();
    let cmdline = if cmdline_args.is_empty() {
        None
    } else {
        Some(redact_sensitive_cmdline(&cmdline_args.join(" ")))
    };
    let cgroup_text = fs::read_to_string(pid_dir.join("cgroup")).ok();
    let container = detect_container(cgroup_text.as_deref(), exe_path.as_deref(), &cmdline_args);
    let client_id = build_native_wayland_client_id(pid);
    let app_name = resolve_app_name(
        &[],
        Some(stat.comm.as_str()),
        exe_path.as_deref(),
        &cmdline_args,
        client_id,
        false,
    );
    let client = NativeWaylandClient {
        pid,
        starttime_ticks: stat.starttime_ticks,
        app_name,
        container,
        process_status: map_proc_state(stat.state),
        proc_state_char: Some(stat.state),
        ppid: Some(stat.ppid),
        uid: status_info.uid,
        user_name: None,
        exe_path,
        cmdline,
        vm_rss_bytes: status_info.vm_rss_bytes,
        socket_paths,
        gpu_metrics,
    };
    let kernel_release = read_kernel_release(proc_root);
    Some(build_wayland_detailed_snapshot(
        &client,
        timestamp,
        kernel_release.as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "display-inspector-gpu-test-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn parse_drm_size_value_handles_all_units() {
        assert_eq!(parse_drm_size_value("0"), Some(0));
        assert_eq!(parse_drm_size_value("512 B"), Some(512));
        assert_eq!(parse_drm_size_value("4 KiB"), Some(4096));
        assert_eq!(parse_drm_size_value("2 MiB"), Some(2 * 1024 * 1024));
        assert_eq!(parse_drm_size_value("1 GiB"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_drm_size_value("10 KB"), Some(10_000));
        assert_eq!(parse_drm_size_value("invalid"), None);
    }

    #[test]
    fn parse_drm_fdinfo_i915_xe_amdgpu_nouveau_virtio_gpu() {
        let i915 = "\
pos:\t0
flags:\t02100002
drm-driver:\ti915
drm-client-id:\t42
drm-total-system0:\t12288 KiB
drm-shared-system0:\t4096 KiB
drm-resident-system0:\t8192 KiB
drm-purgeable-system0:\t1024 KiB
";
        let p = parse_drm_fdinfo(i915).expect("i915 parse");
        assert_eq!(p.driver, "i915");
        assert_eq!(p.client_id, Some(42));
        assert!(p.has_memory_stats);
        assert_eq!(p.system_bytes, 12288 * 1024);
        assert_eq!(p.shared_bytes, 4096 * 1024);
        assert_eq!(p.resident_bytes, 8192 * 1024);
        assert_eq!(p.purgeable_bytes, 1024 * 1024);

        let xe = "\
drm-driver:\txe
drm-client-id:\t7
drm-total-vram0:\t64 MiB
drm-total-system:\t16 MiB
drm-shared-vram0:\t8 MiB
";
        let p = parse_drm_fdinfo(xe).expect("xe parse");
        assert_eq!(p.driver, "xe");
        assert_eq!(p.vram_bytes, 64 * 1024 * 1024);
        assert_eq!(p.system_bytes, 16 * 1024 * 1024);
        assert_eq!(p.shared_bytes, 8 * 1024 * 1024);

        let amdgpu = "\
drm-driver:\tamdgpu
drm-client-id:\t99
drm-memory-vram:\t131072 KiB
drm-memory-gtt:\t65536 KiB
drm-memory-cpu:\t4096 KiB
";
        let p = parse_drm_fdinfo(amdgpu).expect("amdgpu parse");
        assert_eq!(p.driver, "amdgpu");
        assert_eq!(p.vram_bytes, 131072 * 1024);
        assert_eq!(p.gtt_bytes, 65536 * 1024);
        assert_eq!(p.system_bytes, 4096 * 1024);

        let nouveau = "\
drm-driver:\tnouveau
drm-client-id:\t12
drm-total-vram:\t32 MiB
";
        assert_eq!(
            parse_drm_fdinfo(nouveau).expect("nouveau").driver,
            "nouveau"
        );

        let virtio = "\
drm-driver:\tvirtio_gpu
drm-client-id:\t3
drm-total-system:\t2048 KiB
";
        assert_eq!(
            parse_drm_fdinfo(virtio).expect("virtio").system_bytes,
            2048 * 1024
        );
    }

    #[test]
    fn parse_drm_fdinfo_old_astra17_kernel_without_memory_stats() {
        let old = "\
pos:\t0
flags:\t02100002
drm-driver:\ti915
drm-client-id:\t5
";
        let parsed = parse_drm_fdinfo(old).expect("old drm fdinfo");
        assert_eq!(parsed.driver, "i915");
        assert_eq!(parsed.client_id, Some(5));
        assert!(!parsed.has_memory_stats);
        assert_eq!(parsed.vram_bytes, 0);
        assert_eq!(parsed.gtt_bytes, 0);
        assert_eq!(parsed.system_bytes, 0);
    }

    #[test]
    fn dmabuf_deduplication_and_compositor_sharing_work() {
        let proc_root = make_temp_dir("dmabuf-dedup");
        let app_pid = 2001u32;
        let comp_pid = 1001u32;
        fs::create_dir_all(proc_root.join(format!("{app_pid}/fd"))).expect("app fd");
        fs::create_dir_all(proc_root.join(format!("{app_pid}/fdinfo"))).expect("app fdinfo");
        fs::create_dir_all(proc_root.join(format!("{comp_pid}/fd"))).expect("comp fd");
        fs::create_dir_all(proc_root.join(format!("{comp_pid}/fdinfo"))).expect("comp fdinfo");

        // Two FDs pointing to the same DMA-BUF inode 777 (shared with compositor), plus one unique 888.
        symlink(
            "anon_inode:dmabuf",
            proc_root.join(format!("{app_pid}/fd/10")),
        )
        .expect("fd10");
        symlink(
            "anon_inode:dmabuf",
            proc_root.join(format!("{app_pid}/fd/11")),
        )
        .expect("fd11");
        symlink(
            "anon_inode:dmabuf",
            proc_root.join(format!("{app_pid}/fd/12")),
        )
        .expect("fd12");
        fs::write(
            proc_root.join(format!("{app_pid}/fdinfo/10")),
            "ino:\t777\nsize:\t4096\nexp_name:\tsystem\n",
        )
        .expect("fdinfo10");
        fs::write(
            proc_root.join(format!("{app_pid}/fdinfo/11")),
            "ino:\t777\nsize:\t4096\nexp_name:\tsystem\n",
        )
        .expect("fdinfo11");
        fs::write(
            proc_root.join(format!("{app_pid}/fdinfo/12")),
            "ino:\t888\nsize:\t8192\nexp_name:\ti915\n",
        )
        .expect("fdinfo12");

        symlink(
            "anon_inode:dmabuf",
            proc_root.join(format!("{comp_pid}/fd/5")),
        )
        .expect("comp5");
        fs::write(
            proc_root.join(format!("{comp_pid}/fdinfo/5")),
            "ino:\t777\nsize:\t4096\n",
        )
        .expect("comp fdinfo5");

        let comp_inodes = collect_compositor_dmabuf_inodes(&proc_root, &[comp_pid]);
        let (metrics, _) =
            collect_process_gpu_wayland_metrics(&proc_root, app_pid, &comp_inodes, &HashMap::new());
        assert_eq!(metrics.dmabuf_fd_count, 3);
        assert_eq!(metrics.unique_dmabuf_count, 2);
        assert_eq!(metrics.unique_dmabuf_bytes, 12_288);
        assert_eq!(metrics.shared_with_compositor_count, 1);

        let _ = fs::remove_dir_all(&proc_root);
    }

    #[test]
    fn discover_native_wayland_clients_matches_unix_socket_inodes() {
        let proc_root = make_temp_dir("wayland-discover");
        fs::create_dir_all(proc_root.join("net")).expect("net");
        fs::write(
            proc_root.join("net/unix"),
            "Num       RefCount Protocol Flags    Type St Inode Path\n\
00000000: 00000002 00000000 00000000 0001 03 55555 /run/user/1000/wayland-0\n",
        )
        .expect("unix");

        let pid = 4242u32;
        fs::create_dir_all(proc_root.join(format!("{pid}/fd"))).expect("fd");
        symlink("socket:[55555]", proc_root.join(format!("{pid}/fd/3"))).expect("sock");
        fs::write(
            proc_root.join(format!("{pid}/stat")),
            "4242 (firefox) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 100000 500 0",
        )
        .expect("stat");
        fs::write(
            proc_root.join(format!("{pid}/status")),
            "Name:\tfirefox\nUid:\t1000\t1000\t1000\t1000\nPPid:\t1\nVmRSS:\t65536 kB\n",
        )
        .expect("status");

        let clients = discover_native_wayland_clients(
            &proc_root,
            &[PathBuf::from("/run/user/1000/wayland-0")],
            &HashSet::new(),
            &[],
        );
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].pid, 4242);
        assert_eq!(clients[0].gpu_metrics.wayland_socket_count, 1);
        assert_eq!(clients[0].socket_paths, vec!["/run/user/1000/wayland-0"]);

        let snap = build_wayland_detailed_snapshot(
            &clients[0],
            "2026-12-27 02:10:00".to_owned(),
            Some("6.8.0"),
        );
        assert_eq!(snap.summary.protocol, ClientProtocol::Wayland);
        assert!(is_synthetic_wayland_client_id(snap.summary.client_id));
        assert_eq!(
            pid_from_synthetic_wayland_client_id(snap.summary.client_id),
            Some(4242)
        );

        let _ = fs::remove_dir_all(&proc_root);
    }

    #[test]
    fn missing_proc_pid_returns_not_available_without_panic() {
        let proc_root = make_temp_dir("missing-pid");
        let (metrics, paths) = collect_process_gpu_wayland_metrics(
            &proc_root,
            99999,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert_eq!(metrics.access_status, GpuAccessStatus::NotAvailable);
        assert!(paths.is_empty());
        let _ = fs::remove_dir_all(&proc_root);
    }
}
