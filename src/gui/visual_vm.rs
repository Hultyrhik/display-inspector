//! Pure ViewModel (`VisualTabState`) of the `AppWatch` → `Visual Elements` sub-tab (Task 029).
//!
//! Strictly decoupled from `egui` painting so filtering, sorting, duplicate grouping,
//! lightbox navigation, pixel probing, zoom maths, and texture-cache eviction are unit-tested.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use display_inspector_core::{
    format_bytes_compact, format_client_id, CapturedImage, ClientVisualSnapshot, ElementLeakState,
    Language, ResourceKind, VisualCaptureStatus, VisualElementEntry,
};

/// Maximum number of simultaneously live GPU textures kept by the gallery/lightbox.
pub const TEXTURE_CACHE_CAPACITY: usize = 80;

/// Zoom limits for the lightbox.
pub const MIN_SCALE: f32 = 0.1;
pub const MAX_SCALE: f32 = 32.0;

/// Debug-friendly wrapper around an uploaded `egui` texture (freed on drop).
#[derive(Clone)]
pub struct GpuTexture(pub egui::TextureHandle);

impl std::fmt::Debug for GpuTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GpuTexture({:?})", self.0.id())
    }
}

/// Returns the RU/EN variant for ad-hoc GUI strings.
#[must_use]
pub const fn tr(lang: Language, en: &'static str, ru: &'static str) -> &'static str {
    match lang {
        Language::En => en,
        Language::Ru => ru,
    }
}

/// Quick filter pills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VisualFilter {
    #[default]
    All,
    Leaking,
    Orphaned,
    Windows,
    Pixmaps,
    Cursors,
    Other,
}

/// Gallery sort order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VisualSort {
    #[default]
    LeaksFirst,
    Size,
    Age,
    Resolution,
    Xid,
}

/// Lightbox zoom mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoomMode {
    /// Strict 1:1 (default).
    Native,
    /// Fit into the viewport.
    Fit,
    /// Explicit scale factor.
    Scale(f32),
}

/// Lightbox transparency background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundMode {
    #[default]
    Checker,
    Dark,
    Light,
}

/// Per-filter counters for the pills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VisualCounts {
    pub all: usize,
    pub leaking: usize,
    pub orphaned: usize,
    pub windows: usize,
    pub pixmaps: usize,
    pub cursors: usize,
    pub other: usize,
}

/// One gallery row: a single element or a collapsed group of duplicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GalleryRow {
    Single(usize),
    Group { key: u64, indices: Vec<usize> },
}

/// Spotlight summary for leaking / orphaned elements.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LeakSpotlight {
    pub leaking: usize,
    pub orphaned: usize,
    pub leaked_bytes: u64,
    /// Top duplicate clusters as `(representative xid, count, total bytes, width, height)`.
    pub top_clusters: Vec<(u32, usize, u64, u32, u32)>,
}

/// Small insertion-ordered bounded cache (FIFO eviction) used for GPU textures.
#[derive(Debug, Clone)]
pub struct BoundedCache<V> {
    capacity: usize,
    order: VecDeque<u32>,
    items: std::collections::HashMap<u32, V>,
}

impl<V> BoundedCache<V> {
    /// Creates a cache holding at most `capacity` (min 1) entries.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            order: VecDeque::new(),
            items: std::collections::HashMap::new(),
        }
    }

    #[must_use]
    pub fn get(&self, key: u32) -> Option<&V> {
        self.items.get(&key)
    }

    /// Inserts a value, evicting the oldest entries beyond capacity.
    pub fn insert(&mut self, key: u32, value: V) {
        if self.items.insert(key, value).is_none() {
            self.order.push_back(key);
        }
        while self.items.len() > self.capacity {
            if let Some(old) = self.order.pop_front() {
                self.items.remove(&old);
            } else {
                break;
            }
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.order.clear();
    }

    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Full UI state of the visual sub-tab.
#[derive(Debug, Clone)]
pub struct VisualTabState<V = ()> {
    pub snapshot: Option<Arc<ClientVisualSnapshot>>,
    pub capture_pending: bool,
    pub last_capture_at: Option<std::time::Instant>,
    pub auto_capture: bool,
    pub filter: VisualFilter,
    pub sort: VisualSort,
    pub search: String,
    pub group_duplicates: bool,
    pub expanded_groups: BTreeSet<u64>,
    pub selected_xid: Option<u32>,
    pub zoom: ZoomMode,
    pub background: BackgroundMode,
    pub show_pixel_grid: bool,
    pub textures: BoundedCache<V>,
}

impl<V> Default for VisualTabState<V> {
    fn default() -> Self {
        Self {
            snapshot: None,
            capture_pending: false,
            last_capture_at: None,
            auto_capture: false,
            filter: VisualFilter::All,
            sort: VisualSort::LeaksFirst,
            search: String::new(),
            group_duplicates: true,
            expanded_groups: BTreeSet::new(),
            selected_xid: None,
            zoom: ZoomMode::Native,
            background: BackgroundMode::Checker,
            show_pixel_grid: false,
            textures: BoundedCache::new(TEXTURE_CACHE_CAPACITY),
        }
    }
}

impl<V> VisualTabState<V> {
    /// Drops all GPU textures (sub-tab closed / client changed / new snapshot).
    pub fn clear_textures(&mut self) {
        self.textures.clear();
    }

    /// Full reset when the watched client changes or watch mode ends.
    pub fn reset_for_client(&mut self) {
        self.snapshot = None;
        self.capture_pending = false;
        self.last_capture_at = None;
        self.selected_xid = None;
        self.expanded_groups.clear();
        self.clear_textures();
    }

    /// Installs a freshly captured snapshot, evicting stale textures.
    pub fn set_snapshot(&mut self, snap: Arc<ClientVisualSnapshot>) {
        self.clear_textures();
        self.capture_pending = false;
        if let Some(xid) = self.selected_xid {
            if !snap.elements.iter().any(|e| e.xid == xid) {
                self.selected_xid = None;
            }
        }
        self.snapshot = Some(snap);
    }

    /// Per-filter counters.
    #[must_use]
    pub fn counts(&self) -> VisualCounts {
        let mut c = VisualCounts::default();
        let Some(snap) = &self.snapshot else {
            return c;
        };
        for e in &snap.elements {
            c.all += 1;
            if e.leak_state.is_leaking_or_new() {
                c.leaking += 1;
            }
            if e.leak_state == ElementLeakState::OrphanedLeak {
                c.orphaned += 1;
            }
            match e.resource_kind {
                ResourceKind::Window => c.windows += 1,
                ResourceKind::Pixmap => c.pixmaps += 1,
                ResourceKind::Cursor => c.cursors += 1,
                _ => c.other += 1,
            }
        }
        c
    }

    fn matches(&self, e: &VisualElementEntry) -> bool {
        let ok = match self.filter {
            VisualFilter::All => true,
            VisualFilter::Leaking => e.leak_state.is_leaking_or_new(),
            VisualFilter::Orphaned => e.leak_state == ElementLeakState::OrphanedLeak,
            VisualFilter::Windows => e.resource_kind == ResourceKind::Window,
            VisualFilter::Pixmaps => e.resource_kind == ResourceKind::Pixmap,
            VisualFilter::Cursors => e.resource_kind == ResourceKind::Cursor,
            VisualFilter::Other => !matches!(
                e.resource_kind,
                ResourceKind::Window | ResourceKind::Pixmap | ResourceKind::Cursor
            ),
        };
        if !ok {
            return false;
        }
        let q = self.search.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let method = match &e.capture_status {
            VisualCaptureStatus::Captured { method, .. } => method.as_str().to_lowercase(),
            _ => String::new(),
        };
        format_client_id(e.xid).contains(&q)
            || format!("{:x}", e.xid).contains(q.trim_start_matches("0x"))
            || e.title_or_label.to_lowercase().contains(&q)
            || e.resource_kind.as_str().to_lowercase().contains(&q)
            || method.contains(&q)
    }

    /// Indices into `snapshot.elements` that pass filter + search, in sort order.
    #[must_use]
    pub fn visible_indices(&self) -> Vec<usize> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        let mut idx: Vec<usize> = snap
            .elements
            .iter()
            .enumerate()
            .filter(|(_, e)| self.matches(e))
            .map(|(i, _)| i)
            .collect();
        let area = |e: &VisualElementEntry| {
            e.geometry
                .map_or(0_u64, |g| u64::from(g.width) * u64::from(g.height))
        };
        idx.sort_by(|&a, &b| {
            let (ea, eb) = (&snap.elements[a], &snap.elements[b]);
            let primary = match self.sort {
                VisualSort::LeaksFirst => ea.leak_state.cmp(&eb.leak_state).then(
                    eb.server_bytes
                        .unwrap_or(0)
                        .cmp(&ea.server_bytes.unwrap_or(0)),
                ),
                VisualSort::Size => eb
                    .server_bytes
                    .unwrap_or(0)
                    .cmp(&ea.server_bytes.unwrap_or(0)),
                VisualSort::Age => ea.age_seconds.cmp(&eb.age_seconds),
                VisualSort::Resolution => area(eb).cmp(&area(ea)),
                VisualSort::Xid => ea.xid.cmp(&eb.xid),
            };
            primary.then(ea.xid.cmp(&eb.xid))
        });
        idx
    }

    /// Gallery rows with optional grouping of duplicate leaking elements.
    #[must_use]
    pub fn gallery_rows(&self) -> Vec<GalleryRow> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        let visible = self.visible_indices();
        if !self.group_duplicates {
            return visible.into_iter().map(GalleryRow::Single).collect();
        }
        let mut rows: Vec<GalleryRow> = Vec::new();
        for i in visible {
            let e = &snap.elements[i];
            match e.duplicate_group_id {
                Some(key) if e.duplicate_count > 1 => {
                    let existing = rows.iter_mut().find_map(|r| match r {
                        GalleryRow::Group { key: k, indices } if *k == key => Some(indices),
                        _ => None,
                    });
                    if let Some(indices) = existing {
                        indices.push(i);
                    } else {
                        rows.push(GalleryRow::Group {
                            key,
                            indices: vec![i],
                        });
                    }
                }
                _ => rows.push(GalleryRow::Single(i)),
            }
        }
        // Single-member groups (others filtered out) degrade to plain cards.
        rows.into_iter()
            .map(|r| match r {
                GalleryRow::Group { indices, .. } if indices.len() == 1 => {
                    GalleryRow::Single(indices[0])
                }
                other => other,
            })
            .collect()
    }

    pub fn toggle_group(&mut self, key: u64) {
        if !self.expanded_groups.remove(&key) {
            self.expanded_groups.insert(key);
        }
    }

    /// Opens the lightbox for `xid`.
    pub fn open(&mut self, xid: u32) {
        self.selected_xid = Some(xid);
        self.zoom = ZoomMode::Native;
    }

    pub fn close(&mut self) {
        self.selected_xid = None;
        self.clear_textures();
    }

    /// The currently opened lightbox element.
    #[must_use]
    pub fn selected_entry(&self) -> Option<&VisualElementEntry> {
        let xid = self.selected_xid?;
        self.snapshot
            .as_ref()?
            .elements
            .iter()
            .find(|e| e.xid == xid)
    }

    /// Moves the lightbox selection by `delta` within the current filter (wraps around).
    pub fn navigate(&mut self, delta: isize) {
        let Some(snap) = self.snapshot.clone() else {
            return;
        };
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let cur = self
            .selected_xid
            .and_then(|x| visible.iter().position(|&i| snap.elements[i].xid == x));
        let len = visible.len() as isize;
        let next = match cur {
            Some(p) => (p as isize + delta).rem_euclid(len),
            None => 0,
        };
        #[allow(clippy::cast_sign_loss)]
        let i = visible[next as usize];
        self.selected_xid = Some(snap.elements[i].xid);
    }

    /// Leak spotlight summary.
    #[must_use]
    pub fn spotlight(&self) -> LeakSpotlight {
        let Some(snap) = &self.snapshot else {
            return LeakSpotlight::default();
        };
        let mut s = LeakSpotlight::default();
        for e in &snap.elements {
            if e.leak_state.is_leaking_or_new() {
                s.leaking += 1;
                s.leaked_bytes += e.server_bytes.unwrap_or(0);
            }
            if e.leak_state == ElementLeakState::OrphanedLeak {
                s.orphaned += 1;
            }
        }
        let mut clusters: Vec<_> = snap
            .duplicate_clusters
            .iter()
            .filter(|c| c.leaking_count > 0 && c.element_xids.len() > 1)
            .collect();
        clusters.sort_by_key(|a| std::cmp::Reverse(a.total_bytes));
        s.top_clusters = clusters
            .into_iter()
            .take(3)
            .filter_map(|c| {
                Some((
                    *c.element_xids.first()?,
                    c.element_xids.len(),
                    c.total_bytes,
                    c.width,
                    c.height,
                ))
            })
            .collect();
        s
    }
}

/// Effective scale for the lightbox given the zoom mode and viewport.
#[must_use]
pub fn effective_scale(mode: ZoomMode, img_w: u32, img_h: u32, avail_w: f32, avail_h: f32) -> f32 {
    match mode {
        ZoomMode::Native => 1.0,
        ZoomMode::Scale(s) => s.clamp(MIN_SCALE, MAX_SCALE),
        ZoomMode::Fit => {
            if img_w == 0 || img_h == 0 || avail_w <= 0.0 || avail_h <= 0.0 {
                return 1.0;
            }
            let sx = avail_w / img_w as f32;
            let sy = avail_h / img_h as f32;
            sx.min(sy).clamp(MIN_SCALE, 8.0)
        }
    }
}

/// Maps an offset (in screen px) inside the drawn image rect to a source pixel + RGBA.
#[must_use]
pub fn probe_pixel(
    img: &CapturedImage,
    dx: f32,
    dy: f32,
    scale: f32,
) -> Option<(u32, u32, [u8; 4])> {
    if dx < 0.0 || dy < 0.0 || scale <= 0.0 {
        return None;
    }
    let (x, y) = ((dx / scale).floor() as u32, (dy / scale).floor() as u32);
    img.pixel_at(x, y).map(|p| (x, y, p))
}

/// `#RRGGBBAA`.
#[must_use]
pub fn rgba_hex(p: [u8; 4]) -> String {
    format!("#{:02X}{:02X}{:02X}{:02X}", p[0], p[1], p[2], p[3])
}

/// Honest one-line explanation for elements without pixels.
#[must_use]
pub fn opaque_explanation(e: &VisualElementEntry, lang: Language) -> String {
    match &e.capture_status {
        VisualCaptureStatus::Captured { .. } => String::new(),
        VisualCaptureStatus::OpaqueProtocolObject { reason } => format!(
            "{} {reason}",
            tr(
                lang,
                "X11 does not expose pixels for this object:",
                "X11 не отдаёт пиксели этого объекта:"
            )
        ),
        VisualCaptureStatus::SkippedLimit { reason } => format!(
            "{} {reason}",
            tr(
                lang,
                "Skipped by safety limit:",
                "Пропущено лимитом безопасности:"
            )
        ),
        VisualCaptureStatus::Unavailable { reason } => {
            format!("{} {reason}", tr(lang, "Unavailable:", "Недоступно:"))
        }
    }
}

/// Multi-line debug text for the side panel / clipboard.
#[must_use]
pub fn element_debug_text(e: &VisualElementEntry, snap: &ClientVisualSnapshot) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = writeln!(s, "XID: {}", format_client_id(e.xid));
    let _ = writeln!(s, "Kind: {}", e.resource_kind.as_str());
    let _ = writeln!(
        s,
        "Owner: {} (PID {}, client {})",
        snap.app_name,
        snap.pid.map_or_else(|| "?".to_owned(), |p| p.to_string()),
        format_client_id(snap.client_id)
    );
    let _ = writeln!(
        s,
        "Leak: {} (first seen {}, age {}s)",
        e.leak_state.as_str(),
        e.first_seen_at,
        e.age_seconds
    );
    if e.duplicate_count > 1 {
        let _ = writeln!(s, "Duplicates: x{}", e.duplicate_count);
    }
    if let Some(g) = e.geometry {
        let _ = writeln!(
            s,
            "Geometry: ({}, {}, {}x{}) depth {}",
            g.x, g.y, g.width, g.height, g.depth
        );
    }
    if let Some(b) = e.server_bytes {
        let _ = writeln!(s, "Server bytes: {}", format_bytes_compact(b));
    }
    match &e.capture_status {
        VisualCaptureStatus::Captured { method, latency_us } => {
            let _ = writeln!(s, "Capture: {} ({latency_us} µs)", method.as_str());
        }
        other => {
            let _ = writeln!(s, "Capture: {}", other.badge());
        }
    }
    if let Some(img) = &e.image {
        let _ = writeln!(s, "Content hash: {:016x}", img.content_hash);
        let _ = writeln!(s, "Content: {}", describe_pixels(img));
        if let Some((x, y)) = img.hotspot {
            let _ = writeln!(s, "Hotspot: ({x}, {y})");
        }
    }
    for n in &e.debug_notes {
        let _ = writeln!(s, "Note: {n}");
    }
    s
}

/// `fully transparent` / `solid color` / `% opaque`.
#[must_use]
pub fn describe_pixels(img: &CapturedImage) -> String {
    let ps = &img.pixel_summary;
    if ps.is_fully_transparent {
        return "fully transparent".to_owned();
    }
    if let Some(c) = ps.solid_color {
        return format!("solid color {}", rgba_hex(c));
    }
    let total = u64::from(img.width) * u64::from(img.height);
    let pct = if total == 0 {
        0.0
    } else {
        ps.non_transparent_pixels as f64 * 100.0 / total as f64
    };
    format!("{pct:.1}% non-transparent pixels")
}

#[cfg(test)]
mod tests {
    use super::*;
    use display_inspector_core::{CaptureMethod, ElementGeometry, LeakStatus, VisualCaptureStats};

    fn img(w: u32, h: u32, px: [u8; 4]) -> CapturedImage {
        let rgba = px.repeat((w * h) as usize);
        CapturedImage::from_rgba(w, h, rgba, None).unwrap()
    }

    fn entry(
        xid: u32,
        kind: ResourceKind,
        leak: ElementLeakState,
        bytes: u64,
    ) -> VisualElementEntry {
        VisualElementEntry {
            xid,
            resource_kind: kind,
            title_or_label: format!("el{xid}"),
            parent_xid: None,
            geometry: Some(ElementGeometry {
                x: 0,
                y: 0,
                width: 4,
                height: 2,
                depth: 24,
                mapped: None,
                override_redirect: None,
            }),
            server_bytes: Some(bytes),
            capture_status: VisualCaptureStatus::Captured {
                method: CaptureMethod::PixmapGetImage,
                latency_us: 5,
            },
            image: Some(img(4, 2, [1, 2, 3, 255])),
            leak_state: leak,
            first_seen_at: "t".into(),
            age_seconds: u64::from(xid),
            duplicate_group_id: None,
            duplicate_count: 1,
            debug_notes: vec![],
        }
    }

    fn snap(elements: Vec<VisualElementEntry>) -> Arc<ClientVisualSnapshot> {
        Arc::new(ClientVisualSnapshot {
            timestamp: "2026-01-01 00:00:00".into(),
            client_id: 0x400000,
            pid: Some(1),
            app_name: "app".into(),
            client_leak_status: LeakStatus::Ok,
            elements,
            duplicate_clusters: vec![],
            capture_stats: VisualCaptureStats::default(),
            warnings: vec![],
        })
    }

    fn sample() -> VisualTabState {
        let mut st = VisualTabState::default();
        let mut dup1 = entry(
            4,
            ResourceKind::Pixmap,
            ElementLeakState::SuspectedLeak,
            100,
        );
        let mut dup2 = entry(
            5,
            ResourceKind::Pixmap,
            ElementLeakState::SuspectedLeak,
            100,
        );
        dup1.duplicate_group_id = Some(9);
        dup1.duplicate_count = 2;
        dup2.duplicate_group_id = Some(9);
        dup2.duplicate_count = 2;
        st.set_snapshot(snap(vec![
            entry(1, ResourceKind::Window, ElementLeakState::Baseline, 10),
            entry(2, ResourceKind::Cursor, ElementLeakState::OrphanedLeak, 50),
            entry(3, ResourceKind::Gc, ElementLeakState::NewSinceBaseline, 5),
            dup1,
            dup2,
        ]));
        st
    }

    #[test]
    fn counts_and_filters() {
        let mut st = sample();
        let c = st.counts();
        assert_eq!((c.all, c.leaking, c.orphaned), (5, 4, 1));
        assert_eq!((c.windows, c.pixmaps, c.cursors, c.other), (1, 2, 1, 1));
        st.filter = VisualFilter::Orphaned;
        assert_eq!(st.visible_indices(), vec![1]);
        st.filter = VisualFilter::Other;
        assert_eq!(st.visible_indices(), vec![2]);
        st.filter = VisualFilter::Leaking;
        assert_eq!(st.visible_indices().len(), 4);
    }

    #[test]
    fn leaks_first_sort_and_other_sorts() {
        let mut st = sample();
        let v = st.visible_indices();
        assert_eq!(v[0], 1); // orphaned first
        assert_eq!(*v.last().unwrap(), 0); // baseline last
        st.sort = VisualSort::Xid;
        assert_eq!(st.visible_indices(), vec![0, 1, 2, 3, 4]);
        st.sort = VisualSort::Age;
        assert_eq!(st.visible_indices()[0], 0);
        st.sort = VisualSort::Size;
        assert_eq!(st.visible_indices()[0], 3);
    }

    #[test]
    fn search_matches_xid_title_kind() {
        let mut st = sample();
        st.search = "0x00000002".into();
        assert_eq!(st.visible_indices(), vec![1]);
        st.search = "EL3".into();
        assert_eq!(st.visible_indices(), vec![2]);
        st.search = "cursor".into();
        assert_eq!(st.visible_indices(), vec![1]);
        st.search = "nomatch".into();
        assert!(st.visible_indices().is_empty());
    }

    #[test]
    fn duplicate_grouping() {
        let mut st = sample();
        let rows = st.gallery_rows();
        assert!(rows
            .iter()
            .any(|r| matches!(r, GalleryRow::Group { key: 9, indices } if indices.len() == 2)));
        st.group_duplicates = false;
        assert!(st
            .gallery_rows()
            .iter()
            .all(|r| matches!(r, GalleryRow::Single(_))));
        st.group_duplicates = true;
        st.search = "el4".into();
        assert!(st
            .gallery_rows()
            .iter()
            .all(|r| matches!(r, GalleryRow::Single(_))));
        st.toggle_group(9);
        assert!(st.expanded_groups.contains(&9));
        st.toggle_group(9);
        assert!(st.expanded_groups.is_empty());
    }

    #[test]
    fn navigation_wraps_within_filter() {
        let mut st = sample();
        st.filter = VisualFilter::Pixmaps;
        st.open(4);
        st.navigate(1);
        assert_eq!(st.selected_xid, Some(5));
        st.navigate(1);
        assert_eq!(st.selected_xid, Some(4));
        st.navigate(-1);
        assert_eq!(st.selected_xid, Some(5));
        assert_eq!(st.selected_entry().unwrap().xid, 5);
    }

    #[test]
    fn spotlight_totals() {
        let st = sample();
        let s = st.spotlight();
        assert_eq!((s.leaking, s.orphaned, s.leaked_bytes), (4, 1, 255));
    }

    #[test]
    fn zoom_and_probe() {
        assert!(
            (effective_scale(ZoomMode::Native, 100, 50, 10.0, 10.0) - 1.0).abs() < f32::EPSILON
        );
        assert!((effective_scale(ZoomMode::Fit, 100, 50, 50.0, 50.0) - 0.5).abs() < 1e-6);
        assert!((effective_scale(ZoomMode::Scale(100.0), 1, 1, 1.0, 1.0) - MAX_SCALE).abs() < 1e-6);
        let im = img(4, 2, [10, 20, 30, 40]);
        assert_eq!(
            probe_pixel(&im, 5.0, 1.0, 2.0),
            Some((2, 0, [10, 20, 30, 40]))
        );
        assert_eq!(probe_pixel(&im, 8.0, 0.0, 2.0), None);
        assert_eq!(probe_pixel(&im, -1.0, 0.0, 1.0), None);
        assert_eq!(rgba_hex([1, 171, 255, 0]), "#01ABFF00");
    }

    #[test]
    fn texture_cache_evicts_and_clears() {
        let mut c: BoundedCache<u8> = BoundedCache::new(2);
        c.insert(1, 1);
        c.insert(2, 2);
        c.insert(3, 3);
        assert_eq!(c.len(), 2);
        assert!(c.get(1).is_none() && c.get(3).is_some());
        let mut st: VisualTabState<u8> = VisualTabState::default();
        st.textures.insert(1, 1);
        st.set_snapshot(snap(vec![]));
        assert!(st.textures.is_empty());
        st.textures.insert(1, 1);
        st.reset_for_client();
        assert!(st.textures.is_empty() && st.snapshot.is_none());
    }

    #[test]
    fn debug_text_and_explanations() {
        let st = sample();
        let snap = st.snapshot.clone().unwrap();
        let txt = element_debug_text(&snap.elements[1], &snap);
        assert!(txt.contains("0x00000002") && txt.contains("ORPHANED LEAK"));
        let mut e = entry(7, ResourceKind::Gc, ElementLeakState::Baseline, 1);
        e.capture_status = VisualCaptureStatus::OpaqueProtocolObject { reason: "r".into() };
        assert!(opaque_explanation(&e, Language::Ru).contains("не отдаёт"));
        assert!(opaque_explanation(&e, Language::En).contains("does not expose"));
        assert!(describe_pixels(&img(2, 2, [0, 0, 0, 0])).contains("transparent"));
        assert!(describe_pixels(&img(2, 2, [1, 1, 1, 255])).contains("solid"));
    }
}
