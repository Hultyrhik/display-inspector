//! Pure-Rust environment self-check ("Doctor") engine (task 021).
//!
//! Reuses [`SystemDisplayProfile`] (task 024), [`discover_displays`] /
//! [`resolve_xauthority_for_display`] (task 011), [`X11Backend`] (task 004),
//! [`gpu_wayland`] (task 016), and [`system_explain`] (task 039) with zero
//! duplicate OS/socket/DRM/font probing, zero UI dependencies, zero `unsafe`,
//! and strict non-intrusive behavior:
//! - never opens a GUI window;
//! - never wakes sleeping `XWayland` on-demand;
//! - never exposes raw `XAUTHORITY` cookies or secrets;
//! - reports missing optional debug-only comparison tools strictly as `[INFO]`.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::backend::{DisplayBackend, X11Backend};
use crate::display_discovery::{
    discover_displays, inspect_xauthority_file, resolve_xauthority_for_display, AuthFileStatus,
    DiscoveredDisplay, DiscoveredServerKind, DisplayAvailability,
};
use crate::gpu_wayland::read_kernel_release;
use crate::i18n::Language;
use crate::model::{ConnectionTarget, DisplayServerInfo};
use crate::procfs::local_hostname;
use crate::server_health::XidSpaceInfo;
use crate::system_info::SystemDisplayProfile;
use crate::time::current_local_timestamp;
use x11rb_protocol::xauth::Family;

/// Fast socket I/O timeout for the non-intrusive doctor probe.
const DOCTOR_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Optional debug-only comparison tools registry aligned with `scripts/debug-alternatives.sh`.
const OPTIONAL_DEBUG_TOOLS: &[(&str, &str)] = &[
    ("xrestop", "xrestop"),
    ("xdpyinfo", "x11-utils"),
    ("xrandr", "x11-xserver-utils"),
    ("lsof", "lsof"),
    ("drm_info", "drm-info"),
    ("wayland-info", "wayland-utils"),
];

/// Status badge for an individual doctor check item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DoctorStatus {
    Ok,
    Info,
    Warn,
    Fail,
}

impl DoctorStatus {
    /// Machine-readable uppercase status code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }

    /// Bracketed plain/ASCII badge.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Ok => "[OK]",
            Self::Info => "[INFO]",
            Self::Warn => "[WARN]",
            Self::Fail => "[FAIL]",
        }
    }
}

/// Overall environment readiness verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DoctorOverallStatus {
    Ready,
    ReadyWithWarnings,
    ActionRequired,
}

impl DoctorOverallStatus {
    /// Machine-readable verdict identifier for JSON output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::ReadyWithWarnings => "ready_with_warnings",
            Self::ActionRequired => "action_required",
        }
    }

    /// Human-readable localized verdict headline.
    #[must_use]
    pub const fn headline(self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, Self::Ready) => "Environment Ready",
            (Language::Ru, Self::Ready) => "Окружение готово",
            (Language::En, Self::ReadyWithWarnings) => "Ready with Warnings (degraded features)",
            (Language::Ru, Self::ReadyWithWarnings) => {
                "Готово с предупреждениями (часть функций ограничена)"
            }
            (Language::En, Self::ActionRequired) => "Action Required",
            (Language::Ru, Self::ActionRequired) => "Требуются действия",
        }
    }
}

/// Logical check group in the doctor checklist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DoctorGroup {
    Platform,
    Security,
    DisplayAuth,
    ServerCapabilities,
    GpuWayland,
    GuiPreflight,
    OptionalTools,
}

impl DoctorGroup {
    /// Stable machine-readable group key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Security => "security",
            Self::DisplayAuth => "display_auth",
            Self::ServerCapabilities => "server_capabilities",
            Self::GpuWayland => "gpu_wayland",
            Self::GuiPreflight => "gui_preflight",
            Self::OptionalTools => "optional_tools",
        }
    }

    /// Localized group heading.
    #[must_use]
    pub const fn title(self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, Self::Platform) => "1. Platform & ABI",
            (Language::Ru, Self::Platform) => "1. Платформа и ABI",
            (Language::En, Self::Security) => "2. Security & Isolation Context",
            (Language::Ru, Self::Security) => "2. Безопасность и изоляция",
            (Language::En, Self::DisplayAuth) => "3. Display Discovery & Auth",
            (Language::Ru, Self::DisplayAuth) => "3. Обнаружение дисплеев и авторизация",
            (Language::En, Self::ServerCapabilities) => "4. Display Server Capabilities",
            (Language::Ru, Self::ServerCapabilities) => "4. Возможности оконного сервера",
            (Language::En, Self::GpuWayland) => "5. GPU / DRM / Wayland Metrics",
            (Language::Ru, Self::GpuWayland) => "5. Метрики GPU / DRM / Wayland",
            (Language::En, Self::GuiPreflight) => "6. GUI Runtime Pre-flight",
            (Language::Ru, Self::GuiPreflight) => "6. Готовность графического режима (GUI)",
            (Language::En, Self::OptionalTools) => "7. Optional Debug Alternatives",
            (Language::Ru, Self::OptionalTools) => "7. Опциональные debug-утилиты сравнения",
        }
    }
}

/// One diagnostic check result in [`DoctorReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCheckItem {
    pub id: String,
    pub group: DoctorGroup,
    pub title: String,
    pub status: DoctorStatus,
    pub summary: String,
    pub detail: Option<String>,
    pub remediation: Option<String>,
    pub explanation: Option<String>,
}

/// Complete environment self-check report returned by [`run_environment_doctor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub generated_at: String,
    pub duration_ms: u64,
    pub overall_status: DoctorOverallStatus,
    pub checks: Vec<DoctorCheckItem>,
    pub ok_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
    pub info_count: usize,
}

impl DoctorReport {
    /// Constructs a report from ordered checks and computes status counts + verdict.
    #[must_use]
    pub fn from_checks(
        generated_at: String,
        duration_ms: u64,
        checks: Vec<DoctorCheckItem>,
    ) -> Self {
        let mut ok_count = 0_usize;
        let mut warn_count = 0_usize;
        let mut fail_count = 0_usize;
        let mut info_count = 0_usize;
        for c in &checks {
            match c.status {
                DoctorStatus::Ok => ok_count += 1,
                DoctorStatus::Warn => warn_count += 1,
                DoctorStatus::Fail => fail_count += 1,
                DoctorStatus::Info => info_count += 1,
            }
        }
        let overall_status = if fail_count > 0 {
            DoctorOverallStatus::ActionRequired
        } else if warn_count > 0 {
            DoctorOverallStatus::ReadyWithWarnings
        } else {
            DoctorOverallStatus::Ready
        };
        Self {
            generated_at,
            duration_ms,
            overall_status,
            checks,
            ok_count,
            warn_count,
            fail_count,
            info_count,
        }
    }
}

/// Options controlling [`run_environment_doctor`].
#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub display: Option<String>,
    pub xauthority: Option<std::path::PathBuf>,
    pub lang: Language,
    /// When `true`, performs a short-timeout X11 round-trip probe if an active
    /// (non-sleeping) display is found.
    pub probe_server: bool,
}

impl Default for DoctorOptions {
    fn default() -> Self {
        Self {
            display: None,
            xauthority: None,
            lang: Language::En,
            probe_server: true,
        }
    }
}

/// Outcome of inspecting a target `XAUTHORITY` file without exposing raw cookie bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorAuthProbe {
    pub path: Option<String>,
    pub status: AuthFileStatus,
    pub has_matching_entry: Option<bool>,
}

/// Outcome of probing a live X11 server.
#[derive(Debug, Clone, PartialEq)]
pub struct DoctorServerProbe {
    pub display: String,
    pub info: DisplayServerInfo,
    pub roundtrip_ms: u64,
    pub slot_usage_pct: Option<f64>,
    pub max_clients_estimate: Option<u32>,
}

/// Outcome of checking `/proc/self/fdinfo` for DRM / DMA-BUF kernel support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorFdinfoProbe {
    pub fdinfo_readable: bool,
    pub has_drm_memory_fields: bool,
    pub has_dmabuf_support: bool,
    pub kernel_release: Option<String>,
}

/// Injectable snapshot of host probes so [`build_doctor_report`] is 100% unit-testable.
#[derive(Debug, Clone)]
pub struct DoctorProbeInput {
    pub profile: SystemDisplayProfile,
    pub displays: Vec<DiscoveredDisplay>,
    pub target_display: Option<String>,
    pub auth_probe: DoctorAuthProbe,
    pub server_probe: Option<DoctorServerProbe>,
    pub server_probe_error: Option<String>,
    pub server_probe_skipped_reason: Option<String>,
    pub fdinfo_probe: DoctorFdinfoProbe,
    pub found_optional_tools: Vec<String>,
    pub missing_optional_tools: Vec<String>,
}

/// Runs all non-intrusive environment self-checks and returns a structured [`DoctorReport`].
#[must_use]
pub fn run_environment_doctor(opts: &DoctorOptions) -> DoctorReport {
    let started = Instant::now();
    let profile = SystemDisplayProfile::collect();
    let displays = discover_displays();

    let target_display = opts
        .display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            profile
                .display_stack
                .display_env
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            displays
                .iter()
                .find(|d| d.display_number.is_some())
                .map(|d| d.display.clone())
        });

    let target_num = target_display
        .as_deref()
        .and_then(crate::display_discovery::parse_display_number)
        .and_then(|n| u16::try_from(n).ok());

    let auth_probe = probe_xauthority(opts.xauthority.as_deref(), target_num);

    let mut server_probe = None;
    let mut server_probe_error = None;
    let mut server_probe_skipped_reason = None;

    if !opts.probe_server {
        server_probe_skipped_reason = Some(match opts.lang {
            Language::En => "Skipped (--no-probe or non-intrusive bundle export)".to_owned(),
            Language::Ru => "Пропущено (--no-probe или неинтрузивный экспорт бандла)".to_owned(),
        });
    } else if let Some(spec) = target_display.as_deref() {
        let sleeping = displays
            .iter()
            .any(|d| d.display == spec && d.availability == DisplayAvailability::IdleOnDemand);
        if sleeping {
            server_probe_skipped_reason = Some(match opts.lang {
                Language::En => {
                    "Target is XWayland on-demand (sleeping); skipped to avoid waking compositor"
                        .to_owned()
                }
                Language::Ru => {
                    "Цель — спящий XWayland on-demand; проба пропущена, чтобы не будить композитор"
                        .to_owned()
                }
            });
        } else {
            let mut target = ConnectionTarget {
                display: Some(spec.to_owned()),
                xauthority: opts.xauthority.clone(),
                io_timeout: DOCTOR_PROBE_TIMEOUT,
            };
            if target.xauthority.is_none() {
                if let Some(p) = auth_probe.path.as_deref() {
                    target.xauthority = Some(std::path::PathBuf::from(p));
                }
            }
            let rt_start = Instant::now();
            match X11Backend::connect(target) {
                Ok(mut backend) => match backend.poll_clients() {
                    Ok(snap) => {
                        let roundtrip_ms =
                            u64::try_from(rt_start.elapsed().as_millis()).unwrap_or(0);
                        let xid = XidSpaceInfo::from_server_info(&snap.server);
                        let max_c = xid.usable_client_slots;
                        let slot_usage_pct = if max_c > 0 {
                            Some((snap.clients.len() as f64 / max_c as f64) * 100.0)
                        } else {
                            Some(0.0)
                        };
                        server_probe = Some(DoctorServerProbe {
                            display: spec.to_owned(),
                            info: snap.server,
                            roundtrip_ms,
                            slot_usage_pct,
                            max_clients_estimate: u32::try_from(max_c).ok(),
                        });
                    }
                    Err(err) => {
                        server_probe_error = Some(err.to_string());
                    }
                },
                Err(err) => {
                    server_probe_error = Some(err.to_string());
                }
            }
        }
    }

    let fdinfo_probe = probe_self_fdinfo();
    let (found_optional_tools, missing_optional_tools) = probe_optional_debug_tools();

    let input = DoctorProbeInput {
        profile,
        displays,
        target_display,
        auth_probe,
        server_probe,
        server_probe_error,
        server_probe_skipped_reason,
        fdinfo_probe,
        found_optional_tools,
        missing_optional_tools,
    };

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let generated_at = current_local_timestamp().with_offset();
    build_doctor_report(&input, opts.lang, generated_at, duration_ms)
}

/// Pure report builder mapping collected [`DoctorProbeInput`] to checks and overall verdict.
#[must_use]
pub fn build_doctor_report(
    input: &DoctorProbeInput,
    lang: Language,
    generated_at: String,
    duration_ms: u64,
) -> DoctorReport {
    let mut checks = Vec::with_capacity(14);
    let p = &input.profile;

    // --- Group 1: Platform & ABI ---
    let distro =
        p.os.distro_pretty_name
            .clone()
            .or_else(|| p.os.distro_id.clone())
            .unwrap_or_else(|| "Linux".to_owned());
    let kernel =
        p.os.kernel_release
            .clone()
            .or_else(|| input.fdinfo_probe.kernel_release.clone())
            .unwrap_or_else(|| "unknown".to_owned());
    let glibc =
        p.os.glibc_version
            .clone()
            .unwrap_or_else(|| "unknown".to_owned());

    checks.push(DoctorCheckItem {
        id: "platform.os_abi".to_owned(),
        group: DoctorGroup::Platform,
        title: pick(lang, "OS, Kernel, Arch & glibc", "ОС, ядро, архитектура и glibc").to_owned(),
        status: DoctorStatus::Ok,
        summary: format!("{distro} | kernel {kernel} | {} | glibc {glibc}", p.os.arch),
        detail: p.os.astra_version.clone().map(|v| format!("Astra: {v}")),
        remediation: None,
        explanation: Some(
            pick(
                lang,
                "Target matrix: Astra Linux 1.7 (glibc 2.28), Astra 1.8 (2.36), Ubuntu 24.04/26.04.",
                "Целевая матрица: Astra Linux 1.7 (glibc 2.28), Astra 1.8 (2.36), Ubuntu 24.04/26.04.",
            )
            .to_owned(),
        ),
    });

    // --- Group 2: Security & Isolation ---
    let uid_str = p
        .security
        .uid
        .map_or_else(|| "?".to_owned(), |u| u.to_string());
    let user_str = p.security.username.as_deref().unwrap_or("unknown");
    let mut ctx_parts = vec![format!("user={user_str} (uid={uid_str})")];
    if let Some(remote) = p.security.remote_session_kind.as_deref() {
        ctx_parts.push(format!("remote={remote}"));
    }
    if let Some(container) = p.os.container_runtime.as_deref() {
        ctx_parts.push(format!("container={container}"));
    }
    let hidepid_restricted = p
        .security
        .proc_hidepid
        .as_deref()
        .is_some_and(|v| v == "1" || v == "2" || v == "invisible" || v == "noaccess");
    if let Some(hp) = p.security.proc_hidepid.as_deref() {
        ctx_parts.push(format!("hidepid={hp}"));
    }

    checks.push(DoctorCheckItem {
        id: "security.context".to_owned(),
        group: DoctorGroup::Security,
        title: pick(
            lang,
            "User, Remote Session & /proc Visibility",
            "Пользователь, сессия и видимость /proc",
        )
        .to_owned(),
        status: if hidepid_restricted {
            DoctorStatus::Warn
        } else {
            DoctorStatus::Ok
        },
        summary: ctx_parts.join(" | "),
        detail: if hidepid_restricted {
            Some(
                pick(
                    lang,
                    "/proc is mounted with hidepid; other users' process names/cmdlines may be hidden.",
                    "/proc смонтирован с hidepid; имена и cmdline чужих процессов могут быть скрыты.",
                )
                .to_owned(),
            )
        } else {
            None
        },
        remediation: if hidepid_restricted {
            Some(
                pick(
                    lang,
                    "Run as the same user owning the graphical session (no root needed for your own apps).",
                    "Запускайте утилиту от имени пользователя графической сессии (root для своих приложений не нужен).",
                )
                .to_owned(),
            )
        } else {
            None
        },
        explanation: None,
    });

    if p.security.parsec_detected
        || p.security.astra_digsig_dir_present
        || p.os.astra_version.is_some()
    {
        let parsec_summary = if let Some(attr) = p.security.parsec_attr.as_deref() {
            format!("PARSEC active ({attr})")
        } else if p.security.parsec_detected {
            "PARSEC active (attributes readable/restricted)".to_owned()
        } else {
            "Astra Linux security dirs detected".to_owned()
        };
        let zps_hint = if p.security.astra_digsig_dir_present {
            Some(
                pick(
                    lang,
                    "If ЗПС (digsig) blocks execution of a local build, verify status with `sudo astra-digsig-control status`.",
                    "Если ЗПС (digsig) блокирует запуск локальной сборки, проверьте статус: `sudo astra-digsig-control status`.",
                )
                .to_owned(),
            )
        } else {
            None
        };
        checks.push(DoctorCheckItem {
            id: "security.astra_parsec".to_owned(),
            group: DoctorGroup::Security,
            title: pick(
                lang,
                "Astra Linux PARSEC / ЗПС (digsig)",
                "Astra Linux PARSEC / ЗПС (digsig)",
            )
            .to_owned(),
            status: DoctorStatus::Info,
            summary: parsec_summary,
            detail: None,
            remediation: zps_hint,
            explanation: None,
        });
    }

    // --- Group 3: Display Discovery & Auth ---
    let x11_count = input
        .displays
        .iter()
        .filter(|d| d.display_number.is_some())
        .count();
    let wayland_count = input
        .displays
        .iter()
        .filter(|d| d.server_kind == DiscoveredServerKind::Wayland)
        .count();

    if input.displays.is_empty() && input.target_display.is_none() {
        checks.push(DoctorCheckItem {
            id: "display.discovery".to_owned(),
            group: DoctorGroup::DisplayAuth,
            title: pick(
                lang,
                "X11 / Wayland Sockets",
                "Сокеты X11 / Wayland",
            )
            .to_owned(),
            status: DoctorStatus::Fail,
            summary: pick(
                lang,
                "No X11 or Wayland display sockets found",
                "Сокеты дисплеев X11 или Wayland не найдены",
            )
            .to_owned(),
            detail: Some("0 displays detected in /tmp/.X11-unix, abstract sockets, or XDG_RUNTIME_DIR".to_owned()),
            remediation: Some(
                pick(
                    lang,
                    "Start inside a graphical session, pass `--display :0`, enable `ssh -X`, or test under `xvfb-run -a display-inspector --once`.",
                    "Запустите внутри графической сессии, укажите `--display :0`, включите `ssh -X` или используйте `xvfb-run -a display-inspector --once`.",
                )
                .to_owned(),
            ),
            explanation: None,
        });
    } else {
        checks.push(DoctorCheckItem {
            id: "display.discovery".to_owned(),
            group: DoctorGroup::DisplayAuth,
            title: pick(lang, "X11 / Wayland Sockets", "Сокеты X11 / Wayland").to_owned(),
            status: DoctorStatus::Ok,
            summary: format!(
                "{x11_count} X11, {wayland_count} Wayland | target={}",
                input.target_display.as_deref().unwrap_or("<none>")
            ),
            detail: None,
            remediation: None,
            explanation: None,
        });
    }

    let (auth_status, auth_summary, auth_rem) = match &input.auth_probe.status {
        AuthFileStatus::NotRequired => (
            DoctorStatus::Ok,
            "Not required for this transport (cookies redacted)".to_owned(),
            None,
        ),
        AuthFileStatus::Matched { display } => (
            DoctorStatus::Ok,
            format!(
                "Matched entry for :{display} ({}, cookies redacted)",
                input.auth_probe.path.as_deref().unwrap_or("default")
            ),
            None,
        ),
        AuthFileStatus::ReadableNoMatch => (
            DoctorStatus::Warn,
            format!(
                "Readable ({}), no matching entry for target display (cookies redacted)",
                input.auth_probe.path.as_deref().unwrap_or("unknown")
            ),
            Some(
                pick(
                    lang,
                    "Verify `XAUTHORITY` points to the active session cookie file (e.g. `.mutter-Xwaylandauth.*` or `~/.Xauthority`).",
                    "Проверьте, что `XAUTHORITY` указывает на актуальный файл куки сессии (например, `.mutter-Xwaylandauth.*` или `~/.Xauthority`).",
                )
                .to_owned(),
            ),
        ),
        AuthFileStatus::Readable => {
            if input.auth_probe.has_matching_entry == Some(false) {
                (
                    DoctorStatus::Warn,
                    format!(
                        "Readable ({}), no matching entry for target display (cookies redacted)",
                        input.auth_probe.path.as_deref().unwrap_or("unknown")
                    ),
                    Some(
                        pick(
                            lang,
                            "Verify `XAUTHORITY` points to the active session cookie file (e.g. `.mutter-Xwaylandauth.*` or `~/.Xauthority`).",
                            "Проверьте, что `XAUTHORITY` указывает на актуальный файл куки сессии (например, `.mutter-Xwaylandauth.*` или `~/.Xauthority`).",
                        )
                        .to_owned(),
                    ),
                )
            } else {
                (
                    DoctorStatus::Ok,
                    format!(
                        "Readable ({}, cookies redacted)",
                        input.auth_probe.path.as_deref().unwrap_or("default")
                    ),
                    None,
                )
            }
        }
        AuthFileStatus::PermissionDenied => (
            DoctorStatus::Fail,
            format!(
                "Permission denied reading {}",
                input.auth_probe.path.as_deref().unwrap_or("XAUTHORITY")
            ),
            Some(
                pick(
                    lang,
                    "Check ownership/permissions of the XAUTHORITY file or pass `--xauthority <path>`.",
                    "Проверьте права доступа к файлу XAUTHORITY или укажите `--xauthority <путь>`.",
                )
                .to_owned(),
            ),
        ),
        AuthFileStatus::Malformed => (
            DoctorStatus::Fail,
            format!(
                "Corrupted/invalid XAUTHORITY format: {}",
                input.auth_probe.path.as_deref().unwrap_or("unknown")
            ),
            Some(
                pick(
                    lang,
                    "Regenerate session authorization or pass a valid `--xauthority <path>`.",
                    "Пересоздайте файл авторизации сессии или укажите валидный `--xauthority <путь>`.",
                )
                .to_owned(),
            ),
        ),
        AuthFileStatus::Missing => {
            if x11_count == 0 {
                (
                    DoctorStatus::Info,
                    "No XAUTHORITY file (no active X11 display)".to_owned(),
                    None,
                )
            } else {
                (
                    DoctorStatus::Info,
                    "No XAUTHORITY file found (local sockets may use peer/SI auth)".to_owned(),
                    None,
                )
            }
        }
    };

    checks.push(DoctorCheckItem {
        id: "display.xauthority".to_owned(),
        group: DoctorGroup::DisplayAuth,
        title: "XAUTHORITY".to_owned(),
        status: auth_status,
        summary: auth_summary,
        detail: None,
        remediation: auth_rem,
        explanation: None,
    });

    // --- Group 4: Display Server Capabilities ---
    if let Some(srv) = input.server_probe.as_ref() {
        let ext = srv.info.extensions;
        let xres_str = ext
            .xres_version
            .map(|(maj, min)| format!("v{maj}.{min}"))
            .unwrap_or_else(|| "missing".to_owned());
        let xres_full = ext
            .xres_version
            .is_some_and(|(maj, min)| maj > 1 || (maj == 1 && min >= 2));

        let (cap_status, cap_rem) = if !xres_full {
            (
                DoctorStatus::Warn,
                Some(
                    pick(
                        lang,
                        "XRes v1.2 is required for exact pixmap byte accounting and LocalClientPID; older XRes v1.0 runs with degraded accuracy.",
                        "Для точного учёта байтов pixmap и LocalClientPID требуется XRes v1.2; со старым XRes v1.0 точность ограничена.",
                    )
                    .to_owned(),
                ),
            )
        } else if !ext.has_record || !ext.has_randr || !ext.has_xfixes {
            (
                DoctorStatus::Warn,
                Some(
                    pick(
                        lang,
                        "Some optional X11 extensions (RECORD/RandR/XFixes) are missing; core monitoring still works.",
                        "Часть расширений X11 (RECORD/RandR/XFixes) отсутствует; базовый мониторинг работает.",
                    )
                    .to_owned(),
                ),
            )
        } else {
            (DoctorStatus::Ok, None)
        };

        let slots_str = match (srv.slot_usage_pct, srv.max_clients_estimate) {
            (Some(pct), Some(max_c)) => format!("slots={pct:.1}% of {max_c}"),
            (None, Some(max_c)) => format!("max_clients={max_c}"),
            _ => "slots=n/a".to_owned(),
        };

        checks.push(DoctorCheckItem {
            id: "server.capabilities".to_owned(),
            group: DoctorGroup::ServerCapabilities,
            title: pick(
                lang,
                "X11 Server & Extensions",
                "Сервер X11 и расширения",
            )
            .to_owned(),
            status: cap_status,
            summary: format!(
                "{} ({}) | XRes={xres_str} | RECORD={} RandR={} SHM={} XFixes={} | {slots_str} | RTT={}ms",
                srv.info.kind,
                srv.display,
                bool_flag(ext.has_record),
                bool_flag(ext.has_randr),
                bool_flag(ext.has_shm),
                bool_flag(ext.has_xfixes),
                srv.roundtrip_ms
            ),
            detail: Some(format!("vendor={}", srv.info.vendor)),
            remediation: cap_rem,
            explanation: None,
        });
    } else if let Some(err) = input.server_probe_error.as_deref() {
        checks.push(DoctorCheckItem {
            id: "server.capabilities".to_owned(),
            group: DoctorGroup::ServerCapabilities,
            title: pick(lang, "X11 Server & Extensions", "Сервер X11 и расширения").to_owned(),
            status: DoctorStatus::Fail,
            summary: pick(
                lang,
                "Failed to connect to display server",
                "Не удалось подключиться к оконному серверу",
            )
            .to_owned(),
            detail: Some(err.to_owned()),
            remediation: Some(
                pick(
                    lang,
                    "Verify DISPLAY, XAUTHORITY permissions, and that the X11 server is running.",
                    "Проверьте DISPLAY, права на XAUTHORITY и что X11-сервер запущен.",
                )
                .to_owned(),
            ),
            explanation: None,
        });
    } else if let Some(reason) = input.server_probe_skipped_reason.as_deref() {
        checks.push(DoctorCheckItem {
            id: "server.capabilities".to_owned(),
            group: DoctorGroup::ServerCapabilities,
            title: pick(lang, "X11 Server & Extensions", "Сервер X11 и расширения").to_owned(),
            status: DoctorStatus::Info,
            summary: reason.to_owned(),
            detail: None,
            remediation: None,
            explanation: None,
        });
    }

    // --- Group 5: GPU / DRM / Wayland Metrics ---
    let fd = &input.fdinfo_probe;
    let (gpu_status, gpu_summary, gpu_rem) = if !fd.fdinfo_readable {
        (
            DoctorStatus::Warn,
            "Cannot read /proc/self/fdinfo".to_owned(),
            Some(
                pick(
                    lang,
                    "Ensure /proc is mounted and accessible to inspect DRM/DMA-BUF metrics.",
                    "Убедитесь, что /proc смонтирован и доступен для чтения метрик DRM/DMA-BUF.",
                )
                .to_owned(),
            ),
        )
    } else if !fd.has_drm_memory_fields && !fd.has_dmabuf_support {
        (
            DoctorStatus::Warn,
            format!(
                "/proc/self/fdinfo readable; no drm-memory-* or dmabuf fields seen (kernel {})",
                fd.kernel_release.as_deref().unwrap_or("unknown")
            ),
            Some(
                pick(
                    lang,
                    "Older kernels (e.g. Astra Linux 1.7 / Linux 5.x) or headless drivers may omit DRM fdinfo memory stats; X11 tracking still works.",
                    "Старые ядра (например, Astra Linux 1.7) или headless-драйверы могут не отдавать drm-memory-*; X11-мониторинг работает в штатном режиме.",
                )
                .to_owned(),
            ),
        )
    } else {
        (
            DoctorStatus::Ok,
            format!(
                "/proc/self/fdinfo OK | drm-memory={} | dmabuf={}",
                bool_flag(fd.has_drm_memory_fields),
                bool_flag(fd.has_dmabuf_support)
            ),
            None,
        )
    };
    checks.push(DoctorCheckItem {
        id: "gpu.fdinfo".to_owned(),
        group: DoctorGroup::GpuWayland,
        title: pick(
            lang,
            "GPU / DRM / DMA-BUF fdinfo",
            "GPU / DRM / DMA-BUF fdinfo",
        )
        .to_owned(),
        status: gpu_status,
        summary: gpu_summary,
        detail: None,
        remediation: gpu_rem,
        explanation: None,
    });

    // --- Group 6: GUI Runtime Pre-flight (no window opened) ---
    let has_lib = |needle: &str| {
        p.graphics
            .gui_libraries
            .iter()
            .any(|l| l.name.contains(needle) && l.found_path.is_some())
    };
    let lib_x11 = has_lib("libX11");
    let lib_wl = has_lib("libwayland-client");
    let lib_xkb = has_lib("libxkbcommon");
    let lib_gl = has_lib("libGL") || has_lib("libEGL");
    let cyr_fonts = p.graphics.cyrillic_font_matches.len();

    let gui_ready = (lib_x11 || (lib_wl && lib_xkb)) && lib_gl;
    checks.push(DoctorCheckItem {
        id: "gui.preflight".to_owned(),
        group: DoctorGroup::GuiPreflight,
        title: pick(
            lang,
            "GUI Runtime Libraries & Cyrillic Fonts",
            "Библиотеки GUI и кириллические шрифты",
        )
        .to_owned(),
        status: if gui_ready {
            DoctorStatus::Ok
        } else {
            DoctorStatus::Warn
        },
        summary: format!(
            "libX11={} libwayland={} libxkb={} GL/EGL={} | cyrillic_fonts={cyr_fonts}",
            bool_flag(lib_x11),
            bool_flag(lib_wl),
            bool_flag(lib_xkb),
            bool_flag(lib_gl)
        ),
        detail: None,
        remediation: if gui_ready {
            None
        } else {
            Some(
                pick(
                    lang,
                    "CLI/TUI mode works with zero GUI libraries. For GUI, install libx11-6 libwayland-client0 libxkbcommon0 libgl1-mesa-dri.",
                    "Режим CLI/TUI работает без GUI-библиотек. Для GUI установите libx11-6 libwayland-client0 libxkbcommon0 libgl1-mesa-dri.",
                )
                .to_owned(),
            )
        },
        explanation: None,
    });

    // --- Group 7: Optional Debug Alternatives (STRICTLY [INFO]) ---
    let found_str = if input.found_optional_tools.is_empty() {
        "none".to_owned()
    } else {
        input.found_optional_tools.join(", ")
    };
    let missing_str = if input.missing_optional_tools.is_empty() {
        "none".to_owned()
    } else {
        input.missing_optional_tools.join(", ")
    };
    checks.push(DoctorCheckItem {
        id: "optional.debug_alternatives".to_owned(),
        group: DoctorGroup::OptionalTools,
        title: pick(
            lang,
            "Optional Comparison Tools",
            "Опциональные утилиты сравнения",
        )
        .to_owned(),
        status: DoctorStatus::Info,
        summary: format!("installed: [{found_str}] | missing: [{missing_str}]"),
        detail: None,
        remediation: Some(
            pick(
                lang,
                "Optional only (never required): `make install-debug-alternatives` / `make compare-alternatives`.",
                "Только для отладки (не обязательны): `make install-debug-alternatives` / `make compare-alternatives`.",
            )
            .to_owned(),
        ),
        explanation: None,
    });

    DoctorReport::from_checks(generated_at, duration_ms, checks)
}

/// Formats [`DoctorReport`] as a human-readable checklist with optional ANSI colors/ASCII.
#[must_use]
pub fn format_doctor_text(
    report: &DoctorReport,
    lang: Language,
    use_color: bool,
    ascii: bool,
) -> String {
    let mut out = String::with_capacity(2048);
    let sep = if ascii { "=" } else { "─" }.repeat(64);
    let _ = writeln!(out, "{sep}");
    let _ = writeln!(
        out,
        "display-inspector doctor | {} | {} ms",
        report.generated_at, report.duration_ms
    );
    let verdict = report.overall_status.headline(lang);
    let verdict_colored = if use_color {
        match report.overall_status {
            DoctorOverallStatus::Ready => format!("\x1b[32m{verdict}\x1b[0m"),
            DoctorOverallStatus::ReadyWithWarnings => format!("\x1b[33m{verdict}\x1b[0m"),
            DoctorOverallStatus::ActionRequired => format!("\x1b[31m{verdict}\x1b[0m"),
        }
    } else {
        verdict.to_owned()
    };
    let _ = writeln!(
        out,
        "Status: {verdict_colored} (OK={} WARN={} FAIL={} INFO={})",
        report.ok_count, report.warn_count, report.fail_count, report.info_count
    );
    let _ = writeln!(out, "{sep}");

    let mut current_group = None;
    for item in &report.checks {
        if current_group != Some(item.group) {
            current_group = Some(item.group);
            let _ = writeln!(out);
            let _ = writeln!(out, "{}", item.group.title(lang));
        }
        let badge = if use_color {
            match item.status {
                DoctorStatus::Ok => "\x1b[32m[OK]\x1b[0m  ",
                DoctorStatus::Info => "\x1b[36m[INFO]\x1b[0m",
                DoctorStatus::Warn => "\x1b[33m[WARN]\x1b[0m",
                DoctorStatus::Fail => "\x1b[31m[FAIL]\x1b[0m",
            }
        } else {
            match item.status {
                DoctorStatus::Ok => "[OK]  ",
                DoctorStatus::Info => "[INFO]",
                DoctorStatus::Warn => "[WARN]",
                DoctorStatus::Fail => "[FAIL]",
            }
        };
        let _ = writeln!(out, "  {badge} {}: {}", item.title, item.summary);
        if let Some(detail) = item.detail.as_deref() {
            let _ = writeln!(out, "         detail: {detail}");
        }
        if let Some(rem) = item.remediation.as_deref() {
            let _ = writeln!(out, "         fix: {rem}");
        }
    }
    let _ = writeln!(out, "{sep}");
    out
}

/// Formats [`DoctorReport`] as valid, secret-free JSON.
#[must_use]
pub fn format_doctor_json(report: &DoctorReport) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "  \"schema_version\": \"1.0\",");
    let _ = writeln!(
        out,
        "  \"generated_at\": \"{}\",",
        json_escape(&report.generated_at)
    );
    let _ = writeln!(out, "  \"duration_ms\": {},", report.duration_ms);
    let _ = writeln!(
        out,
        "  \"overall_status\": \"{}\",",
        report.overall_status.as_str()
    );
    let _ = writeln!(out, "  \"counts\": {{");
    let _ = writeln!(out, "    \"ok\": {},", report.ok_count);
    let _ = writeln!(out, "    \"warn\": {},", report.warn_count);
    let _ = writeln!(out, "    \"fail\": {},", report.fail_count);
    let _ = writeln!(out, "    \"info\": {}", report.info_count);
    let _ = writeln!(out, "  }},");
    let _ = writeln!(out, "  \"checks\": [");
    for (idx, item) in report.checks.iter().enumerate() {
        let comma = if idx + 1 == report.checks.len() {
            ""
        } else {
            ","
        };
        let _ = writeln!(out, "    {{");
        let _ = writeln!(out, "      \"id\": \"{}\",", json_escape(&item.id));
        let _ = writeln!(out, "      \"group\": \"{}\",", item.group.key());
        let _ = writeln!(out, "      \"status\": \"{}\",", item.status.as_str());
        let _ = writeln!(out, "      \"title\": \"{}\",", json_escape(&item.title));
        let _ = writeln!(
            out,
            "      \"summary\": \"{}\",",
            json_escape(&item.summary)
        );
        match item.detail.as_deref() {
            Some(d) => {
                let _ = writeln!(out, "      \"detail\": \"{}\",", json_escape(d));
            }
            None => {
                let _ = writeln!(out, "      \"detail\": null,");
            }
        }
        match item.remediation.as_deref() {
            Some(r) => {
                let _ = writeln!(out, "      \"remediation\": \"{}\"", json_escape(r));
            }
            None => {
                let _ = writeln!(out, "      \"remediation\": null");
            }
        }
        let _ = writeln!(out, "    }}{comma}");
    }
    let _ = writeln!(out, "  ]");
    let _ = writeln!(out, "}}");
    out
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn probe_xauthority(explicit: Option<&Path>, target_num: Option<u16>) -> DoctorAuthProbe {
    let host = local_hostname().unwrap_or_default();
    let resolved_path = explicit.map(Path::to_path_buf).or_else(|| {
        target_num.and_then(|num| {
            resolve_xauthority_for_display(None, Family::LOCAL, host.as_bytes(), num)
                .map(|(p, _, _)| p)
        })
    });

    let Some(path) = resolved_path else {
        return DoctorAuthProbe {
            path: None,
            status: AuthFileStatus::Missing,
            has_matching_entry: None,
        };
    };

    let rep = inspect_xauthority_file(&path, target_num);
    DoctorAuthProbe {
        path: Some(path.display().to_string()),
        status: rep.status,
        has_matching_entry: target_num.map(|n| rep.matched_display == Some(n)),
    }
}

fn probe_self_fdinfo() -> DoctorFdinfoProbe {
    let kernel_release = read_kernel_release(Path::new("/proc"));
    let dir = Path::new("/proc/self/fdinfo");
    let Ok(entries) = fs::read_dir(dir) else {
        return DoctorFdinfoProbe {
            fdinfo_readable: false,
            has_drm_memory_fields: false,
            has_dmabuf_support: false,
            kernel_release,
        };
    };
    let mut has_drm = false;
    let mut has_dmabuf = false;
    for entry in entries.flatten().take(64) {
        if let Ok(text) = fs::read_to_string(entry.path()) {
            if text.contains("drm-memory-") {
                has_drm = true;
            }
            if text.contains("dmabuf") {
                has_dmabuf = true;
            }
            if has_drm && has_dmabuf {
                break;
            }
        }
    }
    // Check kernel DMA-BUF / DRM sysfs presence as well (since doctor itself may hold no GPU FD).
    if !has_dmabuf && Path::new("/sys/kernel/dmabuf").exists() {
        has_dmabuf = true;
    }
    if !has_drm {
        if let Some(rel) = kernel_release.as_deref() {
            if kernel_supports_drm_fdinfo(rel) && Path::new("/dev/dri").exists() {
                has_drm = true;
            }
        }
    }
    DoctorFdinfoProbe {
        fdinfo_readable: true,
        has_drm_memory_fields: has_drm,
        has_dmabuf_support: has_dmabuf,
        kernel_release,
    }
}

fn kernel_supports_drm_fdinfo(release: &str) -> bool {
    let mut parts = release.split(['.', '-', '_']);
    let major = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (major, minor) >= (5, 19)
}

fn probe_optional_debug_tools() -> (Vec<String>, Vec<String>) {
    let path_var = env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = env::split_paths(&path_var).collect();
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for (bin, _pkg) in OPTIONAL_DEBUG_TOOLS {
        let exists = dirs.iter().any(|d| d.join(bin).is_file());
        if exists {
            found.push((*bin).to_owned());
        } else {
            missing.push((*bin).to_owned());
        }
    }
    (found, missing)
}

const fn pick(lang: Language, en: &'static str, ru: &'static str) -> &'static str {
    match lang {
        Language::En => en,
        Language::Ru => ru,
    }
}

const fn bool_flag(v: bool) -> &'static str {
    if v {
        "yes"
    } else {
        "no"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DisplayServerKind, ExtensionCapabilities};
    use crate::system_info::LibraryProbeInfo;

    fn base_profile() -> SystemDisplayProfile {
        let mut profile = SystemDisplayProfile::collect();
        profile.os.arch = "x86_64";
        profile.os.distro_pretty_name = Some("Ubuntu 24.04 LTS".to_owned());
        profile.os.kernel_release = Some("6.8.0".to_owned());
        profile.os.glibc_version = Some("2.39".to_owned());
        profile.security.proc_hidepid = None;
        profile.security.parsec_detected = false;
        profile.security.astra_digsig_dir_present = false;
        profile.graphics.gui_libraries = vec![
            LibraryProbeInfo {
                name: "libX11.so.6",
                found_path: Some("/usr/lib/libX11.so.6".to_owned()),
                purpose_en: "X11",
                purpose_ru: "X11",
            },
            LibraryProbeInfo {
                name: "libGL.so.1",
                found_path: Some("/usr/lib/libGL.so.1".to_owned()),
                purpose_en: "GL",
                purpose_ru: "GL",
            },
        ];
        profile
    }

    fn base_input() -> DoctorProbeInput {
        DoctorProbeInput {
            profile: base_profile(),
            displays: vec![DiscoveredDisplay {
                display: ":0".to_owned(),
                display_number: Some(0),
                transport: crate::display_discovery::DisplayTransport::UnixSocket,
                server_kind: DiscoveredServerKind::Xorg,
                owner_uid: Some(1000),
                owner_name: Some("u".to_owned()),
                auth_path: Some(std::path::PathBuf::from("/home/u/.Xauthority")),
                auth_status: AuthFileStatus::Matched { display: 0 },
                availability: DisplayAvailability::Available,
                is_current: true,
                hint: None,
            }],
            target_display: Some(":0".to_owned()),
            auth_probe: DoctorAuthProbe {
                path: Some("/home/u/.Xauthority".to_owned()),
                status: AuthFileStatus::Readable,
                has_matching_entry: Some(true),
            },
            server_probe: Some(DoctorServerProbe {
                display: ":0".to_owned(),
                info: DisplayServerInfo {
                    kind: DisplayServerKind::Xorg,
                    vendor: "The X.Org Foundation".to_owned(),
                    protocol_version: (11, 0),
                    display: Some(":0".to_owned()),
                    wayland_display: None,
                    xdg_session_type: Some("x11".to_owned()),
                    xdg_current_desktop: Some("Fly".to_owned()),
                    extensions: ExtensionCapabilities {
                        xres_version: Some((1, 2)),
                        has_record: true,
                        has_randr: true,
                        has_shm: true,
                        has_xfixes: true,
                        has_render: true,
                    },
                    resource_id_base: 0x0040_0000,
                    resource_id_mask: 0x001f_ffff,
                    xwayland_on_demand_idle: false,
                    release_number: 12_011_000,
                    monitor_summary: None,
                    timestamp: "2026-12-27 00:00:00".to_owned(),
                    poll_duration_ms: 2,
                    warnings: Vec::new(),
                },
                roundtrip_ms: 2,
                slot_usage_pct: Some(10.0),
                max_clients_estimate: Some(512),
            }),
            server_probe_error: None,
            server_probe_skipped_reason: None,
            fdinfo_probe: DoctorFdinfoProbe {
                fdinfo_readable: true,
                has_drm_memory_fields: true,
                has_dmabuf_support: true,
                kernel_release: Some("6.8.0".to_owned()),
            },
            found_optional_tools: Vec::new(),
            missing_optional_tools: vec!["xrestop".to_owned(), "drm_info".to_owned()],
        }
    }

    #[test]
    fn healthy_env_is_ready_even_without_optional_debug_tools() {
        let report = build_doctor_report(
            &base_input(),
            Language::En,
            "2026-12-27 00:00:00".to_owned(),
            12,
        );
        assert_eq!(report.overall_status, DoctorOverallStatus::Ready);
        assert_eq!(report.fail_count, 0);
        assert_eq!(report.warn_count, 0);
        let opt = report
            .checks
            .iter()
            .find(|c| c.id == "optional.debug_alternatives");
        assert_eq!(opt.map(|c| c.status), Some(DoctorStatus::Info));
    }

    #[test]
    fn xres_v1_0_and_missing_drm_memory_produce_warnings() {
        let mut input = base_input();
        if let Some(srv) = input.server_probe.as_mut() {
            srv.info.extensions.xres_version = Some((1, 0));
        }
        input.fdinfo_probe.has_drm_memory_fields = false;
        input.fdinfo_probe.has_dmabuf_support = false;

        let report_ru =
            build_doctor_report(&input, Language::Ru, "2026-12-27 00:00:00".to_owned(), 10);
        assert_eq!(
            report_ru.overall_status,
            DoctorOverallStatus::ReadyWithWarnings
        );
        assert!(report_ru.warn_count >= 2);
        let cap = report_ru
            .checks
            .iter()
            .find(|c| c.id == "server.capabilities");
        assert!(cap
            .and_then(|c| c.remediation.as_deref())
            .is_some_and(|r| r.contains("XRes v1.2")));
    }

    #[test]
    fn zero_displays_or_denied_xauth_produce_action_required() {
        let mut input = base_input();
        input.displays.clear();
        input.target_display = None;
        input.server_probe = None;
        input.auth_probe.status = AuthFileStatus::PermissionDenied;

        let report = build_doctor_report(&input, Language::En, "2026-12-27 00:00:00".to_owned(), 5);
        assert_eq!(report.overall_status, DoctorOverallStatus::ActionRequired);
        assert!(report.fail_count >= 2);
    }

    #[test]
    fn json_and_text_formatters_emit_expected_fields() {
        let report = build_doctor_report(
            &base_input(),
            Language::En,
            "2026-12-27 00:00:00".to_owned(),
            7,
        );
        let json = format_doctor_json(&report);
        assert!(json.contains("\"schema_version\": \"1.0\""));
        assert!(json.contains("\"overall_status\": \"ready\""));
        assert!(json.contains("\"optional.debug_alternatives\""));
        assert!(json.trim_end().ends_with('}'));

        let text = format_doctor_text(&report, Language::En, false, true);
        assert!(text.contains("Environment Ready"));
        assert!(text.contains("[OK]"));
        assert!(text.contains("[INFO]"));
    }
}
