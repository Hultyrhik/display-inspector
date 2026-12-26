//! Pure-Rust OS, display-stack, output-pipeline, and data-source provenance inspector.
//!
//! Designed strictly per ADR-001 (zero UI dependencies, `unsafe_code = "deny"`,
//! no `unwrap`/`expect` in production code) and ADR-008 (read-only non-root inspection,
//! zero cookie/secret leakage). Serves as the single source of truth (DRY) for:
//! - GUI Tab 2 ("System & Display", tasks `007` and `025`);
//! - CLI `--system-info` preview;
//! - future `display-inspector doctor` (task `021`) and diagnostic bundles (task `017`).

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::i18n::Language;
use crate::logging::current_timestamp_utc;

const MAX_READ_BYTES: usize = 64 * 1024;
const MAX_DIR_ENTRIES: usize = 256;

/// High-level UI/UX category for system and display diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InfoCategory {
    OsPlatform,
    SecurityAndSession,
    DisplayServerAndStack,
    GraphicsAndMonitors,
    FontsAndLibraries,
}

impl InfoCategory {
    /// Ordered list of all categories for consistent UI/CLI rendering.
    pub const ALL: [Self; 5] = [
        Self::OsPlatform,
        Self::SecurityAndSession,
        Self::DisplayServerAndStack,
        Self::GraphicsAndMonitors,
        Self::FontsAndLibraries,
    ];

    /// Localized human-readable section title.
    #[must_use]
    pub const fn title(self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, Self::OsPlatform) => "Operating System & Platform",
            (Language::Ru, Self::OsPlatform) => "Операционная система и платформа",
            (Language::En, Self::SecurityAndSession) => "User, Security & Remote Context",
            (Language::Ru, Self::SecurityAndSession) => "Пользователь, безопасность и сессия",
            (Language::En, Self::DisplayServerAndStack) => "Display Server, Compositor & Sockets",
            (Language::Ru, Self::DisplayServerAndStack) => "Оконный сервер, композитор и сокеты",
            (Language::En, Self::GraphicsAndMonitors) => "Monitors, GPU, DRM/KMS & Framebuffer",
            (Language::Ru, Self::GraphicsAndMonitors) => "Мониторы, GPU, DRM/KMS и Framebuffer",
            (Language::En, Self::FontsAndLibraries) => "Fonts & GUI Runtime Libraries",
            (Language::Ru, Self::FontsAndLibraries) => "Шрифты и библиотеки рендера GUI",
        }
    }
}

/// Kind of filesystem, kernel, or environment source inspected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataSourceKind {
    File,
    Directory,
    ProcFs,
    SysFs,
    DeviceNode,
    Socket,
    EnvVar,
    ProcessScan,
}

impl DataSourceKind {
    /// Concise display label for tables and reports.
    #[must_use]
    pub const fn label(self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, Self::File) => "File",
            (Language::Ru, Self::File) => "Файл",
            (Language::En, Self::Directory) => "Directory",
            (Language::Ru, Self::Directory) => "Директория",
            (_, Self::ProcFs) => "/proc",
            (_, Self::SysFs) => "/sys",
            (Language::En, Self::DeviceNode) => "Device",
            (Language::Ru, Self::DeviceNode) => "Устройство",
            (Language::En, Self::Socket) => "Socket",
            (Language::Ru, Self::Socket) => "Сокет",
            (Language::En, Self::EnvVar) => "Env Var",
            (Language::Ru, Self::EnvVar) => "Переменная",
            (Language::En, Self::ProcessScan) => "Proc Scan",
            (Language::Ru, Self::ProcessScan) => "Скан /proc",
        }
    }
}

/// Outcome of reading or probing a data source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceAccessStatus {
    Read,
    Found,
    Missing,
    PermissionDenied,
    Empty,
    Unset,
    Error,
}

impl SourceAccessStatus {
    /// Concise localized status badge text.
    #[must_use]
    pub const fn label(self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, Self::Read) => "READ",
            (Language::Ru, Self::Read) => "ПРОЧИТАНО",
            (Language::En, Self::Found) => "FOUND",
            (Language::Ru, Self::Found) => "НАЙДЕНО",
            (Language::En, Self::Missing) => "MISSING",
            (Language::Ru, Self::Missing) => "ОТСУТСТВУЕТ",
            (Language::En, Self::PermissionDenied) => "DENIED",
            (Language::Ru, Self::PermissionDenied) => "НЕТ ПРАВ",
            (Language::En, Self::Empty) => "EMPTY",
            (Language::Ru, Self::Empty) => "ПУСТО",
            (Language::En, Self::Unset) => "UNSET",
            (Language::Ru, Self::Unset) => "НЕ ЗАДАНО",
            (Language::En, Self::Error) => "ERROR",
            (Language::Ru, Self::Error) => "ОШИБКА",
        }
    }

    /// Returns `true` when the source was successfully read or discovered.
    #[must_use]
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Read | Self::Found)
    }
}

/// Provenance record for a single file, directory, procfs/sysfs node, socket, or env var.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSourceRecord {
    pub category: InfoCategory,
    pub kind: DataSourceKind,
    pub location: String,
    pub status: SourceAccessStatus,
    pub purpose_en: &'static str,
    pub purpose_ru: &'static str,
    pub summary: String,
    /// Full untruncated (but redacted) content when `summary` was shortened with `...`.
    pub full_summary: Option<String>,
    pub duration_us: u64,
}

impl DataSourceRecord {
    /// Returns the localized explanation of what this source provides.
    #[must_use]
    pub const fn purpose(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.purpose_en,
            Language::Ru => self.purpose_ru,
        }
    }

    /// Returns the full untruncated (redacted) summary text if available, otherwise `summary`.
    #[must_use]
    pub fn full_text(&self) -> &str {
        self.full_summary.as_deref().unwrap_or(&self.summary)
    }

    /// Returns `true` when `summary` was truncated and full text is available on hover.
    #[must_use]
    pub const fn is_truncated(&self) -> bool {
        self.full_summary.is_some()
    }
}

/// Summary counters across all inspected data sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DataSourcesSummary {
    pub total: usize,
    pub read_or_found: usize,
    pub missing_or_unset: usize,
    pub permission_denied: usize,
    pub empty: usize,
    pub errors: usize,
}

/// Primary method by which graphics are presented on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimaryDisplayMethod {
    XorgNative,
    WaylandWithXWayland,
    WaylandNativeOnly,
    RemoteX11Ssh,
    RemoteRdp,
    RemoteVnc,
    VirtualXvfb,
    LinuxKmsDrmConsole,
    LinuxFramebufferConsole,
    HeadlessNoDisplay,
    Unknown,
}

impl PrimaryDisplayMethod {
    /// Short badge name suitable for GUI tabs and headers.
    #[must_use]
    pub const fn badge(self, lang: Language) -> &'static str {
        match (lang, self) {
            (_, Self::XorgNative) => "Xorg (X11)",
            (_, Self::WaylandWithXWayland) => "Wayland + XWayland",
            (Language::En, Self::WaylandNativeOnly) => "Wayland (Native)",
            (Language::Ru, Self::WaylandNativeOnly) => "Wayland (нативный)",
            (Language::En, Self::RemoteX11Ssh) => "SSH X11 Forward",
            (Language::Ru, Self::RemoteX11Ssh) => "SSH X11 проброс",
            (_, Self::RemoteRdp) => "RDP (xrdp)",
            (_, Self::RemoteVnc) => "VNC (Xvnc)",
            (_, Self::VirtualXvfb) => "Xvfb (Virtual)",
            (Language::En, Self::LinuxKmsDrmConsole) => "DRM/KMS Console",
            (Language::Ru, Self::LinuxKmsDrmConsole) => "Консоль DRM/KMS",
            (Language::En, Self::LinuxFramebufferConsole) => "Framebuffer (/dev/fb)",
            (Language::Ru, Self::LinuxFramebufferConsole) => "Фреймбуфер (/dev/fb)",
            (Language::En, Self::HeadlessNoDisplay) => "Headless / TTY",
            (Language::Ru, Self::HeadlessNoDisplay) => "Headless / без дисплея",
            (Language::En, Self::Unknown) => "Unknown",
            (Language::Ru, Self::Unknown) => "Неизвестно",
        }
    }
}

/// One ordered link in the "How Display Works on This Machine" chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineStage {
    pub stage_en: &'static str,
    pub stage_ru: &'static str,
    pub value: String,
    pub explanation_en: String,
    pub explanation_ru: String,
}

impl PipelineStage {
    #[must_use]
    pub const fn stage_name(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.stage_en,
            Language::Ru => self.stage_ru,
        }
    }

    #[must_use]
    pub fn explanation(&self, lang: Language) -> &str {
        match lang {
            Language::En => &self.explanation_en,
            Language::Ru => &self.explanation_ru,
        }
    }
}

/// Synthesized human-readable explanation of the full display path on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayPipelineSummary {
    pub primary_method: PrimaryDisplayMethod,
    pub headline_en: String,
    pub headline_ru: String,
    pub stages: Vec<PipelineStage>,
}

impl DisplayPipelineSummary {
    #[must_use]
    pub fn headline(&self, lang: Language) -> &str {
        match lang {
            Language::En => &self.headline_en,
            Language::Ru => &self.headline_ru,
        }
    }
}

/// Category 1: Operating System, kernel, init, libc, and virtualization context.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OsPlatformInfo {
    pub distro_pretty_name: Option<String>,
    pub distro_id: Option<String>,
    pub distro_version: Option<String>,
    pub distro_codename: Option<String>,
    pub astra_version: Option<String>,
    pub kernel_release: Option<String>,
    pub kernel_version: Option<String>,
    pub kernel_cmdline: Option<String>,
    pub arch: &'static str,
    pub hostname: Option<String>,
    pub uptime_seconds: Option<u64>,
    pub init_process: Option<String>,
    pub glibc_version: Option<String>,
    pub virtualization_hint: Option<String>,
    pub container_runtime: Option<String>,
}

/// Category 2: User identity, `/proc` visibility, LSM/PARSEC/ЗПС, and remote session info.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SecurityContextInfo {
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub username: Option<String>,
    pub home_dir: Option<String>,
    pub xdg_runtime_dir: Option<String>,
    pub proc_hidepid: Option<String>,
    pub parsec_detected: bool,
    pub parsec_attr: Option<String>,
    pub astra_digsig_dir_present: bool,
    pub apparmor_enabled: Option<bool>,
    pub apparmor_profile: Option<String>,
    pub selinux_mode: Option<String>,
    pub remote_session_kind: Option<String>,
    pub term: Option<String>,
}

/// Functional role of a running graphics-stack process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DisplayProcessRole {
    DisplayServer,
    WaylandCompositor,
    WindowManager,
    DisplayManager,
    RemoteDisplayServer,
}

impl DisplayProcessRole {
    #[must_use]
    pub const fn label(self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, Self::DisplayServer) => "Display Server",
            (Language::Ru, Self::DisplayServer) => "Оконный сервер",
            (Language::En, Self::WaylandCompositor) => "Wayland Compositor",
            (Language::Ru, Self::WaylandCompositor) => "Композитор Wayland",
            (Language::En, Self::WindowManager) => "Window Manager",
            (Language::Ru, Self::WindowManager) => "Оконный менеджер",
            (Language::En, Self::DisplayManager) => "Display Manager",
            (Language::Ru, Self::DisplayManager) => "Менеджер входа (DM)",
            (Language::En, Self::RemoteDisplayServer) => "Remote / Virtual Server",
            (Language::Ru, Self::RemoteDisplayServer) => "Удалённый / виртуальный сервер",
        }
    }
}

/// Running graphics-stack daemon or compositor discovered in `/proc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayProcessInfo {
    pub pid: u32,
    pub role: DisplayProcessRole,
    pub comm: String,
    pub cmdline: String,
}

/// Kind of display server socket discovered on the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DisplaySocketKind {
    X11Filesystem,
    X11Abstract,
    Wayland,
}

impl DisplaySocketKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::X11Filesystem => "X11 (unix)",
            Self::X11Abstract => "X11 (abstract)",
            Self::Wayland => "Wayland",
        }
    }
}

/// Discovered local display socket endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySocketInfo {
    pub kind: DisplaySocketKind,
    pub path: String,
    pub accessible: bool,
}

/// Metadata for a candidate `XAUTHORITY` file (cookie contents are never stored or logged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthFileCandidate {
    pub path: String,
    pub status: SourceAccessStatus,
    pub size_bytes: Option<u64>,
}

/// Category 3: Graphical session variables, running servers/compositors, sockets, and auth files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DisplayStackInfo {
    pub session_type: Option<String>,
    pub current_desktop: Option<String>,
    pub desktop_session: Option<String>,
    pub session_desktop: Option<String>,
    pub seat: Option<String>,
    pub vtnr: Option<String>,
    pub display_env: Option<String>,
    pub wayland_display_env: Option<String>,
    pub xauthority_env: Option<String>,
    pub toolkit_hints: Vec<(String, String)>,
    pub processes: Vec<DisplayProcessInfo>,
    pub sockets: Vec<DisplaySocketInfo>,
    pub auth_candidates: Vec<AuthFileCandidate>,
}

/// Discovered DRM GPU adapter from `/sys/class/drm/card*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAdapterInfo {
    pub card_name: String,
    pub driver: Option<String>,
    pub pci_id: Option<String>,
    pub vendor_id: Option<String>,
    pub device_id: Option<String>,
}

/// Discovered KMS monitor connector from `/sys/class/drm/card*-*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorConnectorInfo {
    pub name: String,
    pub status: String,
    pub enabled: Option<String>,
    pub dpms: Option<String>,
    pub preferred_mode: Option<String>,
    pub mode_count: usize,
    pub edid_bytes: Option<usize>,
}

impl MonitorConnectorInfo {
    /// Returns the RandR-style connector alias (e.g. `card1-HDMI-A-1` -> `HDMI-1`,
    /// `card0-DP-1` -> `DP-1`) to reconcile DRM sysfs names with `xrandr` output.
    #[must_use]
    pub fn randr_alias(&self) -> String {
        drm_connector_to_randr_alias(&self.name)
    }
}

/// Normalizes a Linux DRM sysfs connector name (e.g. `card1-HDMI-A-1`, `card0-DP-2`)
/// into its conventional X11 RandR name (`HDMI-1`, `DP-2`) for cross-tool parity.
#[must_use]
pub fn drm_connector_to_randr_alias(name: &str) -> String {
    let stripped = name
        .split_once('-')
        .filter(|(prefix, _)| is_drm_card_name(prefix))
        .map_or(name, |(_, rest)| rest);

    if let Some(num) = stripped
        .strip_prefix("HDMI-A-")
        .or_else(|| stripped.strip_prefix("HDMI-B-"))
    {
        return format!("HDMI-{num}");
    }
    stripped.to_owned()
}

/// Legacy Linux framebuffer device from `/sys/class/graphics/fb*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FramebufferInfo {
    pub name: String,
    pub driver_name: Option<String>,
    pub virtual_size: Option<String>,
    pub bits_per_pixel: Option<String>,
}

/// Availability of a runtime shared library used by the `dlopen` GUI stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryProbeInfo {
    pub name: &'static str,
    pub found_path: Option<String>,
    pub purpose_en: &'static str,
    pub purpose_ru: &'static str,
}

impl LibraryProbeInfo {
    #[must_use]
    pub const fn purpose(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.purpose_en,
            Language::Ru => self.purpose_ru,
        }
    }
}

/// Category 4 & 5: GPU/DRM/KMS/monitors, framebuffer, fonts, and GUI runtime libraries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GraphicsOutputsInfo {
    pub dri_nodes: Vec<(String, bool)>,
    pub gpus: Vec<GpuAdapterInfo>,
    pub connectors: Vec<MonitorConnectorInfo>,
    pub framebuffers: Vec<FramebufferInfo>,
    pub font_dirs: Vec<(String, usize)>,
    pub cyrillic_font_matches: Vec<String>,
    pub gui_libraries: Vec<LibraryProbeInfo>,
}

/// Complete, categorized host OS & display stack diagnostic snapshot with source provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemDisplayProfile {
    pub collected_at: String,
    pub total_duration_ms: u64,
    pub pipeline: DisplayPipelineSummary,
    pub os: OsPlatformInfo,
    pub security: SecurityContextInfo,
    pub display_stack: DisplayStackInfo,
    pub graphics: GraphicsOutputsInfo,
    pub sources: Vec<DataSourceRecord>,
    pub warnings: Vec<String>,
}

struct ProbeEnv {
    root: PathBuf,
    env_map: BTreeMap<String, String>,
}

impl ProbeEnv {
    fn host() -> Self {
        Self {
            root: PathBuf::from("/"),
            env_map: env::vars().collect(),
        }
    }

    fn path(&self, abs: &str) -> PathBuf {
        let trimmed = abs.trim_start_matches('/');
        if trimmed.is_empty() {
            self.root.clone()
        } else {
            self.root.join(trimmed)
        }
    }

    fn var(&self, key: &str) -> Option<&str> {
        self.env_map
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }
}

struct Collector<'a> {
    env: &'a ProbeEnv,
    sources: Vec<DataSourceRecord>,
    warnings: Vec<String>,
}

impl<'a> Collector<'a> {
    fn new(env: &'a ProbeEnv) -> Self {
        Self {
            env,
            sources: Vec::with_capacity(64),
            warnings: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_source(
        &mut self,
        category: InfoCategory,
        kind: DataSourceKind,
        location: impl Into<String>,
        status: SourceAccessStatus,
        purpose_en: &'static str,
        purpose_ru: &'static str,
        summary: impl Into<String>,
        started: Instant,
    ) {
        self.push_source_with_full(
            category, kind, location, status, purpose_en, purpose_ru, summary, None, started,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_source_with_full(
        &mut self,
        category: InfoCategory,
        kind: DataSourceKind,
        location: impl Into<String>,
        status: SourceAccessStatus,
        purpose_en: &'static str,
        purpose_ru: &'static str,
        summary: impl Into<String>,
        full_summary: Option<String>,
        started: Instant,
    ) {
        let duration_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.sources.push(DataSourceRecord {
            category,
            kind,
            location: location.into(),
            status,
            purpose_en,
            purpose_ru,
            summary: summary.into(),
            full_summary,
            duration_us,
        });
    }

    fn read_text_file(
        &mut self,
        category: InfoCategory,
        kind: DataSourceKind,
        abs_path: &str,
        purpose_en: &'static str,
        purpose_ru: &'static str,
        redact: bool,
    ) -> Option<String> {
        let started = Instant::now();
        let full = self.env.path(abs_path);
        match read_bounded_utf8(&full, MAX_READ_BYTES) {
            Ok(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    self.push_source(
                        category,
                        kind,
                        abs_path,
                        SourceAccessStatus::Empty,
                        purpose_en,
                        purpose_ru,
                        "0 bytes",
                        started,
                    );
                    None
                } else {
                    let clean = if redact {
                        redact_sensitive_cmdline(trimmed)
                    } else {
                        trimmed.to_owned()
                    };
                    let excerpt = shorten_single_line(&clean, 88);
                    let full_summary = if excerpt != clean {
                        Some(clean.clone())
                    } else {
                        None
                    };
                    self.push_source_with_full(
                        category,
                        kind,
                        abs_path,
                        SourceAccessStatus::Read,
                        purpose_en,
                        purpose_ru,
                        excerpt,
                        full_summary,
                        started,
                    );
                    Some(clean)
                }
            }
            Err(err) => {
                let status = classify_io_error(&err);
                let summary = err.to_string();
                self.push_source(
                    category, kind, abs_path, status, purpose_en, purpose_ru, summary, started,
                );
                None
            }
        }
    }

    fn read_env(
        &mut self,
        category: InfoCategory,
        key: &str,
        purpose_en: &'static str,
        purpose_ru: &'static str,
        redact_value: bool,
    ) -> Option<String> {
        let started = Instant::now();
        match self.env.var(key) {
            Some(val) => {
                let shown = if redact_value {
                    redact_sensitive_cmdline(val)
                } else {
                    val.to_owned()
                };
                let excerpt = shorten_single_line(&shown, 88);
                let full_summary = if excerpt != shown {
                    Some(shown.clone())
                } else {
                    None
                };
                self.push_source_with_full(
                    category,
                    DataSourceKind::EnvVar,
                    key,
                    SourceAccessStatus::Read,
                    purpose_en,
                    purpose_ru,
                    excerpt,
                    full_summary,
                    started,
                );
                Some(shown)
            }
            None => {
                self.push_source(
                    category,
                    DataSourceKind::EnvVar,
                    key,
                    SourceAccessStatus::Unset,
                    purpose_en,
                    purpose_ru,
                    "not set",
                    started,
                );
                None
            }
        }
    }

    fn check_path_exists(
        &mut self,
        category: InfoCategory,
        kind: DataSourceKind,
        abs_path: &str,
        purpose_en: &'static str,
        purpose_ru: &'static str,
    ) -> bool {
        let started = Instant::now();
        let full = self.env.path(abs_path);
        match fs::metadata(&full) {
            Ok(meta) => {
                let desc = if meta.is_dir() {
                    "directory present".to_owned()
                } else {
                    format!("present ({} B)", meta.len())
                };
                self.push_source(
                    category,
                    kind,
                    abs_path,
                    SourceAccessStatus::Found,
                    purpose_en,
                    purpose_ru,
                    desc,
                    started,
                );
                true
            }
            Err(err) => {
                let status = classify_io_error(&err);
                self.push_source(
                    category,
                    kind,
                    abs_path,
                    status,
                    purpose_en,
                    purpose_ru,
                    err.to_string(),
                    started,
                );
                false
            }
        }
    }

    fn collect_os(&mut self) -> OsPlatformInfo {
        let mut os = OsPlatformInfo {
            arch: env::consts::ARCH,
            ..OsPlatformInfo::default()
        };

        let os_release_raw = self
            .read_text_file(
                InfoCategory::OsPlatform,
                DataSourceKind::File,
                "/etc/os-release",
                "Linux distribution identification (name, ID, version, codename)",
                "Идентификация дистрибутива Linux (название, ID, версия, кодовое имя)",
                false,
            )
            .or_else(|| {
                self.read_text_file(
                    InfoCategory::OsPlatform,
                    DataSourceKind::File,
                    "/usr/lib/os-release",
                    "Fallback distribution identification file",
                    "Резервный файл идентификации дистрибутива",
                    false,
                )
            });

        if let Some(content) = os_release_raw {
            let map = parse_os_release(&content);
            os.distro_pretty_name = map.get("PRETTY_NAME").cloned();
            os.distro_id = map.get("ID").cloned();
            os.distro_version = map.get("VERSION_ID").cloned();
            os.distro_codename = map.get("VERSION_CODENAME").cloned();
        }

        os.astra_version = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::File,
            "/etc/astra_version",
            "Astra Linux release identifier (if running on Astra Linux)",
            "Версия релиза Astra Linux (если система — Astra Linux)",
            false,
        );

        os.kernel_release = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::ProcFs,
            "/proc/sys/kernel/osrelease",
            "Active Linux kernel release string",
            "Версия активного ядра Linux",
            false,
        );

        os.kernel_version = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::ProcFs,
            "/proc/version",
            "Full kernel build string and compiler metadata",
            "Полная строка сборки ядра и компилятора",
            false,
        );

        os.kernel_cmdline = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::ProcFs,
            "/proc/cmdline",
            "Kernel boot parameters (sanitized; reveals nomodeset/DRM flags)",
            "Параметры загрузки ядра (обезличены; показывает флаги nomodeset/DRM)",
            true,
        );

        os.hostname = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::ProcFs,
            "/proc/sys/kernel/hostname",
            "Local machine hostname",
            "Сетевое имя локальной машины (hostname)",
            false,
        );

        if let Some(uptime_raw) = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::ProcFs,
            "/proc/uptime",
            "System uptime in seconds since boot",
            "Время работы системы с момента загрузки",
            false,
        ) {
            os.uptime_seconds = parse_uptime_seconds(&uptime_raw);
        }

        os.init_process = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::ProcFs,
            "/proc/1/comm",
            "PID 1 init system name (e.g., systemd)",
            "Имя init-процесса PID 1 (например, systemd)",
            false,
        );

        // Safe glibc version detection from /proc/self/maps (no `unsafe` FFI required).
        if let Some(maps) = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::ProcFs,
            "/proc/self/maps",
            "Process memory mappings (used to locate linked libc/glibc path)",
            "Карта памяти процесса (используется для определения пути libc/glibc)",
            false,
        ) {
            os.glibc_version = parse_glibc_from_maps(&maps, &self.env.root);
        }

        let sys_vendor = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::SysFs,
            "/sys/class/dmi/id/sys_vendor",
            "Hardware/hypervisor vendor string from DMI/SMBIOS",
            "Производитель оборудования или гипервизора (DMI/SMBIOS)",
            false,
        );
        let product_name = self.read_text_file(
            InfoCategory::OsPlatform,
            DataSourceKind::SysFs,
            "/sys/class/dmi/id/product_name",
            "Hardware or VM product model from DMI/SMBIOS",
            "Модель устройства или виртуальной машины (DMI/SMBIOS)",
            false,
        );
        os.virtualization_hint = match (sys_vendor, product_name) {
            (Some(v), Some(p)) => Some(format!("{v} / {p}")),
            (Some(v), None) => Some(v),
            (None, Some(p)) => Some(p),
            (None, None) => None,
        };

        let docker_env = self.check_path_exists(
            InfoCategory::OsPlatform,
            DataSourceKind::File,
            "/.dockerenv",
            "Docker container marker file",
            "Маркерный файл контейнера Docker",
        );
        let podman_env = self.check_path_exists(
            InfoCategory::OsPlatform,
            DataSourceKind::File,
            "/run/.containerenv",
            "Podman/OCI container marker file",
            "Маркерный файл контейнера Podman/OCI",
        );
        let snap_var = self.read_env(
            InfoCategory::OsPlatform,
            "SNAP",
            "Indicates execution inside a Snap sandbox",
            "Указывает на запуск внутри песочницы Snap",
            false,
        );
        let flatpak_var = self.read_env(
            InfoCategory::OsPlatform,
            "FLATPAK_ID",
            "Indicates execution inside a Flatpak sandbox",
            "Указывает на запуск внутри песочницы Flatpak",
            false,
        );

        os.container_runtime = if flatpak_var.is_some() {
            Some("Flatpak".to_owned())
        } else if snap_var.is_some() {
            Some("Snap".to_owned())
        } else if docker_env {
            Some("Docker".to_owned())
        } else if podman_env {
            Some("Podman / OCI".to_owned())
        } else {
            None
        };

        os
    }

    fn collect_security(&mut self) -> SecurityContextInfo {
        let mut sec = SecurityContextInfo::default();

        if let Some(status_raw) = self.read_text_file(
            InfoCategory::SecurityAndSession,
            DataSourceKind::ProcFs,
            "/proc/self/status",
            "Current process UID/GID credentials",
            "Текущие учётные данные процесса (UID/GID)",
            false,
        ) {
            let (uid, gid) = parse_proc_status_uid_gid(&status_raw);
            sec.uid = uid;
            sec.gid = gid;
        }

        sec.username = self
            .read_env(
                InfoCategory::SecurityAndSession,
                "USER",
                "Current shell username",
                "Имя текущего пользователя",
                false,
            )
            .or_else(|| {
                self.read_env(
                    InfoCategory::SecurityAndSession,
                    "LOGNAME",
                    "Fallback login username",
                    "Резервное имя пользователя (LOGNAME)",
                    false,
                )
            });

        sec.home_dir = self.read_env(
            InfoCategory::SecurityAndSession,
            "HOME",
            "User home directory (used for ~/.Xauthority and user fonts)",
            "Домашний каталог пользователя (~/.Xauthority и шрифты)",
            false,
        );

        sec.xdg_runtime_dir = self.read_env(
            InfoCategory::SecurityAndSession,
            "XDG_RUNTIME_DIR",
            "Per-user runtime socket directory (Wayland and Mutter/KDE Xauth)",
            "Каталог runtime-сокетов пользователя (Wayland и куки Mutter/KDE)",
            false,
        );

        if let Some(mounts) = self.read_text_file(
            InfoCategory::SecurityAndSession,
            DataSourceKind::ProcFs,
            "/proc/mounts",
            "Mount table (checked for /proc hidepid visibility restrictions)",
            "Таблица монтирования (проверка ограничений /proc hidepid)",
            false,
        ) {
            sec.proc_hidepid = parse_proc_mounts_hidepid(&mounts);
        }

        sec.parsec_detected = self.check_path_exists(
            InfoCategory::SecurityAndSession,
            DataSourceKind::Directory,
            "/etc/parsec",
            "Astra Linux PARSEC mandatory access control configuration directory",
            "Каталог конфигурации мандатного контроля PARSEC (Astra Linux)",
        );

        sec.parsec_attr = self.read_text_file(
            InfoCategory::SecurityAndSession,
            DataSourceKind::ProcFs,
            "/proc/self/attr/current",
            "Active Linux Security Module / PARSEC security label for current process",
            "Текущая метка LSM / PARSEC для процесса",
            false,
        );

        sec.astra_digsig_dir_present = self.check_path_exists(
            InfoCategory::SecurityAndSession,
            DataSourceKind::Directory,
            "/etc/digsig",
            "Astra Linux closed software environment (ЗПС / digsig) directory",
            "Каталог замкнутой программной среды Astra Linux (ЗПС / digsig)",
        );

        if let Some(aa_enabled) = self.read_text_file(
            InfoCategory::SecurityAndSession,
            DataSourceKind::SysFs,
            "/sys/module/apparmor/parameters/enabled",
            "Kernel AppArmor LSM enabled state",
            "Состояние модуля безопасности ядра AppArmor",
            false,
        ) {
            sec.apparmor_enabled = Some(aa_enabled.eq_ignore_ascii_case("Y") || aa_enabled == "1");
        }

        sec.apparmor_profile = self.read_text_file(
            InfoCategory::SecurityAndSession,
            DataSourceKind::ProcFs,
            "/proc/self/attr/apparmor/current",
            "Active AppArmor confinement profile of current process",
            "Активный профиль изоляции AppArmor текущего процесса",
            false,
        );

        if let Some(se) = self.read_text_file(
            InfoCategory::SecurityAndSession,
            DataSourceKind::SysFs,
            "/sys/fs/selinux/enforce",
            "SELinux enforcement state (1=Enforcing, 0=Permissive)",
            "Режим SELinux (1=Enforcing, 0=Permissive)",
            false,
        ) {
            sec.selinux_mode = Some(match se.as_str() {
                "1" => "Enforcing".to_owned(),
                "0" => "Permissive".to_owned(),
                other => other.to_owned(),
            });
        }

        let ssh_conn = self.read_env(
            InfoCategory::SecurityAndSession,
            "SSH_CONNECTION",
            "Indicates an active SSH remote session",
            "Указывает на активную удалённую SSH-сессию",
            false,
        );
        let xrdp = self.read_env(
            InfoCategory::SecurityAndSession,
            "XRDP_SESSION",
            "Indicates an active xrdp remote desktop session",
            "Указывает на удалённую сессию xrdp",
            false,
        );
        let vnc = self.read_env(
            InfoCategory::SecurityAndSession,
            "VNCDESKTOP",
            "Indicates an active VNC virtual desktop session",
            "Указывает на удалённую сессию VNC",
            false,
        );
        sec.remote_session_kind = if xrdp.is_some() {
            Some("XRDP".to_owned())
        } else if vnc.is_some() {
            Some("VNC".to_owned())
        } else if ssh_conn.is_some() {
            Some("SSH".to_owned())
        } else {
            None
        };

        sec.term = self.read_env(
            InfoCategory::SecurityAndSession,
            "TERM",
            "Terminal emulator capabilities identifier",
            "Идентификатор возможностей терминала (TERM)",
            false,
        );

        sec
    }

    fn collect_display_stack(&mut self, sec: &SecurityContextInfo) -> DisplayStackInfo {
        let mut stack = DisplayStackInfo {
            session_type: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "XDG_SESSION_TYPE",
                "Active graphical/console session type (wayland, x11, tty)",
                "Тип активной сессии (wayland, x11, tty)",
                false,
            ),
            current_desktop: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "XDG_CURRENT_DESKTOP",
                "Current desktop environment (GNOME, KDE, Fly, XFCE, etc.)",
                "Текущее окружение рабочего стола (GNOME, KDE, Fly, XFCE и др.)",
                false,
            ),
            desktop_session: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "DESKTOP_SESSION",
                "Display manager desktop session profile",
                "Профиль сессии менеджера входа",
                false,
            ),
            session_desktop: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "XDG_SESSION_DESKTOP",
                "Short identifier of the active desktop session",
                "Краткий идентификатор активной сессии рабочего стола",
                false,
            ),
            seat: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "XDG_SEAT",
                "logind seat identifier (usually seat0)",
                "Идентификатор рабочего места logind (обычно seat0)",
                false,
            ),
            vtnr: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "XDG_VTNR",
                "Virtual terminal number hosting the session",
                "Номер виртуального терминала (VT), на котором работает сессия",
                false,
            ),
            display_env: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "DISPLAY",
                "Target X11/XWayland display address (e.g., :0 or localhost:10.0)",
                "Адрес целевого дисплея X11/XWayland (например, :0 или localhost:10.0)",
                false,
            ),
            wayland_display_env: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "WAYLAND_DISPLAY",
                "Target Wayland compositor socket name inside XDG_RUNTIME_DIR",
                "Имя сокета Wayland-композитора внутри XDG_RUNTIME_DIR",
                false,
            ),
            xauthority_env: self.read_env(
                InfoCategory::DisplayServerAndStack,
                "XAUTHORITY",
                "Explicit path to X11 MIT-MAGIC-COOKIE authorization file (path only)",
                "Явный путь к файлу авторизации X11 XAUTHORITY (только путь)",
                false,
            ),
            ..DisplayStackInfo::default()
        };

        for key in [
            "GDK_BACKEND",
            "QT_QPA_PLATFORM",
            "SDL_VIDEODRIVER",
            "MOZ_ENABLE_WAYLAND",
            "ELECTRON_OZONE_PLATFORM_HINT",
        ] {
            if let Some(val) = self.read_env(
                InfoCategory::DisplayServerAndStack,
                key,
                "GUI toolkit display backend override variable",
                "Переменная выбора графического бэкенда для тулкитов приложений",
                false,
            ) {
                stack.toolkit_hints.push((key.to_owned(), val));
            }
        }

        stack.processes = self.scan_display_processes();
        stack.sockets = self.scan_display_sockets(sec);
        stack.auth_candidates = self.scan_auth_candidates(sec, stack.xauthority_env.as_deref());

        stack
    }

    fn scan_display_processes(&mut self) -> Vec<DisplayProcessInfo> {
        let started = Instant::now();
        let proc_dir = self.env.path("/proc");
        let mut found = Vec::new();

        match fs::read_dir(&proc_dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name_str) = name.to_str() else {
                        continue;
                    };
                    let Ok(pid) = name_str.parse::<u32>() else {
                        continue;
                    };
                    let pid_dir = entry.path();
                    let Ok(comm_raw) = read_bounded_utf8(&pid_dir.join("comm"), 256) else {
                        continue;
                    };
                    let comm = comm_raw.trim().to_owned();
                    let Some(role) = classify_display_process(&comm) else {
                        continue;
                    };
                    let cmdline = fs::read(pid_dir.join("cmdline"))
                        .ok()
                        .map(|bytes| format_proc_cmdline(&bytes))
                        .unwrap_or_default();
                    found.push(DisplayProcessInfo {
                        pid,
                        role,
                        comm,
                        cmdline: redact_sensitive_cmdline(&cmdline),
                    });
                }
                found.sort_by(|a, b| a.role.cmp(&b.role).then_with(|| a.pid.cmp(&b.pid)));
                let summary = if found.is_empty() {
                    "no visible display server/compositor processes".to_owned()
                } else {
                    let names: Vec<String> = found
                        .iter()
                        .map(|p| format!("{} (PID {})", p.comm, p.pid))
                        .collect();
                    format!("{} found: {}", found.len(), names.join(", "))
                };
                let excerpt = shorten_single_line(&summary, 110);
                let full_summary = if excerpt != summary {
                    Some(summary)
                } else {
                    None
                };
                self.push_source_with_full(
                    InfoCategory::DisplayServerAndStack,
                    DataSourceKind::ProcessScan,
                    "/proc/<pid>/{comm,cmdline}",
                    SourceAccessStatus::Read,
                    "Scans running display servers, Wayland compositors, WMs, and display managers",
                    "Сканирует запущенные оконные серверы, композиторы Wayland, WM и менеджеры входа",
                    excerpt,
                    full_summary,
                    started,
                );
            }
            Err(err) => {
                let status = classify_io_error(&err);
                self.push_source(
                    InfoCategory::DisplayServerAndStack,
                    DataSourceKind::ProcessScan,
                    "/proc",
                    status,
                    "Scans running display servers, Wayland compositors, WMs, and display managers",
                    "Сканирует запущенные оконные серверы, композиторы Wayland, WM и менеджеры входа",
                    err.to_string(),
                    started,
                );
            }
        }
        found
    }

    fn scan_display_sockets(&mut self, sec: &SecurityContextInfo) -> Vec<DisplaySocketInfo> {
        let mut sockets = Vec::new();
        let mut seen = BTreeSet::new();

        // 1. /tmp/.X11-unix/X*
        let x11_dir_started = Instant::now();
        let x11_dir = self.env.path("/tmp/.X11-unix");
        match fs::read_dir(&x11_dir) {
            Ok(entries) => {
                let mut names = Vec::new();
                for entry in entries.flatten().take(MAX_DIR_ENTRIES) {
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    if fname.starts_with('X') {
                        let abs = format!("/tmp/.X11-unix/{fname}");
                        let accessible = fs::metadata(entry.path()).is_ok();
                        if seen.insert((DisplaySocketKind::X11Filesystem, abs.clone())) {
                            sockets.push(DisplaySocketInfo {
                                kind: DisplaySocketKind::X11Filesystem,
                                path: abs,
                                accessible,
                            });
                        }
                        names.push(fname);
                    }
                }
                names.sort();
                let status = if names.is_empty() {
                    SourceAccessStatus::Empty
                } else {
                    SourceAccessStatus::Found
                };
                let summary = if names.is_empty() {
                    "directory exists, 0 X* sockets".to_owned()
                } else {
                    format!("{} socket(s): {}", names.len(), names.join(", "))
                };
                self.push_source(
                    InfoCategory::DisplayServerAndStack,
                    DataSourceKind::Directory,
                    "/tmp/.X11-unix",
                    status,
                    "Local UNIX domain sockets for Xorg, XWayland, Xvnc, Xrdp, and Xvfb",
                    "Локальные UNIX-сокеты для Xorg, XWayland, Xvnc, Xrdp и Xvfb",
                    summary,
                    x11_dir_started,
                );
            }
            Err(err) => {
                self.push_source(
                    InfoCategory::DisplayServerAndStack,
                    DataSourceKind::Directory,
                    "/tmp/.X11-unix",
                    classify_io_error(&err),
                    "Local UNIX domain sockets for Xorg, XWayland, Xvnc, Xrdp, and Xvfb",
                    "Локальные UNIX-сокеты для Xorg, XWayland, Xvnc, Xrdp и Xvfb",
                    err.to_string(),
                    x11_dir_started,
                );
            }
        }

        // 2. $XDG_RUNTIME_DIR/wayland-*
        if let Some(runtime_dir) = sec.xdg_runtime_dir.as_deref() {
            let wl_started = Instant::now();
            let runtime_path = self.env.path(runtime_dir);
            match fs::read_dir(&runtime_path) {
                Ok(entries) => {
                    let mut found_wl = Vec::new();
                    for entry in entries.flatten().take(MAX_DIR_ENTRIES) {
                        let fname = entry.file_name().to_string_lossy().into_owned();
                        if fname.starts_with("wayland-") && !fname.ends_with(".lock") {
                            let abs = format!("{}/{}", runtime_dir.trim_end_matches('/'), fname);
                            let accessible = fs::metadata(entry.path()).is_ok();
                            if seen.insert((DisplaySocketKind::Wayland, abs.clone())) {
                                sockets.push(DisplaySocketInfo {
                                    kind: DisplaySocketKind::Wayland,
                                    path: abs,
                                    accessible,
                                });
                            }
                            found_wl.push(fname);
                        }
                    }
                    found_wl.sort();
                    let status = if found_wl.is_empty() {
                        SourceAccessStatus::Empty
                    } else {
                        SourceAccessStatus::Found
                    };
                    let summary = if found_wl.is_empty() {
                        "0 wayland-* sockets found".to_owned()
                    } else {
                        format!("{} socket(s): {}", found_wl.len(), found_wl.join(", "))
                    };
                    self.push_source(
                        InfoCategory::DisplayServerAndStack,
                        DataSourceKind::Directory,
                        runtime_dir,
                        status,
                        "User runtime directory inspected for Wayland compositor sockets",
                        "Runtime-каталог пользователя для поиска сокетов Wayland-композитора",
                        summary,
                        wl_started,
                    );
                }
                Err(err) => {
                    self.push_source(
                        InfoCategory::DisplayServerAndStack,
                        DataSourceKind::Directory,
                        runtime_dir,
                        classify_io_error(&err),
                        "User runtime directory inspected for Wayland compositor sockets",
                        "Runtime-каталог пользователя для поиска сокетов Wayland-композитора",
                        err.to_string(),
                        wl_started,
                    );
                }
            }
        }

        // 3. /proc/net/unix (abstract X11 sockets + Wayland sockets)
        if let Some(net_unix) = self.read_text_file(
            InfoCategory::DisplayServerAndStack,
            DataSourceKind::ProcFs,
            "/proc/net/unix",
            "Kernel UNIX socket table (detects abstract @/tmp/.X11-unix/X* and Wayland sockets)",
            "Таблица UNIX-сокетов ядра (абстрактные @/tmp/.X11-unix/X* и сокеты Wayland)",
            false,
        ) {
            for sock in parse_proc_net_unix_display_sockets(&net_unix) {
                if seen.insert((sock.kind, sock.path.clone())) {
                    sockets.push(sock);
                }
            }
        }

        sockets.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.path.cmp(&b.path)));
        sockets
    }

    fn scan_auth_candidates(
        &mut self,
        sec: &SecurityContextInfo,
        explicit_xauth: Option<&str>,
    ) -> Vec<AuthFileCandidate> {
        let mut candidate_paths = Vec::new();
        let mut dedup = BTreeSet::new();

        let mut add_candidate = |p: String| {
            if !p.is_empty() && dedup.insert(p.clone()) {
                candidate_paths.push(p);
            }
        };

        if let Some(p) = explicit_xauth {
            add_candidate(p.to_owned());
        }
        if let Some(home) = sec.home_dir.as_deref() {
            add_candidate(format!("{}/.Xauthority", home.trim_end_matches('/')));
        }
        if let Some(runtime_dir) = sec.xdg_runtime_dir.as_deref() {
            let trimmed = runtime_dir.trim_end_matches('/');
            add_candidate(format!("{trimmed}/gdm/Xauthority"));
            // Discover Mutter (.mutter-Xwaylandauth.*) and KDE (xauth_*) cookie files without reading cookies.
            if let Ok(entries) = fs::read_dir(self.env.path(runtime_dir)) {
                let mut matched = Vec::new();
                for entry in entries.flatten().take(MAX_DIR_ENTRIES) {
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    if fname.starts_with(".mutter-Xwaylandauth.") || fname.starts_with("xauth_") {
                        matched.push(format!("{trimmed}/{fname}"));
                    }
                }
                matched.sort();
                for m in matched {
                    add_candidate(m);
                }
            }
        }

        let mut results = Vec::new();
        for abs_path in candidate_paths {
            let started = Instant::now();
            let full = self.env.path(&abs_path);
            let (status, size_bytes, summary) = match fs::metadata(&full) {
                Ok(meta) => {
                    // Verify readability by opening (never reading or logging cookie bytes!).
                    match fs::File::open(&full) {
                        Ok(_) => (
                            SourceAccessStatus::Found,
                            Some(meta.len()),
                            format!("readable, {} B (cookie redacted)", meta.len()),
                        ),
                        Err(err) => (
                            classify_io_error(&err),
                            Some(meta.len()),
                            format!("exists ({} B), cannot open: {err}", meta.len()),
                        ),
                    }
                }
                Err(err) => (classify_io_error(&err), None, err.to_string()),
            };
            self.push_source(
                InfoCategory::DisplayServerAndStack,
                DataSourceKind::File,
                abs_path.clone(),
                status,
                "X11 XAUTHORITY cookie file metadata (contents are never printed)",
                "Метаданные файла авторизации X11 XAUTHORITY (содержимое куки скрыто)",
                summary,
                started,
            );
            results.push(AuthFileCandidate {
                path: abs_path,
                status,
                size_bytes,
            });
        }
        results
    }

    fn collect_graphics(&mut self, sec: &SecurityContextInfo) -> GraphicsOutputsInfo {
        let mut gfx = GraphicsOutputsInfo::default();

        // 1. /dev/dri/*
        let dri_started = Instant::now();
        let dri_dir = self.env.path("/dev/dri");
        match fs::read_dir(&dri_dir) {
            Ok(entries) => {
                for entry in entries.flatten().take(MAX_DIR_ENTRIES) {
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    if fname.starts_with("card") || fname.starts_with("renderD") {
                        let abs = format!("/dev/dri/{fname}");
                        let readable = fs::File::open(entry.path()).is_ok();
                        gfx.dri_nodes.push((abs, readable));
                    }
                }
                gfx.dri_nodes.sort();
                let status = if gfx.dri_nodes.is_empty() {
                    SourceAccessStatus::Empty
                } else {
                    SourceAccessStatus::Found
                };
                let summary = if gfx.dri_nodes.is_empty() {
                    "0 DRM device nodes".to_owned()
                } else {
                    format!(
                        "{} node(s): {}",
                        gfx.dri_nodes.len(),
                        gfx.dri_nodes
                            .iter()
                            .map(|(p, ok)| format!("{} ({})", p, if *ok { "rw/r" } else { "no-r" }))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let excerpt = shorten_single_line(&summary, 110);
                let full_summary = if excerpt != summary {
                    Some(summary)
                } else {
                    None
                };
                self.push_source_with_full(
                    InfoCategory::GraphicsAndMonitors,
                    DataSourceKind::DeviceNode,
                    "/dev/dri",
                    status,
                    "Direct Rendering Manager (DRM/KMS) GPU device nodes",
                    "Узлы устройств графической подсистемы DRM/KMS (/dev/dri)",
                    excerpt,
                    full_summary,
                    dri_started,
                );
            }
            Err(err) => {
                self.push_source(
                    InfoCategory::GraphicsAndMonitors,
                    DataSourceKind::DeviceNode,
                    "/dev/dri",
                    classify_io_error(&err),
                    "Direct Rendering Manager (DRM/KMS) GPU device nodes",
                    "Узлы устройств графической подсистемы DRM/KMS (/dev/dri)",
                    err.to_string(),
                    dri_started,
                );
            }
        }

        // 2. /sys/class/drm (GPU cards & monitor connectors)
        let sys_drm_started = Instant::now();
        let sys_drm = self.env.path("/sys/class/drm");
        match fs::read_dir(&sys_drm) {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .flatten()
                    .take(MAX_DIR_ENTRIES)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();

                for name in &names {
                    let entry_path = sys_drm.join(name);
                    if is_drm_card_name(name) {
                        gfx.gpus.push(read_drm_gpu_card(name, &entry_path));
                    } else if is_drm_connector_name(name) {
                        gfx.connectors.push(read_drm_connector(name, &entry_path));
                    }
                }

                let connected_count = gfx
                    .connectors
                    .iter()
                    .filter(|c| c.status.eq_ignore_ascii_case("connected"))
                    .count();
                let summary = format!(
                    "{} GPU card(s), {} connector(s) ({} connected)",
                    gfx.gpus.len(),
                    gfx.connectors.len(),
                    connected_count
                );
                self.push_source(
                    InfoCategory::GraphicsAndMonitors,
                    DataSourceKind::SysFs,
                    "/sys/class/drm",
                    if names.is_empty() {
                        SourceAccessStatus::Empty
                    } else {
                        SourceAccessStatus::Read
                    },
                    "Kernel DRM/KMS GPU drivers, monitor connectors, DPMS, resolutions, and EDID",
                    "Ядерный интерфейс DRM/KMS: драйверы GPU, коннекторы мониторов, режимы и EDID",
                    summary,
                    sys_drm_started,
                );
            }
            Err(err) => {
                self.push_source(
                    InfoCategory::GraphicsAndMonitors,
                    DataSourceKind::SysFs,
                    "/sys/class/drm",
                    classify_io_error(&err),
                    "Kernel DRM/KMS GPU drivers, monitor connectors, DPMS, resolutions, and EDID",
                    "Ядерный интерфейс DRM/KMS: драйверы GPU, коннекторы мониторов, режимы и EDID",
                    err.to_string(),
                    sys_drm_started,
                );
            }
        }

        // 3. /sys/class/graphics/fb* (Legacy Linux framebuffer)
        let fb_started = Instant::now();
        let sys_fb = self.env.path("/sys/class/graphics");
        match fs::read_dir(&sys_fb) {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .flatten()
                    .take(MAX_DIR_ENTRIES)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| is_framebuffer_device_name(n))
                    .collect();
                names.sort();
                for name in names {
                    let fb_path = sys_fb.join(&name);
                    gfx.framebuffers.push(FramebufferInfo {
                        name,
                        driver_name: read_trimmed_opt(&fb_path.join("name")),
                        virtual_size: read_trimmed_opt(&fb_path.join("virtual_size")),
                        bits_per_pixel: read_trimmed_opt(&fb_path.join("bits_per_pixel")),
                    });
                }
                let summary = if gfx.framebuffers.is_empty() {
                    "0 framebuffer devices".to_owned()
                } else {
                    format!(
                        "{} framebuffer(s): {}",
                        gfx.framebuffers.len(),
                        gfx.framebuffers
                            .iter()
                            .map(|f| f.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                self.push_source(
                    InfoCategory::GraphicsAndMonitors,
                    DataSourceKind::SysFs,
                    "/sys/class/graphics",
                    if gfx.framebuffers.is_empty() {
                        SourceAccessStatus::Empty
                    } else {
                        SourceAccessStatus::Read
                    },
                    "Legacy Linux framebuffer devices (/dev/fb*) used for console/simplefb output",
                    "Классические устройства фреймбуфера Linux (/dev/fb*) для вывода консоли/simplefb",
                    summary,
                    fb_started,
                );
            }
            Err(err) => {
                self.push_source(
                    InfoCategory::GraphicsAndMonitors,
                    DataSourceKind::SysFs,
                    "/sys/class/graphics",
                    classify_io_error(&err),
                    "Legacy Linux framebuffer devices (/dev/fb*) used for console/simplefb output",
                    "Классические устройства фреймбуфера Linux (/dev/fb*) для вывода консоли/simplefb",
                    err.to_string(),
                    fb_started,
                );
            }
        }

        // 4. Font directories & Cyrillic font discovery
        let mut font_dirs = vec![
            "/usr/share/fonts".to_owned(),
            "/usr/local/share/fonts".to_owned(),
        ];
        if let Some(home) = sec.home_dir.as_deref() {
            font_dirs.push(format!("{}/.local/share/fonts", home.trim_end_matches('/')));
        }
        let mut cyrillic_matches = BTreeSet::new();
        for dir in font_dirs {
            let started = Instant::now();
            let full = self.env.path(&dir);
            match fs::read_dir(&full) {
                Ok(entries) => {
                    let count = entries.flatten().take(MAX_DIR_ENTRIES).count();
                    collect_cyrillic_font_candidates(&full, 0, &mut cyrillic_matches);
                    gfx.font_dirs.push((dir.clone(), count));
                    self.push_source(
                        InfoCategory::FontsAndLibraries,
                        DataSourceKind::Directory,
                        dir,
                        if count == 0 {
                            SourceAccessStatus::Empty
                        } else {
                            SourceAccessStatus::Found
                        },
                        "System/user font directory scanned for Cyrillic-capable UI fonts",
                        "Каталог системных/пользовательских шрифтов (поиск кириллицы для GUI)",
                        format!("{count} top-level entries"),
                        started,
                    );
                }
                Err(err) => {
                    self.push_source(
                        InfoCategory::FontsAndLibraries,
                        DataSourceKind::Directory,
                        dir,
                        classify_io_error(&err),
                        "System/user font directory scanned for Cyrillic-capable UI fonts",
                        "Каталог системных/пользовательских шрифтов (поиск кириллицы для GUI)",
                        err.to_string(),
                        started,
                    );
                }
            }
        }
        gfx.cyrillic_font_matches = cyrillic_matches.into_iter().take(12).collect();

        // 5. GUI dlopen runtime libraries search (filesystem check only; zero dlopen side-effects)
        let lib_search_dirs = [
            "/usr/lib/x86_64-linux-gnu",
            "/lib/x86_64-linux-gnu",
            "/usr/lib/aarch64-linux-gnu",
            "/lib/aarch64-linux-gnu",
            "/usr/lib64",
            "/usr/lib",
            "/lib",
        ];
        let dri_lib_dirs = [
            "/usr/lib/x86_64-linux-gnu/dri",
            "/usr/lib/aarch64-linux-gnu/dri",
            "/usr/lib64/dri",
            "/usr/lib/dri",
        ];
        let lib_specs: [(&'static str, &[&str], &'static str, &'static str); 6] = [
            (
                "libX11.so.6",
                &lib_search_dirs,
                "X11 windowing library loaded dynamically via dlopen in --gui mode",
                "Библиотека X11, загружаемая динамически через dlopen в режиме --gui",
            ),
            (
                "libwayland-client.so.0",
                &lib_search_dirs,
                "Wayland client library loaded dynamically via dlopen in --gui mode",
                "Клиентская библиотека Wayland (dlopen в режиме --gui)",
            ),
            (
                "libxkbcommon.so.0",
                &lib_search_dirs,
                "Keyboard layout handling library for GUI input",
                "Библиотека раскладок клавиатуры для ввода в GUI",
            ),
            (
                "libEGL.so.1",
                &lib_search_dirs,
                "EGL graphics context library for OpenGL/software GUI rendering",
                "Библиотека EGL для создания графического контекста GUI",
            ),
            (
                "libGL.so.1",
                &lib_search_dirs,
                "OpenGL rendering library for hardware or software GUI rendering",
                "Библиотека OpenGL для аппаратного или программного рендера GUI",
            ),
            (
                "swrast_dri.so",
                &dri_lib_dirs,
                "Mesa software rasterizer (llvmpipe/swrast) fallback for VM/RDP/VNC",
                "Программный растеризатор Mesa (llvmpipe/swrast) для VM/RDP/VNC",
            ),
        ];

        for (lib_name, dirs, purpose_en, purpose_ru) in lib_specs {
            let started = Instant::now();
            let found_path = dirs.iter().find_map(|d| {
                let candidate_abs = format!("{d}/{lib_name}");
                if self.env.path(&candidate_abs).exists() {
                    Some(candidate_abs)
                } else {
                    None
                }
            });
            let (status, location, summary) = match &found_path {
                Some(path) => (
                    SourceAccessStatus::Found,
                    path.clone(),
                    format!("available for dlopen ({lib_name})"),
                ),
                None => (
                    SourceAccessStatus::Missing,
                    lib_name.to_owned(),
                    "not found in standard library directories".to_owned(),
                ),
            };
            self.push_source(
                InfoCategory::FontsAndLibraries,
                DataSourceKind::File,
                location,
                status,
                purpose_en,
                purpose_ru,
                summary,
                started,
            );
            gfx.gui_libraries.push(LibraryProbeInfo {
                name: lib_name,
                found_path,
                purpose_en,
                purpose_ru,
            });
        }

        gfx
    }
}

impl SystemDisplayProfile {
    /// Collects a complete, non-intrusive profile of the local machine's OS,
    /// security context, display server / output pipeline, monitors, and inspected sources.
    #[must_use]
    pub fn collect() -> Self {
        let probe_env = ProbeEnv::host();
        Self::collect_with_env(&probe_env)
    }

    fn collect_with_env(probe_env: &ProbeEnv) -> Self {
        let started = Instant::now();
        let collected_at = current_timestamp_utc();
        let mut collector = Collector::new(probe_env);

        let os = collector.collect_os();
        let security = collector.collect_security();
        let display_stack = collector.collect_display_stack(&security);
        let graphics = collector.collect_graphics(&security);
        let pipeline = build_display_pipeline(&os, &security, &display_stack, &graphics);

        let total_duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        tracing::debug!(
            method = ?pipeline.primary_method,
            sources = collector.sources.len(),
            duration_ms = total_duration_ms,
            "collected system and display profile"
        );

        Self {
            collected_at,
            total_duration_ms,
            pipeline,
            os,
            security,
            display_stack,
            graphics,
            sources: collector.sources,
            warnings: collector.warnings,
        }
    }

    /// Aggregates access status counts across all inspected data sources.
    #[must_use]
    pub fn sources_summary(&self) -> DataSourcesSummary {
        let mut summary = DataSourcesSummary {
            total: self.sources.len(),
            ..DataSourcesSummary::default()
        };
        for src in &self.sources {
            match src.status {
                SourceAccessStatus::Read | SourceAccessStatus::Found => summary.read_or_found += 1,
                SourceAccessStatus::Missing | SourceAccessStatus::Unset => {
                    summary.missing_or_unset += 1;
                }
                SourceAccessStatus::PermissionDenied => summary.permission_denied += 1,
                SourceAccessStatus::Empty => summary.empty += 1,
                SourceAccessStatus::Error => summary.errors += 1,
            }
        }
        summary
    }

    /// Returns all data source records belonging to a specific UI category.
    #[must_use]
    pub fn sources_by_category(&self, category: InfoCategory) -> Vec<&DataSourceRecord> {
        self.sources
            .iter()
            .filter(|s| s.category == category)
            .collect()
    }

    /// Number of DRM monitor connectors currently reporting `connected`.
    #[must_use]
    pub fn connected_monitor_count(&self) -> usize {
        self.graphics
            .connectors
            .iter()
            .filter(|c| c.status.eq_ignore_ascii_case("connected"))
            .count()
    }

    /// Formats the complete categorized profile for CLI output or `.txt` export.
    #[must_use]
    pub fn format_human(&self, lang: Language, include_debug: bool) -> String {
        let mut out = String::with_capacity(4096);
        let summary = self.sources_summary();

        match lang {
            Language::En => {
                let _ = writeln!(out, "=== System & Display Stack Profile ===");
                let _ = writeln!(
                    out,
                    "Collected at: {} UTC | Duration: {} ms | Sources: {} ({} read/found, {} missing/unset, {} denied)",
                    self.collected_at,
                    self.total_duration_ms,
                    summary.total,
                    summary.read_or_found,
                    summary.missing_or_unset,
                    summary.permission_denied
                );
                let _ = writeln!(out);
                let _ = writeln!(
                    out,
                    "[How Display Works on This Machine] ({})",
                    self.pipeline.primary_method.badge(lang)
                );
            }
            Language::Ru => {
                let _ = writeln!(out, "=== Профиль системы и графического стека ===");
                let _ = writeln!(
                    out,
                    "Снято: {} UTC | Время сбора: {} мс | Источников: {} ({} прочитано/найдено, {} отсутствует/не задано, {} нет прав)",
                    self.collected_at,
                    self.total_duration_ms,
                    summary.total,
                    summary.read_or_found,
                    summary.missing_or_unset,
                    summary.permission_denied
                );
                let _ = writeln!(out);
                let _ = writeln!(
                    out,
                    "[Как работает вывод на экран на этой машине] ({})",
                    self.pipeline.primary_method.badge(lang)
                );
            }
        }

        let _ = writeln!(out, "  {}", self.pipeline.headline(lang));
        for (idx, stage) in self.pipeline.stages.iter().enumerate() {
            let _ = writeln!(
                out,
                "  {}. {}: {} — {}",
                idx + 1,
                stage.stage_name(lang),
                stage.value,
                stage.explanation(lang)
            );
        }

        // Category 1: OS & Platform
        let _ = writeln!(out);
        let _ = writeln!(out, "[1] {}", InfoCategory::OsPlatform.title(lang));
        let _ = writeln!(
            out,
            "  Distro: {} (id={}, version={}, codename={})",
            opt_or_na(self.os.distro_pretty_name.as_deref()),
            opt_or_na(self.os.distro_id.as_deref()),
            opt_or_na(self.os.distro_version.as_deref()),
            opt_or_na(self.os.distro_codename.as_deref()),
        );
        if let Some(astra) = &self.os.astra_version {
            let _ = writeln!(out, "  Astra Version: {astra}");
        }
        let _ = writeln!(
            out,
            "  Kernel: {} | Arch: {} | glibc: {} | Init (PID 1): {}",
            opt_or_na(self.os.kernel_release.as_deref()),
            self.os.arch,
            opt_or_na(self.os.glibc_version.as_deref()),
            opt_or_na(self.os.init_process.as_deref()),
        );
        let _ = writeln!(
            out,
            "  Hostname: {} | Uptime: {} | Hardware/VM: {} | Container: {}",
            opt_or_na(self.os.hostname.as_deref()),
            self.os
                .uptime_seconds
                .map_or_else(|| "N/A".to_owned(), format_uptime),
            opt_or_na(self.os.virtualization_hint.as_deref()),
            opt_or_na(self.os.container_runtime.as_deref()),
        );

        // Category 2: Security & Session
        let _ = writeln!(out);
        let _ = writeln!(out, "[2] {}", InfoCategory::SecurityAndSession.title(lang));
        let _ = writeln!(
            out,
            "  User: {} (UID={}, GID={}) | Remote: {} | TERM: {}",
            opt_or_na(self.security.username.as_deref()),
            opt_num(self.security.uid),
            opt_num(self.security.gid),
            opt_or_na(self.security.remote_session_kind.as_deref()),
            opt_or_na(self.security.term.as_deref()),
        );
        let _ = writeln!(
            out,
            "  /proc hidepid: {} | PARSEC: {} | Astra ЗПС (/etc/digsig): {} | LSM/MAC attr: {}",
            opt_or_na(self.security.proc_hidepid.as_deref()),
            yes_no(self.security.parsec_detected),
            yes_no(self.security.astra_digsig_dir_present),
            opt_or_na(self.security.parsec_attr.as_deref()),
        );
        let _ = writeln!(
            out,
            "  AppArmor: {} (profile={}) | SELinux: {}",
            self.security.apparmor_enabled.map_or("N/A", |v| if v {
                "enabled"
            } else {
                "disabled"
            }),
            opt_or_na(self.security.apparmor_profile.as_deref()),
            opt_or_na(self.security.selinux_mode.as_deref()),
        );

        // Category 3: Display Server & Stack
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "[3] {}",
            InfoCategory::DisplayServerAndStack.title(lang)
        );
        let _ = writeln!(
            out,
            "  Session: type={} | desktop={} | session={} | seat={} | VT={}",
            opt_or_na(self.display_stack.session_type.as_deref()),
            opt_or_na(self.display_stack.current_desktop.as_deref()),
            opt_or_na(self.display_stack.desktop_session.as_deref()),
            opt_or_na(self.display_stack.seat.as_deref()),
            opt_or_na(self.display_stack.vtnr.as_deref()),
        );
        let _ = writeln!(
            out,
            "  Env: DISPLAY={} | WAYLAND_DISPLAY={} | XAUTHORITY={}",
            opt_or_na(self.display_stack.display_env.as_deref()),
            opt_or_na(self.display_stack.wayland_display_env.as_deref()),
            opt_or_na(self.display_stack.xauthority_env.as_deref()),
        );
        if !self.display_stack.toolkit_hints.is_empty() {
            let hints: Vec<String> = self
                .display_stack
                .toolkit_hints
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            let _ = writeln!(out, "  Toolkit overrides: {}", hints.join(", "));
        }
        let _ = writeln!(
            out,
            "  Running display processes ({}):",
            self.display_stack.processes.len()
        );
        if self.display_stack.processes.is_empty() {
            let _ = writeln!(out, "    (none detected)");
        } else {
            for proc_info in &self.display_stack.processes {
                let _ = writeln!(
                    out,
                    "    - [{}] {} (PID {}) {}",
                    proc_info.role.label(lang),
                    proc_info.comm,
                    proc_info.pid,
                    shorten_single_line(&proc_info.cmdline, 90)
                );
            }
        }
        let _ = writeln!(
            out,
            "  Discovered display sockets ({}):",
            self.display_stack.sockets.len()
        );
        if self.display_stack.sockets.is_empty() {
            let _ = writeln!(out, "    (none detected)");
        } else {
            for sock in &self.display_stack.sockets {
                let _ = writeln!(
                    out,
                    "    - [{}] {} (accessible={})",
                    sock.kind.label(),
                    sock.path,
                    yes_no(sock.accessible)
                );
            }
        }
        let _ = writeln!(
            out,
            "  XAUTHORITY candidates ({}):",
            self.display_stack.auth_candidates.len()
        );
        for auth in &self.display_stack.auth_candidates {
            let size_text = auth
                .size_bytes
                .map_or_else(String::new, |b| format!(", {b} B"));
            let _ = writeln!(
                out,
                "    - {} [{}{}]",
                auth.path,
                auth.status.label(lang),
                size_text
            );
        }

        // Category 4: Monitors, GPU, DRM & Framebuffer
        let _ = writeln!(out);
        let _ = writeln!(out, "[4] {}", InfoCategory::GraphicsAndMonitors.title(lang));
        let _ = writeln!(
            out,
            "  DRI nodes (/dev/dri): {}",
            self.graphics.dri_nodes.len()
        );
        for (path, readable) in &self.graphics.dri_nodes {
            let _ = writeln!(out, "    - {path} (readable={})", yes_no(*readable));
        }
        let _ = writeln!(out, "  GPU adapters ({}):", self.graphics.gpus.len());
        for gpu in &self.graphics.gpus {
            let _ = writeln!(
                out,
                "    - {} | driver={} | pci={} | vendor={} | device={}",
                gpu.card_name,
                opt_or_na(gpu.driver.as_deref()),
                opt_or_na(gpu.pci_id.as_deref()),
                opt_or_na(gpu.vendor_id.as_deref()),
                opt_or_na(gpu.device_id.as_deref()),
            );
        }
        let _ = writeln!(
            out,
            "  Monitor connectors ({} total, {} connected):",
            self.graphics.connectors.len(),
            self.connected_monitor_count()
        );
        for conn in &self.graphics.connectors {
            let alias = conn.randr_alias();
            let display_name = if alias != conn.name {
                format!("{} (randr={alias})", conn.name)
            } else {
                conn.name.clone()
            };
            let _ = writeln!(
                out,
                "    - {} | status={} | enabled={} | dpms={} | mode={} ({} modes) | edid={}",
                display_name,
                conn.status,
                opt_or_na(conn.enabled.as_deref()),
                opt_or_na(conn.dpms.as_deref()),
                opt_or_na(conn.preferred_mode.as_deref()),
                conn.mode_count,
                conn.edid_bytes
                    .map_or_else(|| "none".to_owned(), |b| format!("{b} B"))
            );
        }
        let _ = writeln!(
            out,
            "  Framebuffers (/dev/fb*): {}",
            self.graphics.framebuffers.len()
        );
        for fb in &self.graphics.framebuffers {
            let _ = writeln!(
                out,
                "    - {} | driver={} | size={} | bpp={}",
                fb.name,
                opt_or_na(fb.driver_name.as_deref()),
                opt_or_na(fb.virtual_size.as_deref()),
                opt_or_na(fb.bits_per_pixel.as_deref()),
            );
        }

        // Category 5: Fonts & GUI Runtime Libraries
        let _ = writeln!(out);
        let _ = writeln!(out, "[5] {}", InfoCategory::FontsAndLibraries.title(lang));
        let _ = writeln!(
            out,
            "  Cyrillic font matches ({}): {}",
            self.graphics.cyrillic_font_matches.len(),
            if self.graphics.cyrillic_font_matches.is_empty() {
                "none found (embedded fallback will be used)".to_owned()
            } else {
                self.graphics.cyrillic_font_matches.join(", ")
            }
        );
        let _ = writeln!(out, "  GUI dlopen libraries:");
        for lib in &self.graphics.gui_libraries {
            let _ = writeln!(
                out,
                "    - {:<24} {} ({})",
                lib.name,
                lib.found_path.as_deref().unwrap_or("MISSING"),
                lib.purpose(lang)
            );
        }

        // Provenance: All inspected files, directories, proc/sys nodes, env vars
        let _ = writeln!(out);
        match lang {
            Language::En => {
                let _ = writeln!(
                    out,
                    "[Data Sources: Files, Directories & Probes Used ({})]",
                    self.sources.len()
                );
            }
            Language::Ru => {
                let _ = writeln!(
                    out,
                    "[Источники данных: использованные файлы, директории и пробы ({})]",
                    self.sources.len()
                );
            }
        }
        for src in &self.sources {
            if include_debug {
                let _ = writeln!(
                    out,
                    "  - [{} | {:<10}] {} -> {} ({} us) | {} | {}",
                    src.status.label(lang),
                    src.kind.label(lang),
                    src.location,
                    src.summary,
                    src.duration_us,
                    src.purpose(lang),
                    src.category.title(lang),
                );
            } else {
                let _ = writeln!(
                    out,
                    "  - [{} | {:<10}] {} -> {} ({})",
                    src.status.label(lang),
                    src.kind.label(lang),
                    src.location,
                    src.summary,
                    src.purpose(lang),
                );
            }
        }

        if include_debug {
            let _ = writeln!(out);
            let _ = writeln!(out, "[Debug Diagnostics]");
            let _ = writeln!(
                out,
                "  Kernel cmdline (redacted): {}",
                opt_or_na(self.os.kernel_cmdline.as_deref())
            );
            let _ = writeln!(
                out,
                "  Kernel version string: {}",
                opt_or_na(self.os.kernel_version.as_deref())
            );
            if !self.warnings.is_empty() {
                for w in &self.warnings {
                    let _ = writeln!(out, "  Warning: {w}");
                }
            }
        }

        out
    }
}

/// Synthesizes a human-readable "How Display Works on This Machine" pipeline summary.
#[must_use]
pub fn build_display_pipeline(
    os: &OsPlatformInfo,
    security: &SecurityContextInfo,
    stack: &DisplayStackInfo,
    gfx: &GraphicsOutputsInfo,
) -> DisplayPipelineSummary {
    let has_xorg_proc = stack
        .processes
        .iter()
        .any(|p| p.comm.eq_ignore_ascii_case("Xorg") || p.comm.eq_ignore_ascii_case("X"));
    let has_xwayland_proc = stack
        .processes
        .iter()
        .any(|p| p.comm.eq_ignore_ascii_case("Xwayland"));
    let has_wayland_compositor = stack
        .processes
        .iter()
        .any(|p| p.role == DisplayProcessRole::WaylandCompositor);
    let has_xvfb = stack
        .processes
        .iter()
        .any(|p| p.comm.eq_ignore_ascii_case("Xvfb"));
    let has_xvnc = stack
        .processes
        .iter()
        .any(|p| p.comm.to_ascii_lowercase().contains("vnc"));
    let has_xrdp = stack
        .processes
        .iter()
        .any(|p| p.comm.to_ascii_lowercase().contains("xrdp"));

    let has_x11_socket = stack.sockets.iter().any(|s| {
        matches!(
            s.kind,
            DisplaySocketKind::X11Filesystem | DisplaySocketKind::X11Abstract
        )
    });
    let has_wayland_socket = stack
        .sockets
        .iter()
        .any(|s| s.kind == DisplaySocketKind::Wayland);
    let session_is_wayland = stack
        .session_type
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("wayland"));
    let session_is_x11 = stack
        .session_type
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("x11"));
    let display_is_ssh_forward = stack
        .display_env
        .as_deref()
        .is_some_and(|d| d.starts_with("localhost:") || d.contains("127.0.0.1:"));

    let primary_method = if security.remote_session_kind.as_deref() == Some("XRDP") || has_xrdp {
        PrimaryDisplayMethod::RemoteRdp
    } else if security.remote_session_kind.as_deref() == Some("VNC") || has_xvnc {
        PrimaryDisplayMethod::RemoteVnc
    } else if display_is_ssh_forward && security.remote_session_kind.as_deref() == Some("SSH") {
        PrimaryDisplayMethod::RemoteX11Ssh
    } else if session_is_wayland
        || stack.wayland_display_env.is_some()
        || has_wayland_compositor
        || has_wayland_socket
    {
        if has_xwayland_proc || stack.display_env.is_some() || has_x11_socket {
            PrimaryDisplayMethod::WaylandWithXWayland
        } else {
            PrimaryDisplayMethod::WaylandNativeOnly
        }
    } else if has_xvfb && !has_xorg_proc {
        PrimaryDisplayMethod::VirtualXvfb
    } else if session_is_x11 || has_xorg_proc || stack.display_env.is_some() || has_x11_socket {
        PrimaryDisplayMethod::XorgNative
    } else if !gfx.gpus.is_empty() || !gfx.dri_nodes.is_empty() {
        PrimaryDisplayMethod::LinuxKmsDrmConsole
    } else if !gfx.framebuffers.is_empty() {
        PrimaryDisplayMethod::LinuxFramebufferConsole
    } else {
        PrimaryDisplayMethod::HeadlessNoDisplay
    };

    let (headline_en, headline_ru) = match primary_method {
        PrimaryDisplayMethod::WaylandWithXWayland => (
            "Wayland compositor drives the screen directly via DRM/KMS, while XWayland bridges X11 apps.".to_owned(),
            "Wayland-композитор выводит кадры напрямую через DRM/KMS, а XWayland обслуживает X11-приложения.".to_owned(),
        ),
        PrimaryDisplayMethod::WaylandNativeOnly => (
            "Native Wayland compositor drives the display without an active X11/XWayland server.".to_owned(),
            "Экран обслуживается нативным Wayland-композитором без активного X11/XWayland сервера.".to_owned(),
        ),
        PrimaryDisplayMethod::XorgNative => (
            "Xorg X11 server manages windows, pixmaps, and cursors and outputs to the display via DRM/KMS.".to_owned(),
            "Сервер Xorg (X11) управляет окнами, пиксмапами и курсорами и выводит изображение через DRM/KMS.".to_owned(),
        ),
        PrimaryDisplayMethod::RemoteX11Ssh => (
            "X11 traffic is forwarded over SSH to a remote X server on the client machine.".to_owned(),
            "Графика X11 пробрасывается по SSH на удалённый X-сервер клиентской машины.".to_owned(),
        ),
        PrimaryDisplayMethod::RemoteRdp => (
            "Graphical output is rendered into an xrdp remote desktop session.".to_owned(),
            "Графический вывод формируется внутри удалённой сессии рабочего стола xrdp.".to_owned(),
        ),
        PrimaryDisplayMethod::RemoteVnc => (
            "Graphical output is rendered into a virtual VNC (Xvnc) framebuffer.".to_owned(),
            "Графический вывод формируется в виртуальном фреймбуфере VNC (Xvnc).".to_owned(),
        ),
        PrimaryDisplayMethod::VirtualXvfb => (
            "Display output is running inside an in-memory virtual Xvfb framebuffer (no physical screen).".to_owned(),
            "Вывод работает в виртуальном Xvfb в оперативной памяти (без физического монитора).".to_owned(),
        ),
        PrimaryDisplayMethod::LinuxKmsDrmConsole => (
            "No X11/Wayland session is active; kernel DRM/KMS drives console output directly.".to_owned(),
            "Активной сессии X11/Wayland нет; вывод в консоль идёт напрямую через ядерный DRM/KMS.".to_owned(),
        ),
        PrimaryDisplayMethod::LinuxFramebufferConsole => (
            "No X11/Wayland/DRM server detected; output uses legacy Linux framebuffer (/dev/fb*).".to_owned(),
            "Серверы X11/Wayland/DRM не обнаружены; используется классический фреймбуфер Linux (/dev/fb*).".to_owned(),
        ),
        PrimaryDisplayMethod::HeadlessNoDisplay => (
            "Headless environment with no active graphical server or physical display outputs detected.".to_owned(),
            "Headless-окружение без активного графического сервера и физических видеовыходов.".to_owned(),
        ),
        PrimaryDisplayMethod::Unknown => (
            "Display pipeline could not be classified with certainty.".to_owned(),
            "Не удалось однозначно классифицировать конвейер вывода графики.".to_owned(),
        ),
    };

    let os_label = os
        .distro_pretty_name
        .clone()
        .unwrap_or_else(|| "Linux".to_owned());
    let kernel_label = os
        .kernel_release
        .clone()
        .unwrap_or_else(|| "unknown kernel".to_owned());

    let session_label = format!(
        "{} / {}",
        stack.session_type.as_deref().unwrap_or("tty/none"),
        stack.current_desktop.as_deref().unwrap_or("no desktop")
    );

    let server_names: Vec<String> = stack
        .processes
        .iter()
        .map(|p| format!("{} ({})", p.comm, p.pid))
        .collect();
    let server_value = if server_names.is_empty() {
        primary_method.badge(Language::En).to_owned()
    } else {
        server_names.join(", ")
    };

    let transport_value = format!(
        "DISPLAY={}, WAYLAND={}, {} socket(s)",
        stack.display_env.as_deref().unwrap_or("unset"),
        stack.wayland_display_env.as_deref().unwrap_or("unset"),
        stack.sockets.len()
    );

    let gpu_value = if gfx.gpus.is_empty() {
        if !gfx.framebuffers.is_empty() {
            format!("{} framebuffer(s)", gfx.framebuffers.len())
        } else {
            "none / virtual".to_owned()
        }
    } else {
        gfx.gpus
            .iter()
            .map(|g| format!("{} ({})", g.card_name, g.driver.as_deref().unwrap_or("?")))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let connected: Vec<String> = gfx
        .connectors
        .iter()
        .filter(|c| c.status.eq_ignore_ascii_case("connected"))
        .map(|c| {
            format!(
                "{} ({})",
                c.name,
                c.preferred_mode.as_deref().unwrap_or("connected")
            )
        })
        .collect();
    let monitor_value = if connected.is_empty() {
        format!("0 connected ({} connectors)", gfx.connectors.len())
    } else {
        connected.join(", ")
    };

    let stages = vec![
        PipelineStage {
            stage_en: "OS & Kernel",
            stage_ru: "ОС и ядро",
            value: format!("{os_label} ({kernel_label}, {})", os.arch),
            explanation_en: "Base Linux kernel, ABI (glibc), and hardware/VM platform.".to_owned(),
            explanation_ru: "Базовое ядро Linux, ABI (glibc) и платформа оборудования/VM."
                .to_owned(),
        },
        PipelineStage {
            stage_en: "Session & Desktop",
            stage_ru: "Сессия и окружение",
            value: session_label,
            explanation_en: "Active user session type and desktop environment.".to_owned(),
            explanation_ru: "Активный тип пользовательской сессии и среда рабочего стола."
                .to_owned(),
        },
        PipelineStage {
            stage_en: "Display Server / Compositor",
            stage_ru: "Оконный сервер / Композитор",
            value: server_value,
            explanation_en: "Processes owning windows, buffers, and screen composition.".to_owned(),
            explanation_ru: "Процессы, управляющие окнами, буферами и композитингом экрана."
                .to_owned(),
        },
        PipelineStage {
            stage_en: "IPC Transport & Auth",
            stage_ru: "Сокеты и авторизация",
            value: transport_value,
            explanation_en: "UNIX/abstract sockets and XAUTHORITY channels connecting apps."
                .to_owned(),
            explanation_ru: "UNIX/абстрактные сокеты и каналы XAUTHORITY для подключения программ."
                .to_owned(),
        },
        PipelineStage {
            stage_en: "GPU / DRM / Framebuffer",
            stage_ru: "GPU / DRM / Фреймбуфер",
            value: gpu_value,
            explanation_en: "Kernel graphics drivers pushing frames to display outputs.".to_owned(),
            explanation_ru: "Ядерные видеодрайверы, передающие кадры на видеовыходы.".to_owned(),
        },
        PipelineStage {
            stage_en: "Monitors / Outputs",
            stage_ru: "Мониторы / Выходы",
            value: monitor_value,
            explanation_en: "Physical or virtual display connectors exposed by KMS.".to_owned(),
            explanation_ru: "Физические или виртуальные видеовыходы, видимые ядру через KMS."
                .to_owned(),
        },
    ];

    DisplayPipelineSummary {
        primary_method,
        headline_en,
        headline_ru,
        stages,
    }
}

/// Redacts sensitive key-value arguments and secrets from command lines or kernel boot strings.
#[must_use]
pub fn redact_sensitive_cmdline(raw: &str) -> String {
    let sensitive_keys = [
        "password",
        "passwd",
        "pass",
        "token",
        "secret",
        "cookie",
        "apikey",
        "api_key",
        "api-key",
        "auth",
        "bearer",
        "private_key",
        "private-key",
    ];

    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut redact_next = false;

    for token in tokens {
        if redact_next {
            out.push("***REDACTED***".to_owned());
            redact_next = false;
            continue;
        }

        if let Some((left, _right)) = token.split_once('=') {
            let lower_left = left.to_ascii_lowercase();
            if sensitive_keys.iter().any(|k| lower_left.contains(k)) {
                out.push(format!("{left}=***REDACTED***"));
                continue;
            }
        }

        let lower = token.to_ascii_lowercase();
        if lower.starts_with('-') && sensitive_keys.iter().any(|k| lower.contains(k)) {
            out.push(token.to_owned());
            redact_next = true;
            continue;
        }

        out.push(token.to_owned());
    }

    out.join(" ")
}

/// Parses `/etc/os-release` key-value pairs, stripping quotes and ignoring comments.
#[must_use]
pub fn parse_os_release(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let cleaned = val.trim().trim_matches('"').trim_matches('\'').to_owned();
        map.insert(key.trim().to_owned(), cleaned);
    }
    map
}

/// Extracts the `hidepid=...` mount option for `/proc` from `/proc/mounts`.
#[must_use]
pub fn parse_proc_mounts_hidepid(content: &str) -> Option<String> {
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let _src = parts.next()?;
        let target = parts.next()?;
        let fstype = parts.next()?;
        let options = parts.next()?;
        if target == "/proc" && fstype == "proc" {
            for opt in options.split(',') {
                if let Some(val) = opt.strip_prefix("hidepid=") {
                    return Some(val.to_owned());
                }
            }
            return Some("0 (default)".to_owned());
        }
    }
    None
}

/// Extracts real `Uid` and `Gid` from `/proc/self/status`.
#[must_use]
pub fn parse_proc_status_uid_gid(content: &str) -> (Option<u32>, Option<u32>) {
    let mut uid = None;
    let mut gid = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            uid = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u32>().ok());
        } else if let Some(rest) = line.strip_prefix("Gid:") {
            gid = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u32>().ok());
        }
    }
    (uid, gid)
}

/// Extracts abstract X11 and Wayland sockets from `/proc/net/unix`.
#[must_use]
pub fn parse_proc_net_unix_display_sockets(content: &str) -> Vec<DisplaySocketInfo> {
    let mut seen = BTreeSet::new();
    let mut sockets = Vec::new();
    for line in content.lines().skip(1) {
        let Some(path) = line.split_whitespace().nth(7) else {
            continue;
        };
        let kind = if path.starts_with("@/tmp/.X11-unix/X") {
            DisplaySocketKind::X11Abstract
        } else if path.starts_with("/tmp/.X11-unix/X") {
            DisplaySocketKind::X11Filesystem
        } else if path.contains("/wayland-") && !path.ends_with(".lock") {
            DisplaySocketKind::Wayland
        } else {
            continue;
        };
        if seen.insert((kind, path.to_owned())) {
            sockets.push(DisplaySocketInfo {
                kind,
                path: path.to_owned(),
                accessible: true,
            });
        }
    }
    sockets
}

/// Classifies well-known display server, compositor, window manager, and display manager processes.
#[must_use]
pub fn classify_display_process(comm: &str) -> Option<DisplayProcessRole> {
    match comm {
        "Xorg" | "X" | "Xwayland" => Some(DisplayProcessRole::DisplayServer),
        "gnome-shell" | "mutter" | "kwin_wayland" | "sway" | "Hyprland" | "weston" | "wayfire"
        | "river" | "labwc" | "niri" => Some(DisplayProcessRole::WaylandCompositor),
        "fly-wm" | "kwin_x11" | "xfwm4" | "openbox" | "i3" | "marco" | "metacity" | "fluxbox"
        | "bspwm" | "awesome" => Some(DisplayProcessRole::WindowManager),
        "gdm" | "gdm3" | "sddm" | "lightdm" | "fly-dm" | "lxdm" | "greetd" => {
            Some(DisplayProcessRole::DisplayManager)
        }
        "Xvnc" | "Xtigervnc" | "Xtightvnc" | "xrdp" | "xrdp-sesman" | "Xorgxrdp" | "Xvfb" => {
            Some(DisplayProcessRole::RemoteDisplayServer)
        }
        _ => None,
    }
}

/// Attempts to infer the installed `glibc` version from `/proc/self/maps` libc paths.
#[must_use]
pub fn parse_glibc_from_maps(maps: &str, root: &Path) -> Option<String> {
    for line in maps.lines() {
        let Some(path_str) = line.split_whitespace().nth(5) else {
            continue;
        };
        if !path_str.contains("libc") || !path_str.contains(".so") {
            continue;
        }
        // Older distros (Astra 1.7 / Debian 10): `/lib/x86_64-linux-gnu/libc-2.28.so`
        if let Some(ver) = extract_libc_dash_version(path_str) {
            return Some(ver);
        }
        // Newer distros (Ubuntu 24/26, Astra 1.8): `/usr/lib/x86_64-linux-gnu/libc.so.6`
        // Inspect the symlink target or read the embedded GLIBC version banner safely.
        let full = root.join(path_str.trim_start_matches('/'));
        if let Ok(target) = fs::read_link(&full) {
            let target_s = target.to_string_lossy();
            if let Some(ver) = extract_libc_dash_version(&target_s) {
                return Some(ver);
            }
        }
        if let Ok(Some(v)) = scan_glibc_banner_in_binary(&full) {
            return Some(v);
        }
        return Some(format!("present ({path_str})"));
    }
    None
}

fn extract_libc_dash_version(path_str: &str) -> Option<String> {
    let fname = Path::new(path_str).file_name()?.to_str()?;
    let rest = fname.strip_prefix("libc-")?;
    let ver = rest.strip_suffix(".so")?;
    if !ver.is_empty() && ver.chars().all(|c| c.is_ascii_digit() || c == '.') {
        Some(ver.to_owned())
    } else {
        None
    }
}

fn scan_glibc_banner_in_binary(path: &Path) -> io::Result<Option<String>> {
    // Bounded read (up to 4 MiB) looking for "GNU C Library ... release version X.YY"
    let data = fs::read(path)?;
    let needle = b"release version ";
    if let Some(pos) = data.windows(needle.len()).position(|w| w == needle) {
        let start = pos + needle.len();
        let slice = &data[start..data.len().min(start + 16)];
        let ver: String = slice
            .iter()
            .copied()
            .take_while(|b| b.is_ascii_digit() || *b == b'.')
            .map(char::from)
            .collect();
        let trimmed = ver.trim_end_matches('.');
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_owned()));
        }
    }
    Ok(None)
}

fn read_drm_gpu_card(name: &str, entry_path: &Path) -> GpuAdapterInfo {
    let device_dir = entry_path.join("device");
    let driver = fs::read_link(device_dir.join("driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    let uevent = read_trimmed_opt(&device_dir.join("uevent"));
    let mut uevent_driver = None;
    let mut pci_id = None;
    if let Some(text) = uevent {
        for line in text.lines() {
            if let Some(val) = line.strip_prefix("DRIVER=") {
                uevent_driver = Some(val.to_owned());
            } else if let Some(val) = line.strip_prefix("PCI_ID=") {
                pci_id = Some(val.to_owned());
            }
        }
    }
    GpuAdapterInfo {
        card_name: name.to_owned(),
        driver: driver.or(uevent_driver),
        pci_id,
        vendor_id: read_trimmed_opt(&device_dir.join("vendor")),
        device_id: read_trimmed_opt(&device_dir.join("device")),
    }
}

fn read_drm_connector(name: &str, entry_path: &Path) -> MonitorConnectorInfo {
    let status = read_trimmed_opt(&entry_path.join("status")).unwrap_or_else(|| "unknown".into());
    let enabled = read_trimmed_opt(&entry_path.join("enabled"));
    let dpms = read_trimmed_opt(&entry_path.join("dpms"));
    let modes_raw = read_trimmed_opt(&entry_path.join("modes"));
    let (preferred_mode, mode_count) = match modes_raw {
        Some(text) => {
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            (lines.first().map(|s| (*s).to_owned()), lines.len())
        }
        None => (None, 0),
    };
    let edid_bytes = fs::read(entry_path.join("edid"))
        .ok()
        .filter(|b| !b.is_empty())
        .map(|b| b.len());

    MonitorConnectorInfo {
        name: name.to_owned(),
        status,
        enabled,
        dpms,
        preferred_mode,
        mode_count,
        edid_bytes,
    }
}

fn is_drm_card_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("card") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn is_drm_connector_name(name: &str) -> bool {
    let Some((prefix, suffix)) = name.split_once('-') else {
        return false;
    };
    is_drm_card_name(prefix) && !suffix.is_empty()
}

fn is_framebuffer_device_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("fb") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn collect_cyrillic_font_candidates(dir: &Path, depth: usize, out: &mut BTreeSet<String>) {
    if depth > 3 || out.len() >= 12 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten().take(MAX_DIR_ENTRIES) {
        if out.len() >= 12 {
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_cyrillic_font_candidates(&path, depth + 1, out);
        } else if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
            let lower = fname.to_ascii_lowercase();
            let is_font = lower.ends_with(".ttf") || lower.ends_with(".otf");
            let is_known_cyrillic = lower.contains("dejavusans")
                || lower.contains("liberationsans")
                || lower.contains("ptsans")
                || lower.contains("ubuntu")
                || lower.contains("astra")
                || lower.contains("notosans");
            if is_font && is_known_cyrillic {
                out.insert(fname.to_owned());
            }
        }
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> io::Result<String> {
    use std::io::Read as _;
    let file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(u64::try_from(max_bytes).unwrap_or(u64::MAX))
        .read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn read_trimmed_opt(path: &Path) -> Option<String> {
    read_bounded_utf8(path, 4096)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn format_proc_cmdline(bytes: &[u8]) -> String {
    bytes
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_uptime_seconds(raw: &str) -> Option<u64> {
    let first = raw.split_whitespace().next()?;
    let whole = first.split('.').next()?;
    whole.parse::<u64>().ok()
}

fn classify_io_error(err: &io::Error) -> SourceAccessStatus {
    match err.kind() {
        io::ErrorKind::NotFound => SourceAccessStatus::Missing,
        io::ErrorKind::PermissionDenied => SourceAccessStatus::PermissionDenied,
        _ => SourceAccessStatus::Error,
    }
}

fn shorten_single_line(text: &str, max_chars: usize) -> String {
    let single: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let trimmed = single.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let prefix: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{prefix}...")
    }
}

fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3600;
    let mins = (seconds % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

fn opt_or_na(val: Option<&str>) -> &str {
    val.unwrap_or("N/A")
}

fn opt_num(val: Option<u32>) -> String {
    val.map_or_else(|| "N/A".to_owned(), |v| v.to_string())
}

const fn yes_no(val: bool) -> &'static str {
    if val {
        "yes"
    } else {
        "no"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ubuntu_and_astra_os_release() {
        let ubuntu = r#"
# comment
PRETTY_NAME="Ubuntu 24.04.1 LTS"
ID=ubuntu
VERSION_ID="24.04"
VERSION_CODENAME=noble
"#;
        let map = parse_os_release(ubuntu);
        assert_eq!(
            map.get("PRETTY_NAME").map(String::as_str),
            Some("Ubuntu 24.04.1 LTS")
        );
        assert_eq!(map.get("ID").map(String::as_str), Some("ubuntu"));
        assert_eq!(
            map.get("VERSION_CODENAME").map(String::as_str),
            Some("noble")
        );

        let astra = "PRETTY_NAME='Astra Linux (Orel 1.7)'\nID=astra\nVERSION_ID=\"1.7_x86-64\"\n";
        let astra_map = parse_os_release(astra);
        assert_eq!(astra_map.get("ID").map(String::as_str), Some("astra"));
        assert_eq!(
            astra_map.get("PRETTY_NAME").map(String::as_str),
            Some("Astra Linux (Orel 1.7)")
        );
    }

    #[test]
    fn parses_proc_mounts_hidepid_variants() {
        assert_eq!(
            parse_proc_mounts_hidepid("proc /proc proc rw,nosuid,nodev,noexec,hidepid=2 0 0\n"),
            Some("2".to_owned())
        );
        assert_eq!(
            parse_proc_mounts_hidepid("proc /proc proc rw,hidepid=invisible 0 0\n"),
            Some("invisible".to_owned())
        );
        assert_eq!(
            parse_proc_mounts_hidepid("proc /proc proc rw,relatime 0 0\n"),
            Some("0 (default)".to_owned())
        );
        assert_eq!(parse_proc_mounts_hidepid("sysfs /sys sysfs rw 0 0\n"), None);
    }

    #[test]
    fn parses_proc_net_unix_display_sockets() {
        let fixture = "\
Num       RefCount Protocol Flags    Type St Inode Path
00000000: 00000002 00000000 00010000 0001 01 12345 @/tmp/.X11-unix/X0
00000001: 00000002 00000000 00010000 0001 01 12346 /tmp/.X11-unix/X1
00000002: 00000002 00000000 00010000 0001 01 12347 /run/user/1000/wayland-0
00000003: 00000002 00000000 00010000 0001 01 12348 /run/user/1000/wayland-0.lock
00000004: 00000002 00000000 00010000 0001 01 12349 /run/dbus/system_bus_socket
";
        let sockets = parse_proc_net_unix_display_sockets(fixture);
        assert_eq!(sockets.len(), 3);
        assert_eq!(sockets[0].kind, DisplaySocketKind::X11Abstract);
        assert_eq!(sockets[0].path, "@/tmp/.X11-unix/X0");
        assert_eq!(sockets[1].kind, DisplaySocketKind::X11Filesystem);
        assert_eq!(sockets[1].path, "/tmp/.X11-unix/X1");
        assert_eq!(sockets[2].kind, DisplaySocketKind::Wayland);
        assert_eq!(sockets[2].path, "/run/user/1000/wayland-0");
    }

    #[test]
    fn redacts_sensitive_cmdline_tokens_and_flags() {
        let input = "app --token=abc123 --password supersecret --api-key=xyz -u user normal_arg";
        let redacted = redact_sensitive_cmdline(input);
        assert!(redacted.contains("--token=***REDACTED***"));
        assert!(redacted.contains("--password ***REDACTED***"));
        assert!(redacted.contains("--api-key=***REDACTED***"));
        assert!(redacted.contains("-u user normal_arg"));
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("supersecret"));
        assert!(!redacted.contains("xyz"));
    }

    #[test]
    fn classifies_display_pipelines_accurately() {
        let os = OsPlatformInfo {
            distro_pretty_name: Some("Ubuntu 24.04".into()),
            kernel_release: Some("6.8.0".into()),
            arch: "x86_64",
            ..OsPlatformInfo::default()
        };
        let sec = SecurityContextInfo::default();
        let gfx = GraphicsOutputsInfo::default();

        // Wayland + XWayland
        let wl_xwl = DisplayStackInfo {
            session_type: Some("wayland".into()),
            display_env: Some(":0".into()),
            wayland_display_env: Some("wayland-0".into()),
            ..DisplayStackInfo::default()
        };
        assert_eq!(
            build_display_pipeline(&os, &sec, &wl_xwl, &gfx).primary_method,
            PrimaryDisplayMethod::WaylandWithXWayland
        );

        // Native Wayland only
        let wl_only = DisplayStackInfo {
            session_type: Some("wayland".into()),
            wayland_display_env: Some("wayland-0".into()),
            ..DisplayStackInfo::default()
        };
        assert_eq!(
            build_display_pipeline(&os, &sec, &wl_only, &gfx).primary_method,
            PrimaryDisplayMethod::WaylandNativeOnly
        );

        // Xorg native
        let xorg = DisplayStackInfo {
            session_type: Some("x11".into()),
            display_env: Some(":0".into()),
            ..DisplayStackInfo::default()
        };
        assert_eq!(
            build_display_pipeline(&os, &sec, &xorg, &gfx).primary_method,
            PrimaryDisplayMethod::XorgNative
        );

        // SSH X11 forwarding
        let ssh_sec = SecurityContextInfo {
            remote_session_kind: Some("SSH".into()),
            ..SecurityContextInfo::default()
        };
        let ssh_stack = DisplayStackInfo {
            display_env: Some("localhost:10.0".into()),
            ..DisplayStackInfo::default()
        };
        assert_eq!(
            build_display_pipeline(&os, &ssh_sec, &ssh_stack, &gfx).primary_method,
            PrimaryDisplayMethod::RemoteX11Ssh
        );

        // DRM console (no X11/Wayland)
        let drm_gfx = GraphicsOutputsInfo {
            gpus: vec![GpuAdapterInfo {
                card_name: "card0".into(),
                driver: Some("i915".into()),
                pci_id: None,
                vendor_id: None,
                device_id: None,
            }],
            ..GraphicsOutputsInfo::default()
        };
        assert_eq!(
            build_display_pipeline(&os, &sec, &DisplayStackInfo::default(), &drm_gfx)
                .primary_method,
            PrimaryDisplayMethod::LinuxKmsDrmConsole
        );

        // Headless
        assert_eq!(
            build_display_pipeline(&os, &sec, &DisplayStackInfo::default(), &gfx).primary_method,
            PrimaryDisplayMethod::HeadlessNoDisplay
        );
    }

    #[test]
    fn synthetic_rootfs_collection_populates_categories_and_provenance() {
        let base = env::temp_dir().join(format!("di-sysinfo-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("etc/parsec")).unwrap();
        fs::create_dir_all(base.join("proc/sys/kernel")).unwrap();
        fs::create_dir_all(base.join("proc/self")).unwrap();
        fs::create_dir_all(base.join("proc/1")).unwrap();
        fs::create_dir_all(base.join("proc/net")).unwrap();
        fs::create_dir_all(base.join("sys/class/drm/card0/device")).unwrap();
        fs::create_dir_all(base.join("sys/class/drm/card0-HDMI-A-1")).unwrap();
        fs::create_dir_all(base.join("sys/class/graphics/fb0")).unwrap();
        fs::create_dir_all(base.join("sys/class/graphics/fbcon")).unwrap();
        fs::create_dir_all(base.join("tmp/.X11-unix")).unwrap();
        fs::create_dir_all(base.join("run/user/1000")).unwrap();
        fs::create_dir_all(base.join("home/tester")).unwrap();

        fs::write(
            base.join("etc/os-release"),
            "PRETTY_NAME=\"Astra Linux 1.8\"\nID=astra\nVERSION_ID=\"1.8\"\n",
        )
        .unwrap();
        fs::write(base.join("proc/sys/kernel/osrelease"), "6.1.90-generic\n").unwrap();
        fs::write(base.join("proc/sys/kernel/hostname"), "astra-box\n").unwrap();
        fs::write(base.join("proc/uptime"), "3665.12 120.00\n").unwrap();
        fs::write(base.join("proc/1/comm"), "systemd\n").unwrap();
        fs::write(
            base.join("proc/self/status"),
            "Uid:\t1000\t1000\nGid:\t1000\t1000\n",
        )
        .unwrap();
        fs::write(
            base.join("proc/self/maps"),
            "7f000000-7f001000 r-xp 00000000 08:01 123 /lib/x86_64-linux-gnu/libc-2.36.so\n",
        )
        .unwrap();
        fs::write(
            base.join("proc/mounts"),
            "proc /proc proc rw,hidepid=2 0 0\n",
        )
        .unwrap();
        fs::write(
            base.join("proc/net/unix"),
            "Num RefCount Protocol Flags Type St Inode Path\n0: 2 0 0 1 1 10 @/tmp/.X11-unix/X0\n",
        )
        .unwrap();
        fs::write(
            base.join("sys/class/drm/card0/device/uevent"),
            "DRIVER=i915\nPCI_ID=8086:9A49\n",
        )
        .unwrap();
        fs::write(
            base.join("sys/class/drm/card0-HDMI-A-1/status"),
            "connected\n",
        )
        .unwrap();
        fs::write(
            base.join("sys/class/drm/card0-HDMI-A-1/enabled"),
            "enabled\n",
        )
        .unwrap();
        fs::write(base.join("sys/class/drm/card0-HDMI-A-1/dpms"), "On\n").unwrap();
        fs::write(
            base.join("sys/class/drm/card0-HDMI-A-1/modes"),
            "1920x1080\n1280x720\n",
        )
        .unwrap();
        fs::write(base.join("sys/class/drm/card0-HDMI-A-1/edid"), [0u8; 128]).unwrap();
        fs::write(base.join("sys/class/graphics/fb0/name"), "i915drmfb\n").unwrap();
        fs::write(
            base.join("sys/class/graphics/fb0/virtual_size"),
            "1920,1080\n",
        )
        .unwrap();
        fs::write(base.join("sys/class/graphics/fb0/bits_per_pixel"), "32\n").unwrap();
        fs::write(
            base.join("home/tester/.Xauthority"),
            b"SUPER_SECRET_COOKIE_BYTES",
        )
        .unwrap();

        let mut env_map = BTreeMap::new();
        env_map.insert("USER".into(), "tester".into());
        env_map.insert("HOME".into(), "/home/tester".into());
        env_map.insert("XDG_RUNTIME_DIR".into(), "/run/user/1000".into());
        env_map.insert("XDG_SESSION_TYPE".into(), "x11".into());
        env_map.insert("XDG_CURRENT_DESKTOP".into(), "Fly".into());
        env_map.insert("DISPLAY".into(), ":0".into());

        let probe_env = ProbeEnv {
            root: base.clone(),
            env_map,
        };
        let profile = SystemDisplayProfile::collect_with_env(&probe_env);
        let _ = fs::remove_dir_all(&base);

        assert_eq!(profile.os.distro_id.as_deref(), Some("astra"));
        assert_eq!(profile.os.glibc_version.as_deref(), Some("2.36"));
        assert_eq!(profile.security.uid, Some(1000));
        assert_eq!(profile.security.proc_hidepid.as_deref(), Some("2"));
        assert!(profile.security.parsec_detected);
        assert_eq!(
            profile.pipeline.primary_method,
            PrimaryDisplayMethod::XorgNative
        );
        assert_eq!(profile.connected_monitor_count(), 1);
        assert_eq!(profile.graphics.gpus.len(), 1);
        assert_eq!(profile.graphics.gpus[0].driver.as_deref(), Some("i915"));
        assert_eq!(profile.graphics.framebuffers.len(), 1);
        assert!(profile.sources.len() >= 20);
        assert!(profile.sources_summary().read_or_found > 0);

        let rendered_en = profile.format_human(Language::En, true);
        let rendered_ru = profile.format_human(Language::Ru, true);
        assert!(rendered_en.contains("/etc/os-release"));
        assert!(rendered_en.contains("card0-HDMI-A-1"));
        assert!(rendered_en.contains("randr=HDMI-1"));
        assert!(rendered_ru.contains("Как работает вывод на экран на этой машине"));
        // Cookie bytes must NEVER appear anywhere in formatted output or source records!
        assert!(!rendered_en.contains("SUPER_SECRET_COOKIE_BYTES"));
        assert!(!rendered_ru.contains("SUPER_SECRET_COOKIE_BYTES"));
    }

    #[test]
    fn drm_connector_to_randr_alias_maps_hdmi_and_dp_names() {
        assert_eq!(drm_connector_to_randr_alias("card1-HDMI-A-1"), "HDMI-1");
        assert_eq!(drm_connector_to_randr_alias("card0-HDMI-B-2"), "HDMI-2");
        assert_eq!(drm_connector_to_randr_alias("card1-DP-1"), "DP-1");
        assert_eq!(drm_connector_to_randr_alias("card0-eDP-1"), "eDP-1");
        assert_eq!(drm_connector_to_randr_alias("VGA-1"), "VGA-1");
    }

    #[test]
    fn live_host_collection_succeeds_without_panics() {
        let profile = SystemDisplayProfile::collect();
        assert!(!profile.collected_at.is_empty());
        assert!(!profile.sources.is_empty());
        assert_eq!(profile.pipeline.stages.len(), 6);
        let rendered = profile.format_human(Language::En, false);
        assert!(rendered.contains("Data Sources: Files, Directories & Probes Used"));
    }
}
