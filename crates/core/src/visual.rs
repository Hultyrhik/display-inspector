//! Pure-Rust visual element capture (1:1 RGBA), leaking-element attribution, duplicate-leak
//! clustering, and zero-dependency PNG export for `display-inspector` (task `028`).
//!
//! Strictly adheres to ADR-001 (zero GUI crate dependencies in `core`), ADR-002 (pure Rust
//! `x11rb`, zero `unsafe` code), and KISS/DRY principles so both CLI (`--inspect-visual`,
//! `--dump-visual`) and GUI (`029` Full-Size 1:1 Lightbox & Leaking Elements Spotlight)
//! consume the exact same capture and attribution engine.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Instant;

use x11rb::connection::Connection;
use x11rb::protocol::composite::ConnectionExt as _;
use x11rb::protocol::res::{ConnectionExt as _, ResourceIdSpec};
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder, MapState, Visualtype, Window,
};

use crate::error::InspectorError;
use crate::leak::format_bytes_compact;
use crate::logging::current_timestamp_utc;
use crate::model::{
    format_client_id, AppDetailedSnapshot, AppResourceSummary, LeakStatus, ResourceKind,
};

/// Default maximum width or height (in pixels) captured per element.
pub const DEFAULT_MAX_CAPTURE_DIMENSION: u32 = 4_096;

/// Default maximum decoded RGBA bytes per captured element (64 MiB).
pub const DEFAULT_MAX_ELEMENT_BYTES: usize = 64 * 1024 * 1024;

/// Default maximum number of elements inspected per capture call.
pub const DEFAULT_MAX_ELEMENTS_PER_CAPTURE: usize = 64;

/// Method used to capture pixels of a visual element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureMethod {
    /// Captured via `XCompositeNameWindowPixmap` (works even when obscured by other windows).
    CompositeBackingPixmap,
    /// Captured directly via `GetImage(ZPixmap)` on a viewable window.
    DirectWindowGetImage,
    /// Captured directly via `GetImage(ZPixmap)` on an X11 `Pixmap` (including offscreen & orphaned).
    PixmapGetImage,
    /// Captured via `XFixesGetCursorImage` (active server cursor with hotspot).
    XFixesActiveCursor,
}

impl CaptureMethod {
    /// Stable display label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CompositeBackingPixmap => "XComposite Backing Pixmap",
            Self::DirectWindowGetImage => "Direct Window GetImage",
            Self::PixmapGetImage => "Pixmap GetImage",
            Self::XFixesActiveCursor => "XFixes Active Cursor",
        }
    }
}

/// Capture outcome for an individual server element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisualCaptureStatus {
    /// Pixel buffer successfully captured at 1:1 native resolution.
    Captured {
        method: CaptureMethod,
        latency_us: u64,
    },
    /// Protocol object does not expose raw pixels (e.g. inactive X11 `Cursor`, `GC`, `Font`, Wayland).
    OpaqueProtocolObject { reason: String },
    /// Capture skipped by safety limit (`max_dimension`, `max_bytes`, or `max_elements`).
    SkippedLimit { reason: String },
    /// Element could not be read (e.g. unmapped window or vanished `XID`).
    Unavailable { reason: String },
}

impl VisualCaptureStatus {
    /// Returns `true` when raw RGBA pixels were captured.
    #[must_use]
    pub const fn is_captured(&self) -> bool {
        matches!(self, Self::Captured { .. })
    }

    /// Concise status tag for tables and badges.
    #[must_use]
    pub const fn badge(&self) -> &'static str {
        match self {
            Self::Captured { .. } => "CAPTURED",
            Self::OpaqueProtocolObject { .. } => "OPAQUE",
            Self::SkippedLimit { .. } => "LIMIT",
            Self::Unavailable { .. } => "UNAVAILABLE",
        }
    }
}

/// Leak attribution state of an individual element XID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ElementLeakState {
    /// Element remains allocated after process exit (`RetainPermanent` / inherited FD).
    OrphanedLeak,
    /// Newly appeared element belonging to a leaking client or persisting across leak ticks.
    SuspectedLeak,
    /// Element created after the baseline / watch start.
    NewSinceBaseline,
    /// Seen for the first time (before a baseline is established).
    FirstSeen,
    /// Existed at baseline / watch start.
    Baseline,
}

impl ElementLeakState {
    /// Returns `true` for newly created, suspected leaking, or orphaned elements.
    #[must_use]
    pub const fn is_leaking_or_new(self) -> bool {
        matches!(
            self,
            Self::OrphanedLeak | Self::SuspectedLeak | Self::NewSinceBaseline
        )
    }

    /// Short canonical label for UI badges and CLI tables.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OrphanedLeak => "ORPHANED LEAK",
            Self::SuspectedLeak => "SUSPECTED LEAK",
            Self::NewSinceBaseline => "NEW",
            Self::FirstSeen => "SEEN",
            Self::Baseline => "BASELINE",
        }
    }
}

/// Geometry and attributes of a drawable element (`Window` or `Pixmap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElementGeometry {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub depth: u8,
    pub mapped: Option<bool>,
    pub override_redirect: Option<bool>,
}

/// Summary statistics computed from a captured RGBA buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelContentSummary {
    pub is_fully_transparent: bool,
    pub solid_color: Option<[u8; 4]>,
    pub non_transparent_pixels: u64,
    pub estimated_raw_bytes: usize,
}

/// Decoded 1:1 native-resolution RGBA8 image captured from an X11 element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8 pixels (`width * height * 4` bytes, row-major top-to-bottom).
    pub rgba: Vec<u8>,
    /// Deterministic 64-bit FNV-1a content fingerprint for duplicate-leak clustering.
    pub content_hash: u64,
    pub pixel_summary: PixelContentSummary,
    /// Optional cursor hotspot `(xhot, yhot)` in pixels.
    pub hotspot: Option<(u16, u16)>,
}

impl CapturedImage {
    /// Builds a [`CapturedImage`] from validated straight RGBA8 pixel bytes.
    pub fn from_rgba(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        hotspot: Option<(u16, u16)>,
    ) -> Result<Self, InspectorError> {
        let expected = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| InspectorError::Unexpected {
                detail: format!("captured image dimensions overflow: {width}x{height}"),
            })?;
        if rgba.len() != expected {
            return Err(InspectorError::Unexpected {
                detail: format!(
                    "captured RGBA length mismatch: expected {expected} bytes for {width}x{height}, got {}",
                    rgba.len()
                ),
            });
        }

        let content_hash = fnv1a_64(&rgba);
        let pixel_summary = summarize_rgba(&rgba);

        Ok(Self {
            width,
            height,
            rgba,
            content_hash,
            pixel_summary,
            hotspot,
        })
    }

    /// Reads the straight `[r, g, b, a]` pixel at `(x, y)` (for GUI pixel probe).
    #[must_use]
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?
            .checked_mul(4)?;
        let slice = self.rgba.get(idx..idx + 4)?;
        Some([slice[0], slice[1], slice[2], slice[3]])
    }

    /// Encodes this 1:1 image into standard PNG bytes (zero external dependencies).
    pub fn to_png(&self) -> Result<Vec<u8>, InspectorError> {
        encode_rgba_to_png(self.width, self.height, &self.rgba)
    }
}

/// Visual & metadata entry for a single display-server element belonging to a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualElementEntry {
    pub xid: u32,
    pub resource_kind: ResourceKind,
    pub title_or_label: String,
    pub parent_xid: Option<u32>,
    pub geometry: Option<ElementGeometry>,
    pub server_bytes: Option<u64>,
    pub capture_status: VisualCaptureStatus,
    pub image: Option<CapturedImage>,
    pub leak_state: ElementLeakState,
    pub first_seen_at: String,
    pub age_seconds: u64,
    pub duplicate_group_id: Option<u64>,
    pub duplicate_count: usize,
    pub debug_notes: Vec<String>,
}

/// Group of visually identical captured elements (powerful detector for leaked repeated pixmaps!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateVisualCluster {
    pub content_hash: u64,
    pub width: u32,
    pub height: u32,
    pub resource_kind: ResourceKind,
    pub element_xids: Vec<u32>,
    pub total_bytes: u64,
    pub leaking_count: usize,
    pub sample_label: String,
}

/// Diagnostic metrics for a visual capture pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VisualCaptureStats {
    pub total_duration_ms: u64,
    pub total_elements: usize,
    pub captured_pixel_elements: usize,
    pub opaque_elements: usize,
    pub skipped_limit_elements: usize,
    pub unavailable_elements: usize,
    pub leaking_or_new_elements: usize,
    pub orphaned_elements: usize,
    pub has_composite: bool,
    pub has_xfixes: bool,
    pub has_xres_1_2: bool,
}

/// Complete visual snapshot of one client's display output and individual server elements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientVisualSnapshot {
    pub timestamp: String,
    pub client_id: u32,
    pub pid: Option<u32>,
    pub app_name: String,
    pub client_leak_status: LeakStatus,
    pub elements: Vec<VisualElementEntry>,
    pub duplicate_clusters: Vec<DuplicateVisualCluster>,
    pub capture_stats: VisualCaptureStats,
    pub warnings: Vec<String>,
}

impl ClientVisualSnapshot {
    /// Formats a clean human-readable summary suitable for CLI `--inspect-visual` and debug logs.
    #[must_use]
    pub fn format_human(&self, include_debug: bool) -> String {
        let mut out = String::new();
        let pid_str = self
            .pid
            .map_or_else(|| "-".to_owned(), |pid| pid.to_string());
        let _ = writeln!(
            out,
            "[{}] Visual Snapshot: {} (client={}, pid={}, leak={}) | elements={} captured={} leaking/new={} orphaned={} clusters={} in {} ms",
            self.timestamp,
            self.app_name,
            format_client_id(self.client_id),
            pid_str,
            self.client_leak_status.as_str(),
            self.capture_stats.total_elements,
            self.capture_stats.captured_pixel_elements,
            self.capture_stats.leaking_or_new_elements,
            self.capture_stats.orphaned_elements,
            self.duplicate_clusters.len(),
            self.capture_stats.total_duration_ms,
        );

        if !self.duplicate_clusters.is_empty() {
            let _ = writeln!(out, "--- Duplicate Visual Leak Clusters ---");
            for cluster in &self.duplicate_clusters {
                let _ = writeln!(
                    out,
                    "  x{} identical {} ({}x{}, hash=0x{:016x}, total={}, leaking={}) sample={}",
                    cluster.element_xids.len(),
                    cluster.resource_kind.as_str(),
                    cluster.width,
                    cluster.height,
                    cluster.content_hash,
                    format_bytes_compact(cluster.total_bytes),
                    cluster.leaking_count,
                    cluster.sample_label,
                );
            }
        }

        let _ = writeln!(
            out,
            "{:<10} {:<10} {:<15} {:<11} {:<11} {:>9} LABEL",
            "XID", "TYPE", "LEAK_STATE", "CAPTURE", "SIZE", "BYTES"
        );
        for el in &self.elements {
            let size_str = el
                .geometry
                .map(|g| format!("{}x{}@{}b", g.width, g.height, g.depth))
                .or_else(|| {
                    el.image
                        .as_ref()
                        .map(|img| format!("{}x{}", img.width, img.height))
                })
                .unwrap_or_else(|| "-".to_owned());
            let bytes_str = el
                .server_bytes
                .or_else(|| {
                    el.image
                        .as_ref()
                        .map(|img| img.pixel_summary.estimated_raw_bytes as u64)
                })
                .map_or_else(|| "N/A".to_owned(), format_bytes_compact);
            let dup_suffix = if el.duplicate_count > 1 {
                format!(" [dup x{}]", el.duplicate_count)
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "{:<10} {:<10} {:<15} {:<11} {:<11} {:>9} {}{}",
                format_client_id(el.xid),
                el.resource_kind.as_str(),
                el.leak_state.as_str(),
                el.capture_status.badge(),
                size_str,
                bytes_str,
                el.title_or_label,
                dup_suffix,
            );
            if include_debug {
                for note in &el.debug_notes {
                    let _ = writeln!(out, "    debug: {note}");
                }
            }
        }

        if include_debug {
            let _ = writeln!(
                out,
                "--- Visual Capture Capabilities ---\n  XComposite={} | XFixes={} | XRes1.2={} | opaque={} | skipped_limit={} | unavailable={}",
                self.capture_stats.has_composite,
                self.capture_stats.has_xfixes,
                self.capture_stats.has_xres_1_2,
                self.capture_stats.opaque_elements,
                self.capture_stats.skipped_limit_elements,
                self.capture_stats.unavailable_elements,
            );
            for w in &self.warnings {
                let _ = writeln!(out, "  warning: {w}");
            }
        }

        out
    }
}

/// Configurable safety caps and scope filters for visual element capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualCaptureConfig {
    pub max_dimension: u32,
    pub max_bytes_per_element: usize,
    pub max_elements: usize,
    pub include_windows: bool,
    pub include_pixmaps: bool,
    pub include_active_cursor: bool,
    pub include_opaque_metadata: bool,
    pub only_leaking: bool,
}

impl Default for VisualCaptureConfig {
    fn default() -> Self {
        Self {
            max_dimension: DEFAULT_MAX_CAPTURE_DIMENSION,
            max_bytes_per_element: DEFAULT_MAX_ELEMENT_BYTES,
            max_elements: DEFAULT_MAX_ELEMENTS_PER_CAPTURE,
            include_windows: true,
            include_pixmaps: true,
            include_active_cursor: true,
            include_opaque_metadata: true,
            only_leaking: false,
        }
    }
}

#[derive(Debug, Clone)]
struct TrackedElementInfo {
    first_seen_at: String,
    first_seen_secs: u64,
    is_baseline: bool,
}

#[derive(Debug, Default, Clone)]
struct ClientElementHistory {
    baseline_established: bool,
    elements: HashMap<u32, TrackedElementInfo>,
}

/// Tracks element XID lifecycles per client to attribute newly created, leaking, and orphaned
/// visual elements across snapshots.
#[derive(Debug, Default, Clone)]
pub struct ElementLeakTracker {
    clients: BTreeMap<u32, ClientElementHistory>,
}

impl ElementLeakTracker {
    /// Creates an empty element leak tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the baseline for `client_id` so the next capture establishes a fresh baseline.
    pub fn reset_client_baseline(&mut self, client_id: u32) {
        self.clients.remove(&client_id);
    }

    /// Annotates `elements` with [`ElementLeakState`], `first_seen_at`, and `age_seconds`.
    pub fn attribute_elements(
        &mut self,
        client_id: u32,
        client_leak_status: LeakStatus,
        now_timestamp: &str,
        elapsed_secs: u64,
        elements: &mut [VisualElementEntry],
    ) {
        let history = self.clients.entry(client_id).or_default();
        let active_xids: HashSet<u32> = elements.iter().map(|e| e.xid).collect();
        history.elements.retain(|xid, _| active_xids.contains(xid));

        let is_initial_capture = !history.baseline_established;
        for el in elements.iter_mut() {
            let entry = history
                .elements
                .entry(el.xid)
                .or_insert_with(|| TrackedElementInfo {
                    first_seen_at: now_timestamp.to_owned(),
                    first_seen_secs: elapsed_secs,
                    is_baseline: is_initial_capture,
                });

            el.first_seen_at = entry.first_seen_at.clone();
            el.age_seconds = elapsed_secs.saturating_sub(entry.first_seen_secs);

            el.leak_state = if client_leak_status == LeakStatus::OrphanedLeak {
                ElementLeakState::OrphanedLeak
            } else if entry.is_baseline {
                ElementLeakState::Baseline
            } else if matches!(
                client_leak_status,
                LeakStatus::Growing | LeakStatus::SuspectedLeak
            ) || el.age_seconds >= 5
            {
                ElementLeakState::SuspectedLeak
            } else if is_initial_capture {
                ElementLeakState::FirstSeen
            } else {
                ElementLeakState::NewSinceBaseline
            };
        }

        history.baseline_established = true;
    }
}

/// Groups visually identical captured elements (`count >= 2`) by `(content_hash, width, height)`
/// and populates `duplicate_group_id` / `duplicate_count` on each entry.
#[must_use]
pub fn cluster_duplicate_visuals(
    elements: &mut [VisualElementEntry],
) -> Vec<DuplicateVisualCluster> {
    let mut groups: BTreeMap<(u64, u32, u32), Vec<usize>> = BTreeMap::new();
    for (idx, el) in elements.iter().enumerate() {
        if let Some(img) = &el.image {
            groups
                .entry((img.content_hash, img.width, img.height))
                .or_default()
                .push(idx);
        }
    }

    let mut clusters = Vec::new();
    for ((hash, width, height), indices) in groups {
        if indices.len() < 2 {
            continue;
        }
        let count = indices.len();
        let mut xids = Vec::with_capacity(count);
        let mut total_bytes = 0u64;
        let mut leaking_count = 0usize;

        let first_idx = indices[0];
        let sample_kind = elements[first_idx].resource_kind.clone();
        let sample_label = elements[first_idx].title_or_label.clone();

        for idx in indices {
            let el = &mut elements[idx];
            el.duplicate_group_id = Some(hash);
            el.duplicate_count = count;
            xids.push(el.xid);
            let bytes = el.server_bytes.unwrap_or_else(|| {
                el.image
                    .as_ref()
                    .map_or(0, |img| img.pixel_summary.estimated_raw_bytes as u64)
            });
            total_bytes = total_bytes.saturating_add(bytes);
            if el.leak_state.is_leaking_or_new() {
                leaking_count += 1;
            }
        }

        clusters.push(DuplicateVisualCluster {
            content_hash: hash,
            width,
            height,
            resource_kind: sample_kind,
            element_xids: xids,
            total_bytes,
            leaking_count,
            sample_label,
        });
    }

    // Largest duplicate waste clusters first.
    clusters.sort_by(|a, b| {
        b.leaking_count
            .cmp(&a.leaking_count)
            .then_with(|| b.total_bytes.cmp(&a.total_bytes))
            .then_with(|| b.element_xids.len().cmp(&a.element_xids.len()))
    });
    clusters
}

/// Parameters describing an X11 `ZPixmap` pixel buffer returned by `GetImage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZPixmapLayout {
    pub width: u32,
    pub height: u32,
    pub depth: u8,
    pub bits_per_pixel: u8,
    pub scanline_pad: u8,
    pub msb_first: bool,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let raw = (pixel & mask) >> shift;
    if max_val == 255 {
        u8::try_from(raw).unwrap_or(255)
    } else {
        let scaled = (u64::from(raw) * 255 + u64::from(max_val) / 2) / u64::from(max_val);
        u8::try_from(scaled).unwrap_or(255)
    }
}

/// Decodes a raw X11 `GetImage(ZPixmap)` buffer into straight `RGBA8` (`width * height * 4`).
///
/// Supports depths/bpp 32, 24 (packed or 32bpp), 16 (RGB565/RGB555), 8 (grayscale), and
/// 1-bit monochrome bitmaps (masks/cursors), respecting server byte/bit order and scanline pad.
pub fn decode_zpixmap_to_rgba(
    raw: &[u8],
    layout: &ZPixmapLayout,
) -> Result<Vec<u8>, InspectorError> {
    if layout.width == 0 || layout.height == 0 {
        return Err(InspectorError::Unexpected {
            detail: "cannot decode 0x0 ZPixmap".to_owned(),
        });
    }
    let bpp = usize::from(layout.bits_per_pixel);
    if !matches!(bpp, 1 | 8 | 16 | 24 | 32) {
        return Err(InspectorError::Unexpected {
            detail: format!("unsupported ZPixmap bits_per_pixel={bpp}"),
        });
    }

    let w = layout.width as usize;
    let h = layout.height as usize;
    let pad_bits = usize::from(layout.scanline_pad.max(8));
    let row_bits_unpadded = w
        .checked_mul(bpp)
        .ok_or_else(|| InspectorError::Unexpected {
            detail: "ZPixmap row width overflow".to_owned(),
        })?;
    let row_bits = row_bits_unpadded.div_ceil(pad_bits) * pad_bits;
    let row_bytes = row_bits / 8;
    let required_bytes = row_bytes
        .checked_mul(h)
        .ok_or_else(|| InspectorError::Unexpected {
            detail: "ZPixmap total byte size overflow".to_owned(),
        })?;
    if raw.len() < required_bytes {
        return Err(InspectorError::Unexpected {
            detail: format!(
                "truncated ZPixmap buffer: need at least {required_bytes} bytes for {}x{}@{}bpp, got {}",
                layout.width,
                layout.height,
                layout.bits_per_pixel,
                raw.len()
            ),
        });
    }

    let (r_mask, g_mask, b_mask) =
        if layout.red_mask == 0 && layout.green_mask == 0 && layout.blue_mask == 0 {
            match bpp {
                16 => (0x0000_F800, 0x0000_07E0, 0x0000_001F),
                _ => (0x00FF_0000, 0x0000_FF00, 0x0000_00FF),
            }
        } else {
            (layout.red_mask, layout.green_mask, layout.blue_mask)
        };
    let alpha_mask = !(r_mask | g_mask | b_mask);

    let out_len = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| InspectorError::Unexpected {
            detail: "RGBA output buffer size overflow".to_owned(),
        })?;
    let mut out = vec![0u8; out_len];

    for y in 0..h {
        let row = &raw[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w {
            let dst = (y * w + x) * 4;
            match bpp {
                32 => {
                    let src = x * 4;
                    let word = if layout.msb_first {
                        u32::from_be_bytes([row[src], row[src + 1], row[src + 2], row[src + 3]])
                    } else {
                        u32::from_le_bytes([row[src], row[src + 1], row[src + 2], row[src + 3]])
                    };
                    out[dst] = extract_channel(word, r_mask);
                    out[dst + 1] = extract_channel(word, g_mask);
                    out[dst + 2] = extract_channel(word, b_mask);
                    out[dst + 3] = if layout.depth == 32 && alpha_mask != 0 {
                        extract_channel(word, alpha_mask)
                    } else {
                        255
                    };
                }
                24 => {
                    let src = x * 3;
                    let word = if layout.msb_first {
                        (u32::from(row[src]) << 16)
                            | (u32::from(row[src + 1]) << 8)
                            | u32::from(row[src + 2])
                    } else {
                        u32::from(row[src])
                            | (u32::from(row[src + 1]) << 8)
                            | (u32::from(row[src + 2]) << 16)
                    };
                    out[dst] = extract_channel(word, r_mask);
                    out[dst + 1] = extract_channel(word, g_mask);
                    out[dst + 2] = extract_channel(word, b_mask);
                    out[dst + 3] = 255;
                }
                16 => {
                    let src = x * 2;
                    let word = if layout.msb_first {
                        u32::from(u16::from_be_bytes([row[src], row[src + 1]]))
                    } else {
                        u32::from(u16::from_le_bytes([row[src], row[src + 1]]))
                    };
                    out[dst] = extract_channel(word, r_mask);
                    out[dst + 1] = extract_channel(word, g_mask);
                    out[dst + 2] = extract_channel(word, b_mask);
                    out[dst + 3] = 255;
                }
                8 => {
                    let v = row[x];
                    out[dst] = v;
                    out[dst + 1] = v;
                    out[dst + 2] = v;
                    out[dst + 3] = 255;
                }
                1 => {
                    let byte = row[x / 8];
                    let bit = if layout.msb_first {
                        (byte >> (7 - (x % 8))) & 1
                    } else {
                        (byte >> (x % 8)) & 1
                    };
                    let v = if bit != 0 { 255 } else { 0 };
                    out[dst] = v;
                    out[dst + 1] = v;
                    out[dst + 2] = v;
                    out[dst + 3] = 255;
                }
                _ => unreachable!("validated bpp above"),
            }
        }
    }

    Ok(out)
}

/// Converts XFixes `GetCursorImage` premultiplied `ARGB32` pixels into a straight `RGBA8`
/// [`CapturedImage`] preserving the cursor hotspot.
pub fn decode_xfixes_cursor_argb_to_rgba(
    width: u16,
    height: u16,
    cursor_image: &[u32],
    hotspot: (u16, u16),
) -> Result<CapturedImage, InspectorError> {
    let expected = usize::from(width) * usize::from(height);
    if expected == 0 || cursor_image.len() < expected {
        return Err(InspectorError::Unexpected {
            detail: format!(
                "invalid XFixes cursor image buffer: expected {expected} pixels for {width}x{height}, got {}",
                cursor_image.len()
            ),
        });
    }

    let mut rgba = Vec::with_capacity(expected * 4);
    for &argb in &cursor_image[..expected] {
        let a = ((argb >> 24) & 0xff) as u8;
        let pr = ((argb >> 16) & 0xff) as u8;
        let pg = ((argb >> 8) & 0xff) as u8;
        let pb = (argb & 0xff) as u8;

        let (r, g, b) = if a == 0 {
            (0, 0, 0)
        } else if a == 255 {
            (pr, pg, pb)
        } else {
            let unpremul = |c: u8| -> u8 {
                let val = (u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a);
                u8::try_from(val.min(255)).unwrap_or(255)
            };
            (unpremul(pr), unpremul(pg), unpremul(pb))
        };

        rgba.push(r);
        rgba.push(g);
        rgba.push(b);
        rgba.push(a);
    }

    CapturedImage::from_rgba(u32::from(width), u32::from(height), rgba, Some(hotspot))
}

/// Pure-Rust zero-dependency PNG encoder (RGBA8, uncompressed zlib stored blocks, IEEE CRC-32,
/// Adler-32). Produces 100% standards-compliant PNG files for `--dump-visual` and GUI `Save PNG`.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, InspectorError> {
    if width == 0 || height == 0 {
        return Err(InspectorError::Unexpected {
            detail: "cannot encode 0x0 PNG".to_owned(),
        });
    }
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| InspectorError::Unexpected {
            detail: "PNG row size overflow".to_owned(),
        })?;
    let expected =
        row_bytes
            .checked_mul(height as usize)
            .ok_or_else(|| InspectorError::Unexpected {
                detail: "PNG buffer size overflow".to_owned(),
            })?;
    if rgba.len() != expected {
        return Err(InspectorError::Unexpected {
            detail: format!(
                "PNG RGBA buffer length {} != expected {expected}",
                rgba.len()
            ),
        });
    }

    // Build raw filtered scanlines (filter type 0 = None per row).
    let scanline_len = 1 + row_bytes;
    let raw_len =
        scanline_len
            .checked_mul(height as usize)
            .ok_or_else(|| InspectorError::Unexpected {
                detail: "PNG scanline buffer overflow".to_owned(),
            })?;
    let mut raw_scanlines = Vec::with_capacity(raw_len);
    for y in 0..(height as usize) {
        raw_scanlines.push(0u8); // Filter type 0 (None)
        raw_scanlines.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Wrap raw scanlines in valid zlib stream using DEFLATE stored blocks (max 65,535 B/block).
    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 64);
    zlib.push(0x78); // CMF: deflate, 32K window
    zlib.push(0x01); // FLG: no dict, check bits (0x7801 % 31 == 0)

    let mut offset = 0usize;
    while offset < raw_scanlines.len() {
        let remaining = raw_scanlines.len() - offset;
        let block_len = remaining.min(65_535);
        let is_final = offset + block_len >= raw_scanlines.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = u16::try_from(block_len).unwrap_or(u16::MAX);
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw_scanlines[offset..offset + block_len]);
        offset += block_len;
    }
    let adler = adler32(&raw_scanlines);
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth = 8
    ihdr[9] = 6; // color type = RGBA
    ihdr[10] = 0; // compression = deflate
    ihdr[11] = 0; // filter = standard
    ihdr[12] = 0; // interlace = none
    write_png_chunk(&mut png, *b"IHDR", &ihdr);
    write_png_chunk(&mut png, *b"IDAT", &zlib);
    write_png_chunk(&mut png, *b"IEND", &[]);
    Ok(png)
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_png(&chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_png(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn fnv1a_64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in data {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn summarize_rgba(rgba: &[u8]) -> PixelContentSummary {
    let mut non_transparent = 0u64;
    let mut solid: Option<[u8; 4]> = None;
    let mut is_solid = !rgba.is_empty();

    for chunk in rgba.chunks_exact(4) {
        let px = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if px[3] > 0 {
            non_transparent += 1;
        }
        match solid {
            None => solid = Some(px),
            Some(first) if first != px => is_solid = false,
            _ => {}
        }
    }

    PixelContentSummary {
        is_fully_transparent: non_transparent == 0,
        solid_color: if is_solid { solid } else { None },
        non_transparent_pixels: non_transparent,
        estimated_raw_bytes: rgba.len(),
    }
}

fn find_pixmap_format(conn: &impl Connection, depth: u8) -> (u8, u8) {
    for fmt in &conn.setup().pixmap_formats {
        if fmt.depth == depth {
            return (fmt.bits_per_pixel, fmt.scanline_pad);
        }
    }
    match depth {
        1 => (1, 32),
        8 => (8, 32),
        15 | 16 => (16, 32),
        _ => (32, 32),
    }
}

fn find_visual_masks(conn: &impl Connection, visual_id: u32) -> (u32, u32, u32) {
    for screen in &conn.setup().roots {
        for depth in &screen.allowed_depths {
            for vt in &depth.visuals {
                if vt.visual_id == visual_id {
                    return masks_from_visual(vt);
                }
            }
        }
    }
    (0, 0, 0)
}

fn masks_from_visual(vt: &Visualtype) -> (u32, u32, u32) {
    (vt.red_mask, vt.green_mask, vt.blue_mask)
}

fn check_capture_limits(
    width: u16,
    height: u16,
    config: &VisualCaptureConfig,
) -> Result<(), String> {
    let w = u32::from(width);
    let h = u32::from(height);
    if w == 0 || h == 0 {
        return Err("drawable has 0x0 dimensions".to_owned());
    }
    if w > config.max_dimension || h > config.max_dimension {
        return Err(format!(
            "dimensions {w}x{h} exceed safety cap {}x{}",
            config.max_dimension, config.max_dimension
        ));
    }
    let decoded_bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if decoded_bytes > config.max_bytes_per_element {
        return Err(format!(
            "decoded RGBA size ({}) exceeds safety cap ({})",
            format_bytes_compact(decoded_bytes as u64),
            format_bytes_compact(config.max_bytes_per_element as u64)
        ));
    }
    Ok(())
}

fn capture_drawable_rgba(
    conn: &impl Connection,
    drawable: u32,
    width: u16,
    height: u16,
    depth: u8,
    visual_id: Option<u32>,
) -> Result<CapturedImage, String> {
    let reply = conn
        .get_image(ImageFormat::Z_PIXMAP, drawable, 0, 0, width, height, !0u32)
        .map_err(|e| format!("get_image request error: {e}"))?
        .reply()
        .map_err(|e| format!("get_image reply error: {e}"))?;

    let (bpp, scanline_pad) = find_pixmap_format(conn, reply.depth.max(depth));
    let (r_mask, g_mask, b_mask) = visual_id
        .or(if reply.visual != 0 {
            Some(reply.visual)
        } else {
            None
        })
        .map(|vid| find_visual_masks(conn, vid))
        .unwrap_or((0, 0, 0));

    let layout = ZPixmapLayout {
        width: u32::from(width),
        height: u32::from(height),
        depth: reply.depth.max(depth),
        bits_per_pixel: bpp,
        scanline_pad,
        msb_first: conn.setup().image_byte_order == ImageOrder::MSB_FIRST,
        red_mask: r_mask,
        green_mask: g_mask,
        blue_mask: b_mask,
    };

    let rgba = decode_zpixmap_to_rgba(&reply.data, &layout).map_err(|e| e.to_string())?;
    CapturedImage::from_rgba(u32::from(width), u32::from(height), rgba, None)
        .map_err(|e| e.to_string())
}

fn collect_client_windows_recursive(
    conn: &impl Connection,
    parent: Window,
    client_id: u32,
    client_mask: u32,
    max_nodes: usize,
    out: &mut Vec<(Window, Option<Window>)>,
) {
    if out.len() >= max_nodes {
        return;
    }
    let Ok(cookie) = conn.query_tree(parent) else {
        return;
    };
    let Ok(reply) = cookie.reply() else {
        return;
    };
    for child in reply.children {
        if out.len() >= max_nodes {
            break;
        }
        let owner_base = child & !client_mask;
        if owner_base == client_id {
            out.push((child, Some(parent)));
        }
        collect_client_windows_recursive(conn, child, client_id, client_mask, max_nodes, out);
    }
}

fn atom_to_resource_kind(conn: &impl Connection, atom: u32) -> ResourceKind {
    match atom {
        x if x == u32::from(AtomEnum::WINDOW) => ResourceKind::Window,
        x if x == u32::from(AtomEnum::PIXMAP) => ResourceKind::Pixmap,
        x if x == u32::from(AtomEnum::CURSOR) => ResourceKind::Cursor,
        x if x == u32::from(AtomEnum::FONT) => ResourceKind::Font,
        x if x == u32::from(AtomEnum::COLORMAP) => ResourceKind::Colormap,
        _ => {
            if let Ok(cookie) = conn.get_atom_name(atom) {
                if let Ok(reply) = cookie.reply() {
                    let name = String::from_utf8_lossy(&reply.name);
                    return ResourceKind::from_atom_name(&name);
                }
            }
            ResourceKind::Other(std::sync::Arc::from(format!("ATOM({atom})")))
        }
    }
}

/// Captures visual output (windows & subwindows), individual `Pixmap` / `Cursor` / server
/// elements, leak attributions, and duplicate clusters for one X11 client over `conn`.
#[allow(clippy::too_many_arguments)]
pub fn capture_client_visuals_on_conn(
    conn: &impl Connection,
    root_window: Window,
    has_xres_1_2: bool,
    has_xfixes: bool,
    client_summary: &AppResourceSummary,
    client_detail: Option<&AppDetailedSnapshot>,
    config: &VisualCaptureConfig,
    tracker: &mut ElementLeakTracker,
    elapsed_secs: u64,
) -> ClientVisualSnapshot {
    let started = Instant::now();
    let timestamp = current_timestamp_utc();
    let client_id = client_summary.client_id;
    let client_mask = client_summary.client_mask;
    let mut warnings = Vec::new();

    let has_composite = conn
        .query_extension(b"Composite")
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.present);

    // Map known window titles from the client detail snapshot for nice labels.
    let mut known_titles: HashMap<u32, String> = HashMap::new();
    if let Some(detail) = client_detail {
        for w in &detail.windows {
            if let Some(title) = &w.title {
                known_titles.insert(w.xid, title.clone());
            }
        }
    }

    let mut elements: Vec<VisualElementEntry> = Vec::new();
    let mut seen_xids: HashSet<u32> = HashSet::new();

    // 1. Enumerate client's window tree (what the program displays: top-level + child subwindows).
    if config.include_windows {
        let mut owned_windows = Vec::new();
        collect_client_windows_recursive(
            conn,
            root_window,
            client_id,
            client_mask,
            config.max_elements.saturating_mul(2).max(64),
            &mut owned_windows,
        );

        for (win, parent) in owned_windows {
            if elements.len() >= config.max_elements {
                warnings.push(format!(
                    "reached max_elements cap ({}); remaining windows omitted",
                    config.max_elements
                ));
                break;
            }
            if !seen_xids.insert(win) {
                continue;
            }
            let elem_start = Instant::now();
            let attrs = conn
                .get_window_attributes(win)
                .ok()
                .and_then(|c| c.reply().ok());
            let geom_reply = conn.get_geometry(win).ok().and_then(|c| c.reply().ok());
            let mapped = attrs.as_ref().map(|a| a.map_state == MapState::VIEWABLE);
            let override_redirect = attrs.as_ref().map(|a| a.override_redirect);
            let visual_id = attrs.as_ref().map(|a| a.visual);

            let geometry = geom_reply.as_ref().map(|g| ElementGeometry {
                x: g.x,
                y: g.y,
                width: g.width,
                height: g.height,
                depth: g.depth,
                mapped,
                override_redirect,
            });

            let label = known_titles
                .get(&win)
                .cloned()
                .unwrap_or_else(|| format!("Window {}", format_client_id(win)));

            let mut debug_notes = Vec::new();
            let (capture_status, image) = match (geometry, mapped) {
                (None, _) => (
                    VisualCaptureStatus::Unavailable {
                        reason: "window geometry unavailable (window may have closed)".to_owned(),
                    },
                    None,
                ),
                (Some(_), Some(false)) => (
                    VisualCaptureStatus::Unavailable {
                        reason: "window is unmapped / off-screen (no viewable pixels)".to_owned(),
                    },
                    None,
                ),
                (Some(g), _) => match check_capture_limits(g.width, g.height, config) {
                    Err(limit_reason) => (
                        VisualCaptureStatus::SkippedLimit {
                            reason: limit_reason,
                        },
                        None,
                    ),
                    Ok(()) => {
                        let mut captured: Option<(CaptureMethod, CapturedImage)> = None;

                        // Prefer XComposite backing pixmap when available so occluded windows capture cleanly.
                        if has_composite {
                            if let Ok(backing_pix) = conn.generate_id() {
                                if conn
                                    .composite_name_window_pixmap(win, backing_pix)
                                    .ok()
                                    .and_then(|c| c.check().ok())
                                    .is_some()
                                {
                                    match capture_drawable_rgba(
                                        conn,
                                        backing_pix,
                                        g.width,
                                        g.height,
                                        g.depth,
                                        visual_id,
                                    ) {
                                        Ok(img) => {
                                            captured =
                                                Some((CaptureMethod::CompositeBackingPixmap, img));
                                        }
                                        Err(e) => {
                                            debug_notes.push(format!(
                                                "XComposite backing capture fallback: {e}"
                                            ));
                                        }
                                    }
                                    let _ = conn.free_pixmap(backing_pix);
                                }
                            }
                        }

                        if captured.is_none() {
                            match capture_drawable_rgba(
                                conn, win, g.width, g.height, g.depth, visual_id,
                            ) {
                                Ok(img) => {
                                    captured = Some((CaptureMethod::DirectWindowGetImage, img));
                                }
                                Err(e) => {
                                    debug_notes.push(format!("direct GetImage failed: {e}"));
                                }
                            }
                        }

                        match captured {
                            Some((method, img)) => (
                                VisualCaptureStatus::Captured {
                                    method,
                                    latency_us: u64::try_from(elem_start.elapsed().as_micros())
                                        .unwrap_or(u64::MAX),
                                },
                                Some(img),
                            ),
                            None => (
                                VisualCaptureStatus::Unavailable {
                                    reason: "could not read window pixels (occluded, unmapped, or BadMatch)"
                                        .to_owned(),
                                },
                                None,
                            ),
                        }
                    }
                },
            };

            elements.push(VisualElementEntry {
                xid: win,
                resource_kind: ResourceKind::Window,
                title_or_label: label,
                parent_xid: parent,
                geometry,
                server_bytes: None,
                capture_status,
                image,
                leak_state: ElementLeakState::FirstSeen,
                first_seen_at: timestamp.clone(),
                age_seconds: 0,
                duplicate_group_id: None,
                duplicate_count: 1,
                debug_notes,
            });
        }
    }

    // 2. Enumerate individual XIDs via XRes v1.2 QueryResourceBytes (Pixmaps, Cursors, Pictures, etc.).
    //    This works EVEN for offscreen Pixmaps and post-exit OrphanedLeak RetainPermanent Pixmaps!
    if has_xres_1_2 {
        let spec = ResourceIdSpec {
            resource: 0,
            type_: 0,
        };
        match conn
            .res_query_resource_bytes(client_id, &[spec])
            .ok()
            .and_then(|c| c.reply().ok())
        {
            Some(reply) => {
                for size_val in reply.sizes {
                    if elements.len() >= config.max_elements {
                        warnings.push(format!(
                            "reached max_elements cap ({}); remaining server XIDs omitted",
                            config.max_elements
                        ));
                        break;
                    }
                    let xid = size_val.size.spec.resource;
                    if xid == 0 || !seen_xids.insert(xid) {
                        continue;
                    }
                    let kind = atom_to_resource_kind(conn, size_val.size.spec.type_);
                    let server_bytes = Some(u64::from(size_val.size.bytes));

                    match kind {
                        ResourceKind::Pixmap if config.include_pixmaps => {
                            let elem_start = Instant::now();
                            let geom_reply =
                                conn.get_geometry(xid).ok().and_then(|c| c.reply().ok());
                            let geometry = geom_reply.as_ref().map(|g| ElementGeometry {
                                x: g.x,
                                y: g.y,
                                width: g.width,
                                height: g.height,
                                depth: g.depth,
                                mapped: None,
                                override_redirect: None,
                            });
                            let mut debug_notes = Vec::new();
                            let (capture_status, image) = match geometry {
                                None => (
                                    VisualCaptureStatus::Unavailable {
                                        reason: "Pixmap geometry unavailable (may have been freed)"
                                            .to_owned(),
                                    },
                                    None,
                                ),
                                Some(g) => match check_capture_limits(g.width, g.height, config) {
                                    Err(limit_reason) => (
                                        VisualCaptureStatus::SkippedLimit {
                                            reason: limit_reason,
                                        },
                                        None,
                                    ),
                                    Ok(()) => match capture_drawable_rgba(
                                        conn, xid, g.width, g.height, g.depth, None,
                                    ) {
                                        Ok(img) => (
                                            VisualCaptureStatus::Captured {
                                                method: CaptureMethod::PixmapGetImage,
                                                latency_us: u64::try_from(
                                                    elem_start.elapsed().as_micros(),
                                                )
                                                .unwrap_or(u64::MAX),
                                            },
                                            Some(img),
                                        ),
                                        Err(err) => {
                                            debug_notes.push(format!("Pixmap GetImage: {err}"));
                                            (
                                                VisualCaptureStatus::Unavailable {
                                                    reason: format!(
                                                        "could not read Pixmap pixels: {err}"
                                                    ),
                                                },
                                                None,
                                            )
                                        }
                                    },
                                },
                            };

                            elements.push(VisualElementEntry {
                                xid,
                                resource_kind: ResourceKind::Pixmap,
                                title_or_label: format!("Pixmap {}", format_client_id(xid)),
                                parent_xid: None,
                                geometry,
                                server_bytes,
                                capture_status,
                                image,
                                leak_state: ElementLeakState::FirstSeen,
                                first_seen_at: timestamp.clone(),
                                age_seconds: 0,
                                duplicate_group_id: None,
                                duplicate_count: 1,
                                debug_notes,
                            });
                        }
                        other if config.include_opaque_metadata => {
                            let reason = match other {
                                ResourceKind::Cursor => {
                                    "X11 protocol does not expose pixel readback for inactive Cursor XIDs (active screen cursor is captured via XFixes when available)"
                                        .to_owned()
                                }
                                _ => format!(
                                    "{} is a non-pixel X11 server resource object (metadata & leak tracking available)",
                                    other.as_str()
                                ),
                            };
                            elements.push(VisualElementEntry {
                                xid,
                                resource_kind: other.clone(),
                                title_or_label: format!(
                                    "{} {}",
                                    other.as_str(),
                                    format_client_id(xid)
                                ),
                                parent_xid: None,
                                geometry: None,
                                server_bytes,
                                capture_status: VisualCaptureStatus::OpaqueProtocolObject {
                                    reason,
                                },
                                image: None,
                                leak_state: ElementLeakState::FirstSeen,
                                first_seen_at: timestamp.clone(),
                                age_seconds: 0,
                                duplicate_group_id: None,
                                duplicate_count: 1,
                                debug_notes: Vec::new(),
                            });
                        }
                        _ => {}
                    }
                }
            }
            None => {
                warnings.push(
                    "XRes QueryResourceBytes did not return individual XIDs for this client"
                        .to_owned(),
                );
            }
        }
    } else {
        warnings.push(
            "XRes v1.2 unavailable (only v1.0): offscreen Pixmap/Cursor XID enumeration skipped"
                .to_owned(),
        );
    }

    // 3. Optional active cursor image via XFixes (gives 1:1 RGBA + hotspot).
    if config.include_active_cursor && has_xfixes && elements.len() < config.max_elements {
        let cursor_start = Instant::now();
        if let Ok(cookie) = conn.xfixes_get_cursor_image() {
            if let Ok(reply) = cookie.reply() {
                if reply.width > 0 && reply.height > 0 {
                    if let Ok(img) = decode_xfixes_cursor_argb_to_rgba(
                        reply.width,
                        reply.height,
                        &reply.cursor_image,
                        (reply.xhot, reply.yhot),
                    ) {
                        let cursor_xid = reply.cursor_serial;
                        elements.push(VisualElementEntry {
                            xid: cursor_xid,
                            resource_kind: ResourceKind::Cursor,
                            title_or_label: format!(
                                "Active Screen Cursor ({}x{}, hotspot {},{})",
                                reply.width, reply.height, reply.xhot, reply.yhot
                            ),
                            parent_xid: None,
                            geometry: Some(ElementGeometry {
                                x: reply.x,
                                y: reply.y,
                                width: reply.width,
                                height: reply.height,
                                depth: 32,
                                mapped: Some(true),
                                override_redirect: None,
                            }),
                            server_bytes: Some(img.pixel_summary.estimated_raw_bytes as u64),
                            capture_status: VisualCaptureStatus::Captured {
                                method: CaptureMethod::XFixesActiveCursor,
                                latency_us: u64::try_from(cursor_start.elapsed().as_micros())
                                    .unwrap_or(u64::MAX),
                            },
                            image: Some(img),
                            leak_state: ElementLeakState::FirstSeen,
                            first_seen_at: timestamp.clone(),
                            age_seconds: 0,
                            duplicate_group_id: None,
                            duplicate_count: 1,
                            debug_notes: vec![
                                "Captured via XFixesGetCursorImage (global active cursor)"
                                    .to_owned(),
                            ],
                        });
                    }
                }
            }
        }
    }

    // 4. Attribute leak states, filter if requested, cluster duplicate leaked visuals, and sort!
    tracker.attribute_elements(
        client_id,
        client_summary.leak_status,
        &timestamp,
        elapsed_secs,
        &mut elements,
    );

    if config.only_leaking {
        elements.retain(|el| el.leak_state.is_leaking_or_new());
    }

    let duplicate_clusters = cluster_duplicate_visuals(&mut elements);

    // Sort: OrphanedLeak & SuspectedLeak first, then captured pixel elements, then largest bytes, then XID.
    elements.sort_by(|a, b| {
        a.leak_state
            .cmp(&b.leak_state)
            .then_with(|| {
                b.capture_status
                    .is_captured()
                    .cmp(&a.capture_status.is_captured())
            })
            .then_with(|| {
                b.server_bytes
                    .unwrap_or(0)
                    .cmp(&a.server_bytes.unwrap_or(0))
            })
            .then_with(|| a.xid.cmp(&b.xid))
    });

    let mut stats = VisualCaptureStats {
        total_duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        total_elements: elements.len(),
        has_composite,
        has_xfixes,
        has_xres_1_2,
        ..VisualCaptureStats::default()
    };
    for el in &elements {
        match el.capture_status {
            VisualCaptureStatus::Captured { .. } => stats.captured_pixel_elements += 1,
            VisualCaptureStatus::OpaqueProtocolObject { .. } => stats.opaque_elements += 1,
            VisualCaptureStatus::SkippedLimit { .. } => stats.skipped_limit_elements += 1,
            VisualCaptureStatus::Unavailable { .. } => stats.unavailable_elements += 1,
        }
        if el.leak_state.is_leaking_or_new() {
            stats.leaking_or_new_elements += 1;
        }
        if el.leak_state == ElementLeakState::OrphanedLeak {
            stats.orphaned_elements += 1;
        }
    }

    ClientVisualSnapshot {
        timestamp,
        client_id,
        pid: client_summary.pid,
        app_name: client_summary.app_name.clone(),
        client_leak_status: client_summary.leak_status,
        elements,
        duplicate_clusters,
        capture_stats: stats,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_zpixmap_supports_32_24_16_8_and_1_bit_formats() {
        // 32-bit little-endian BGRA (depth 32)
        let raw32 = vec![0x11, 0x22, 0x33, 0x80, 0x44, 0x55, 0x66, 0xFF];
        let layout32 = ZPixmapLayout {
            width: 2,
            height: 1,
            depth: 32,
            bits_per_pixel: 32,
            scanline_pad: 32,
            msb_first: false,
            red_mask: 0x00FF_0000,
            green_mask: 0x0000_FF00,
            blue_mask: 0x0000_00FF,
        };
        let rgba32 = decode_zpixmap_to_rgba(&raw32, &layout32).unwrap();
        assert_eq!(rgba32, vec![0x33, 0x22, 0x11, 0x80, 0x66, 0x55, 0x44, 0xFF]);

        // 24-bit packed BGR (depth 24, 1 pixel padded to 32-bit scanline)
        let raw24 = vec![0x10, 0x20, 0x30, 0x00];
        let layout24 = ZPixmapLayout {
            width: 1,
            height: 1,
            depth: 24,
            bits_per_pixel: 24,
            scanline_pad: 32,
            msb_first: false,
            red_mask: 0x00FF_0000,
            green_mask: 0x0000_FF00,
            blue_mask: 0x0000_00FF,
        };
        let rgba24 = decode_zpixmap_to_rgba(&raw24, &layout24).unwrap();
        assert_eq!(rgba24, vec![0x30, 0x20, 0x10, 255]);

        // 16-bit RGB565 pure red (0xF800) little-endian -> [0x00, 0xF8]
        let raw16 = vec![0x00, 0xF8, 0x00, 0x00];
        let layout16 = ZPixmapLayout {
            width: 1,
            height: 1,
            depth: 16,
            bits_per_pixel: 16,
            scanline_pad: 32,
            msb_first: false,
            red_mask: 0xF800,
            green_mask: 0x07E0,
            blue_mask: 0x001F,
        };
        let rgba16 = decode_zpixmap_to_rgba(&raw16, &layout16).unwrap();
        assert_eq!(rgba16, vec![255, 0, 0, 255]);

        // 8-bit grayscale
        let raw8 = vec![128, 0, 0, 0];
        let layout8 = ZPixmapLayout {
            width: 1,
            height: 1,
            depth: 8,
            bits_per_pixel: 8,
            scanline_pad: 32,
            msb_first: false,
            red_mask: 0,
            green_mask: 0,
            blue_mask: 0,
        };
        let rgba8 = decode_zpixmap_to_rgba(&raw8, &layout8).unwrap();
        assert_eq!(rgba8, vec![128, 128, 128, 255]);

        // 1-bit monochrome LSBFirst: 0b0000_0101 -> px0=1, px1=0, px2=1
        let raw1 = vec![0b0000_0101, 0, 0, 0];
        let layout1 = ZPixmapLayout {
            width: 3,
            height: 1,
            depth: 1,
            bits_per_pixel: 1,
            scanline_pad: 32,
            msb_first: false,
            red_mask: 0,
            green_mask: 0,
            blue_mask: 0,
        };
        let rgba1 = decode_zpixmap_to_rgba(&raw1, &layout1).unwrap();
        assert_eq!(
            rgba1,
            vec![255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255]
        );

        // Truncated buffer must return Err without panicking.
        assert!(decode_zpixmap_to_rgba(&[1, 2], &layout32).is_err());
    }

    #[test]
    fn xfixes_cursor_unpremultiplies_alpha_and_preserves_hotspot() {
        // 2x1 cursor: pixel 0 = transparent (0x00000000), pixel 1 = 50% alpha red (a=128, pr=128 -> r=255)
        let argb = [0x0000_0000u32, 0x8080_0000u32];
        let img = decode_xfixes_cursor_argb_to_rgba(2, 1, &argb, (1, 0)).unwrap();
        assert_eq!(img.hotspot, Some((1, 0)));
        assert_eq!(img.pixel_at(0, 0), Some([0, 0, 0, 0]));
        assert_eq!(img.pixel_at(1, 0), Some([255, 0, 0, 128]));
        assert_eq!(img.pixel_summary.non_transparent_pixels, 1);
        assert!(!img.pixel_summary.is_fully_transparent);
    }

    #[test]
    fn encode_rgba_to_png_produces_valid_png_chunks_and_checksums() {
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255, // row 0
            0, 0, 255, 255, 255, 255, 255, 128, // row 1
        ];
        let png = encode_rgba_to_png(2, 2, &rgba).unwrap();
        // PNG signature
        assert_eq!(
            &png[0..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
        );
        // IHDR chunk length = 13, type = "IHDR"
        assert_eq!(&png[8..12], &13u32.to_be_bytes());
        assert_eq!(&png[12..16], b"IHDR");
        // Ends with IEND chunk (length 0, "IEND", CRC 0xAE426082)
        let tail = &png[png.len() - 12..];
        assert_eq!(&tail[0..4], &0u32.to_be_bytes());
        assert_eq!(&tail[4..8], b"IEND");
        assert_eq!(&tail[8..12], &0xAE42_6082u32.to_be_bytes());
    }

    #[test]
    fn leak_tracker_and_duplicate_clustering_detect_leaking_and_orphaned_elements() {
        let img_dup =
            CapturedImage::from_rgba(2, 2, [[220u8, 48, 48, 255]; 4].concat(), None).unwrap();
        let make_elem = |xid: u32, img: Option<CapturedImage>| VisualElementEntry {
            xid,
            resource_kind: ResourceKind::Pixmap,
            title_or_label: format!("Pixmap 0x{xid:08x}"),
            parent_xid: None,
            geometry: Some(ElementGeometry {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
                depth: 32,
                mapped: None,
                override_redirect: None,
            }),
            server_bytes: Some(16),
            capture_status: VisualCaptureStatus::Captured {
                method: CaptureMethod::PixmapGetImage,
                latency_us: 100,
            },
            image: img,
            leak_state: ElementLeakState::FirstSeen,
            first_seen_at: "2026-12-26 21:00:00".to_owned(),
            age_seconds: 0,
            duplicate_group_id: None,
            duplicate_count: 1,
            debug_notes: Vec::new(),
        };

        let mut tracker = ElementLeakTracker::new();
        // Initial baseline capture: XID 0x1 is baseline.
        let mut snap1 = vec![make_elem(0x0040_0001, Some(img_dup.clone()))];
        tracker.attribute_elements(
            0x0040_0000,
            LeakStatus::Ok,
            "2026-12-26 21:00:00",
            0,
            &mut snap1,
        );
        assert_eq!(snap1[0].leak_state, ElementLeakState::Baseline);

        // Second capture: two identical newly leaked Pixmaps appear while client is SuspectedLeak!
        let mut snap2 = vec![
            make_elem(0x0040_0001, Some(img_dup.clone())),
            make_elem(0x0040_0002, Some(img_dup.clone())),
            make_elem(0x0040_0003, Some(img_dup.clone())),
        ];
        tracker.attribute_elements(
            0x0040_0000,
            LeakStatus::SuspectedLeak,
            "2026-12-26 21:00:10",
            10,
            &mut snap2,
        );
        assert_eq!(snap2[0].leak_state, ElementLeakState::Baseline);
        assert_eq!(snap2[1].leak_state, ElementLeakState::SuspectedLeak);
        assert_eq!(snap2[2].leak_state, ElementLeakState::SuspectedLeak);

        let clusters = cluster_duplicate_visuals(&mut snap2);
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].element_xids.len(), 3);
        assert_eq!(clusters[0].leaking_count, 2);
        assert_eq!(clusters[0].total_bytes, 48);

        // Third capture after process exit -> OrphanedLeak marks ALL remaining elements orphaned!
        tracker.attribute_elements(
            0x0040_0000,
            LeakStatus::OrphanedLeak,
            "2026-12-26 21:00:20",
            20,
            &mut snap2,
        );
        assert!(snap2
            .iter()
            .all(|e| e.leak_state == ElementLeakState::OrphanedLeak));
    }
}
