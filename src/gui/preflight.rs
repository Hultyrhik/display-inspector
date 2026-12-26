//! Pre-flight graphics environment probe and smart launch heuristic.
//!
//! Ensures `--gui` never aborts or segfaults on bare headless SSH sessions or
//! minimal containers without X11/Wayland/OpenGL runtime libraries.

use std::env;
use std::path::{Path, PathBuf};

use display_inspector_core::{ErrorCode, ErrorReport, Language};

/// Candidate system directories searched when probing runtime `.so` libraries
/// without writing `unsafe` `dlopen` calls in application code.
const LIB_SEARCH_DIRS: &[&str] = &[
    "/lib/x86_64-linux-gnu",
    "/usr/lib/x86_64-linux-gnu",
    "/lib/aarch64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/lib64",
    "/usr/lib64",
    "/lib",
    "/usr/lib",
];

/// Result of inspecting the display and dynamic library environment before
/// entering the `eframe`/`egui` event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiPreflightReport {
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub has_x11_lib: bool,
    pub has_wayland_lib: bool,
    pub has_xkbcommon_lib: bool,
    pub has_gl_or_egl_lib: bool,
    pub has_dri_render_node: bool,
    pub software_rendering_recommended: bool,
    pub software_reason: Option<String>,
    pub cli_fallback_cmd: String,
}

impl GuiPreflightReport {
    /// Collects a pre-flight report from the current process environment.
    #[must_use]
    pub fn probe(initial_display: Option<&str>) -> Self {
        let display = initial_display
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .or_else(|| non_empty_env("DISPLAY"));
        let wayland_display = non_empty_env("WAYLAND_DISPLAY");
        let ssh_session = non_empty_env("SSH_CONNECTION").is_some()
            || non_empty_env("SSH_CLIENT").is_some()
            || non_empty_env("SSH_TTY").is_some();
        let xdg_session = non_empty_env("XDG_SESSION_TYPE");
        let force_soft_env = non_empty_env("LIBGL_ALWAYS_SOFTWARE")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let is_vnc_or_rdp = display
            .as_deref()
            .is_some_and(|d| d.contains("localhost:") || ssh_session)
            || non_empty_env("XRDP_SESSION").is_some()
            || non_empty_env("VNCDESKTOP").is_some();

        let extra_dirs = extra_lib_dirs_from_env();
        let has_x11_lib = find_shared_library("libX11.so.6", &extra_dirs).is_some();
        let has_wayland_lib = find_shared_library("libwayland-client.so.0", &extra_dirs).is_some();
        let has_xkbcommon_lib = find_shared_library("libxkbcommon.so.0", &extra_dirs).is_some();
        let has_gl_or_egl_lib = find_shared_library("libGL.so.1", &extra_dirs).is_some()
            || find_shared_library("libEGL.so.1", &extra_dirs).is_some();
        let has_dri_render_node = has_any_dri_render_node(Path::new("/dev/dri"));

        let (software_rendering_recommended, software_reason) = if force_soft_env {
            (true, Some("LIBGL_ALWAYS_SOFTWARE=1 is set".to_owned()))
        } else if !has_dri_render_node {
            (
                true,
                Some("no /dev/dri/renderD* GPU node detected (using software GL)".to_owned()),
            )
        } else if is_vnc_or_rdp {
            (
                true,
                Some(
                    "remote SSH/RDP/VNC session detected (preferring safe software GL)".to_owned(),
                ),
            )
        } else if xdg_session
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("tty"))
        {
            (
                true,
                Some("TTY session type reported (preferring software GL)".to_owned()),
            )
        } else {
            (false, None)
        };

        let cli_fallback_cmd = match display.as_deref() {
            Some(spec) => format!("display-inspector --display {spec}"),
            None => "display-inspector --system-info".to_owned(),
        };

        Self {
            display,
            wayland_display,
            has_x11_lib,
            has_wayland_lib,
            has_xkbcommon_lib,
            has_gl_or_egl_lib,
            has_dri_render_node,
            software_rendering_recommended,
            software_reason,
            cli_fallback_cmd,
        }
    }

    /// Evaluates whether launching a GUI window is viable on this environment.
    ///
    /// Returns `Ok(())` when at least one display protocol and its required dynamic
    /// libraries are present; otherwise returns a localized 3-block [`ErrorReport`].
    pub fn check_launchable(&self, lang: Language) -> Result<(), ErrorReport> {
        let has_x11_target = self.display.is_some();
        let has_wayland_target = self.wayland_display.is_some();

        if !has_x11_target && !has_wayland_target {
            return Err(build_gui_error_report(
                ErrorCode::DisplayConnect,
                lang,
                "No graphical display environment is available (DISPLAY and WAYLAND_DISPLAY are unset)",
                "Графическое окружение недоступно (переменные DISPLAY и WAYLAND_DISPLAY не заданы)",
                "Running over headless SSH, TTY console, or inside a container without a display server",
                "Запуск по SSH без X-форвардинга, в текстовой консоли TTY или в контейнере без дисплея",
                vec![
                    self.cli_fallback_cmd.clone(),
                    "display-inspector -a <app_name> --once".to_owned(),
                    "xvfb-run -a display-inspector --gui".to_owned(),
                ],
                Some("DISPLAY=<unset>; WAYLAND_DISPLAY=<unset>".to_owned()),
            ));
        }

        let x11_viable = has_x11_target && self.has_x11_lib;
        let wayland_viable = has_wayland_target && self.has_wayland_lib && self.has_xkbcommon_lib;

        if !x11_viable && !wayland_viable {
            let detail = format!(
                "DISPLAY={:?} (libX11={}); WAYLAND_DISPLAY={:?} (libwayland-client={}, libxkbcommon={})",
                self.display,
                self.has_x11_lib,
                self.wayland_display,
                self.has_wayland_lib,
                self.has_xkbcommon_lib
            );
            return Err(build_gui_error_report(
                ErrorCode::MissingExtension,
                lang,
                "Display server runtime libraries required for GUI mode were not found",
                "Не найдены системные библиотеки оконного стека, необходимые для режима GUI",
                "Minimal headless system without libX11.so.6 / libwayland-client.so.0 / libxkbcommon.so.0",
                "Минимальная headless-система без пакетов libX11.so.6 / libwayland-client.so.0 / libxkbcommon.so.0",
                vec![
                    format!("Use CLI/TUI mode (no GUI libraries needed): {}", self.cli_fallback_cmd),
                    "Install libx11-6 libwayland-client0 libxkbcommon0 libgl1-mesa-dri".to_owned(),
                ],
                Some(detail),
            ));
        }

        if !self.has_gl_or_egl_lib {
            return Err(build_gui_error_report(
                ErrorCode::MissingExtension,
                lang,
                "Neither libGL.so.1 nor libEGL.so.1 is available for GUI rendering",
                "Не найдены библиотеки libGL.so.1 или libEGL.so.1 для отрисовки GUI",
                "OpenGL/Mesa runtime libraries are not installed on this host",
                "На системе не установлены библиотеки OpenGL/Mesa (программный рендер llvmpipe)",
                vec![
                    format!("Use CLI/TUI mode: {}", self.cli_fallback_cmd),
                    "Install libgl1 libgl1-mesa-dri (or libegl1) for software rendering".to_owned(),
                ],
                Some("libGL.so.1=false; libEGL.so.1=false".to_owned()),
            ));
        }

        Ok(())
    }

    /// Formats a clean 3-block [`ErrorReport`] when `eframe` fails to initialize a window/context.
    #[must_use]
    pub fn init_failure_report(&self, lang: Language, reason: &str) -> ErrorReport {
        build_gui_error_report(
            ErrorCode::DisplayConnect,
            lang,
            "Failed to initialize the graphical window or OpenGL/EGL rendering context",
            "Не удалось инициализировать графическое окно или контекст рендеринга OpenGL/EGL",
            "Display authorization rejected, unavailable X/Wayland socket, or unsupported GL driver in VM/RDP/VNC",
            "Отказ авторизации XAUTHORITY, недоступный сокет дисплея или сбой драйвера OpenGL в VM/RDP/VNC",
            vec![
                format!("Run in CLI/TUI mode instead: {}", self.cli_fallback_cmd),
                "Try forcing software rendering: LIBGL_ALWAYS_SOFTWARE=1 display-inspector --gui"
                    .to_owned(),
                "Check DISPLAY, WAYLAND_DISPLAY, and XAUTHORITY permissions".to_owned(),
            ],
            Some(format!(
                "display={:?}; wayland={:?}; software_pref={}; error={reason}",
                self.display, self.wayland_display, self.software_rendering_recommended
            )),
        )
    }
}

/// Pure heuristic deciding whether a no-argument invocation should launch GUI directly
/// (e.g. double-clicking the binary from Fly / Nautilus outside a terminal).
#[must_use]
pub fn should_auto_launch_gui(
    has_args: bool,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
    display: Option<&str>,
    wayland_display: Option<&str>,
) -> bool {
    if has_args || stdin_is_tty || stdout_is_tty {
        return false;
    }
    let has_display = display.is_some_and(|v| !v.trim().is_empty())
        || wayland_display.is_some_and(|v| !v.trim().is_empty());
    has_display
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn extra_lib_dirs_from_env() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(ld_path) = env::var_os("LD_LIBRARY_PATH") {
        for p in env::split_paths(&ld_path) {
            if !p.as_os_str().is_empty() {
                dirs.push(p);
            }
        }
    }
    dirs
}

fn find_shared_library(soname: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in extra_dirs {
        let candidate = dir.join(soname);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for dir in LIB_SEARCH_DIRS {
        let candidate = Path::new(dir).join(soname);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn has_any_dri_render_node(dri_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dri_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str() {
            if s.starts_with("renderD") {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn build_gui_error_report(
    code: ErrorCode,
    lang: Language,
    summary_en: &str,
    summary_ru: &str,
    cause_en: &str,
    cause_ru: &str,
    steps: Vec<String>,
    technical_detail: Option<String>,
) -> ErrorReport {
    let (summary, probable_cause) = match lang {
        Language::En => (summary_en.to_owned(), cause_en.to_owned()),
        Language::Ru => (summary_ru.to_owned(), cause_ru.to_owned()),
    };
    ErrorReport {
        code,
        summary,
        probable_cause,
        remediation_steps: steps,
        technical_detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_report() -> GuiPreflightReport {
        GuiPreflightReport {
            display: Some(":0".to_owned()),
            wayland_display: None,
            has_x11_lib: true,
            has_wayland_lib: false,
            has_xkbcommon_lib: false,
            has_gl_or_egl_lib: true,
            has_dri_render_node: true,
            software_rendering_recommended: false,
            software_reason: None,
            cli_fallback_cmd: "display-inspector --display :0".to_owned(),
        }
    }

    #[test]
    fn headless_without_display_returns_clean_error_report() {
        let mut r = sample_report();
        r.display = None;
        r.wayland_display = None;
        let Err(err_en) = r.check_launchable(Language::En) else {
            panic!("expected error report without display");
        };
        assert_eq!(err_en.code, ErrorCode::DisplayConnect);
        assert!(err_en
            .remediation_steps
            .iter()
            .any(|s| s.contains("display-inspector")));

        let Err(err_ru) = r.check_launchable(Language::Ru) else {
            panic!("expected Russian error report without display");
        };
        assert!(err_ru.summary.contains("Графическое окружение"));
    }

    #[test]
    fn missing_gui_libs_returns_actionable_report() {
        let mut r = sample_report();
        r.has_x11_lib = false;
        let Err(err) = r.check_launchable(Language::En) else {
            panic!("expected error when libX11 is missing");
        };
        assert_eq!(err.code, ErrorCode::MissingExtension);
        assert!(err.remediation_steps.iter().any(|s| s.contains("CLI/TUI")));
    }

    #[test]
    fn missing_gl_and_egl_returns_error() {
        let mut r = sample_report();
        r.has_gl_or_egl_lib = false;
        assert!(r.check_launchable(Language::En).is_err());
    }

    #[test]
    fn valid_x11_or_wayland_passes_preflight() {
        assert!(sample_report().check_launchable(Language::En).is_ok());

        let mut wayland = sample_report();
        wayland.display = None;
        wayland.has_x11_lib = false;
        wayland.wayland_display = Some("wayland-0".to_owned());
        wayland.has_wayland_lib = true;
        wayland.has_xkbcommon_lib = true;
        assert!(wayland.check_launchable(Language::En).is_ok());
    }

    #[test]
    fn smart_gui_launch_heuristic_respects_tty_and_args() {
        assert!(should_auto_launch_gui(
            false,
            false,
            false,
            Some(":0"),
            None
        ));
        assert!(should_auto_launch_gui(
            false,
            false,
            false,
            None,
            Some("wayland-0")
        ));
        assert!(!should_auto_launch_gui(
            true,
            false,
            false,
            Some(":0"),
            None
        ));
        assert!(!should_auto_launch_gui(
            false,
            true,
            false,
            Some(":0"),
            None
        ));
        assert!(!should_auto_launch_gui(
            false,
            false,
            true,
            Some(":0"),
            None
        ));
        assert!(!should_auto_launch_gui(false, false, false, None, None));
        assert!(!should_auto_launch_gui(false, false, false, Some(""), None));
    }
}
