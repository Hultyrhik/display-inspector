//! Terminal hygiene, signal handling (`SIGINT`, `SIGTERM`, `SIGHUP`), `BrokenPipe`-safe I/O,
//! color policy, and Unicode/ASCII glyph fallback.
//!
//! Zero `unsafe` code: uses `crossterm` for terminal state restoration and `signal-hook`
//! for POSIX signal flags.

use std::io::{self, IsTerminal, Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};

use crossterm::cursor::{Hide, Show};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::flag as signal_flag;

/// Global flag tracking whether the process currently owns an active TUI alternate screen.
static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_INSTALLED: Once = Once::new();

/// CLI `--color` option.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMode {
    #[default]
    Auto,
    Always,
    Never,
}

/// Resolves whether ANSI colors should be emitted based on CLI flag, TTY status, and environment.
#[must_use]
pub fn should_use_color(
    mode: ColorMode,
    is_tty: bool,
    no_color_env: Option<&str>,
    term_env: Option<&str>,
) -> bool {
    match mode {
        ColorMode::Always => true,
        ColorMode::Never => false,
        ColorMode::Auto => {
            if !is_tty {
                return false;
            }
            if no_color_env.is_some() {
                return false;
            }
            if let Some(term) = term_env {
                if term.eq_ignore_ascii_case("dumb") || term.trim().is_empty() {
                    return false;
                }
            }
            true
        }
    }
}

/// Resolves color policy from the real process environment.
#[must_use]
pub fn resolve_color_from_env(mode: ColorMode, is_tty: bool) -> bool {
    let no_color = std::env::var_os("NO_COLOR").map(|v| v.to_string_lossy().into_owned());
    let term = std::env::var("TERM").ok();
    should_use_color(mode, is_tty, no_color.as_deref(), term.as_deref())
}

/// Determines whether ASCII-only table borders and markers should be used.
#[must_use]
pub fn should_use_ascii(force_ascii: bool, term_env: Option<&str>, lang_env: Option<&str>) -> bool {
    if force_ascii {
        return true;
    }
    if let Some(term) = term_env {
        if term.eq_ignore_ascii_case("dumb") || term.eq_ignore_ascii_case("linux") {
            return true;
        }
    }
    if let Some(lang) = lang_env {
        let lower = lang.to_ascii_lowercase();
        if lower == "c" || lower == "posix" {
            return true;
        }
    }
    false
}

/// Resolves ASCII fallback from the real process environment.
#[must_use]
pub fn resolve_ascii_from_env(force_ascii: bool) -> bool {
    let term = std::env::var("TERM").ok();
    let lang = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_CTYPE"))
        .or_else(|_| std::env::var("LANG"))
        .ok();
    should_use_ascii(force_ascii, term.as_deref(), lang.as_deref())
}

/// Box-drawing and indicator glyphs supporting both Unicode and pure ASCII terminals.
#[derive(Debug, Clone, Copy)]
pub struct GlyphSet {
    pub ascii: bool,
    pub hline: &'static str,
    pub arrow_up: &'static str,
    pub arrow_down: &'static str,
    pub marker_selected: &'static str,
    pub marker_leak: &'static str,
    pub marker_orphan: &'static str,
    pub delta_label: &'static str,
    pub bullet: &'static str,
}

impl GlyphSet {
    /// Returns either Unicode or ASCII glyph set.
    #[must_use]
    pub const fn new(ascii: bool) -> Self {
        if ascii {
            Self {
                ascii: true,
                hline: "-",
                arrow_up: "^",
                arrow_down: "v",
                marker_selected: ">",
                marker_leak: "!",
                marker_orphan: "X",
                delta_label: "d",
                bullet: "*",
            }
        } else {
            Self {
                ascii: false,
                hline: "─",
                arrow_up: "▲",
                arrow_down: "▼",
                marker_selected: "▸",
                marker_leak: "!",
                marker_orphan: "☠",
                delta_label: "Δ",
                bullet: "•",
            }
        }
    }

    /// Returns the matching `ratatui` border set.
    #[must_use]
    pub const fn border_set(self) -> ratatui::symbols::border::Set {
        if self.ascii {
            ratatui::symbols::border::Set {
                top_left: "+",
                top_right: "+",
                bottom_left: "+",
                bottom_right: "+",
                vertical_left: "|",
                vertical_right: "|",
                horizontal_top: "-",
                horizontal_bottom: "-",
            }
        } else {
            ratatui::symbols::border::PLAIN
        }
    }
}

/// Returns `true` when both stdin and stdout are attached to an interactive terminal.
#[must_use]
pub fn is_interactive_tty() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Restores terminal modes if [`TERMINAL_ACTIVE`] is currently set.
///
/// Safe to call multiple times from `Drop`, signal cleanup, or the panic hook.
pub fn restore_terminal_best_effort() {
    if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        let mut stdout = io::stdout();
        let _ = execute!(stdout, Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
        let _ = stdout.flush();
    }
}

/// Installs a panic hook that always restores raw mode and alternate screen before printing.
pub fn install_panic_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_best_effort();
            previous(info);
        }));
    });
}

/// Registers safe signal flags for `SIGINT`, `SIGTERM`, and `SIGHUP`.
pub fn register_shutdown_signals() -> io::Result<Arc<AtomicBool>> {
    let shutdown = Arc::new(AtomicBool::new(false));
    for sig in [SIGINT, SIGTERM, SIGHUP] {
        signal_flag::register(sig, Arc::clone(&shutdown))?;
    }
    Ok(shutdown)
}

/// RAII guard owning raw mode, alternate screen, and cursor visibility for the TUI.
pub struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    /// Enters raw mode + alternate screen and returns a guarded `ratatui` terminal.
    pub fn enter() -> io::Result<Self> {
        install_panic_hook();
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen, Hide) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);

        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(err) => {
                restore_terminal_best_effort();
                Err(err)
            }
        }
    }

    /// Mutable reference to the underlying `ratatui::Terminal`.
    pub fn terminal_mut(&mut self) -> &mut Terminal<CrosstermBackend<Stdout>> {
        &mut self.terminal
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.terminal.show_cursor();
        restore_terminal_best_effort();
    }
}

/// Writes `bytes` to `writer`, converting [`io::ErrorKind::BrokenPipe`] into `Ok(false)`.
///
/// Returns `Ok(true)` when all bytes were written, `Ok(false)` when the reader closed the pipe.
pub fn write_all_pipe_safe(writer: &mut impl Write, bytes: &[u8]) -> io::Result<bool> {
    match writer.write_all(bytes) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(err),
    }
}

/// Flushes `writer`, converting [`io::ErrorKind::BrokenPipe`] into `Ok(false)`.
pub fn flush_pipe_safe(writer: &mut impl Write) -> io::Result<bool> {
    match writer.flush() {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(err),
    }
}

/// Writes a string to `stdout` without panicking on `BrokenPipe`.
///
/// Returns `Ok(true)` on success, `Ok(false)` on `BrokenPipe`.
pub fn write_stdout_safe(text: &str) -> io::Result<bool> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    if !write_all_pipe_safe(&mut handle, text.as_bytes())? {
        return Ok(false);
    }
    flush_pipe_safe(&mut handle)
}

/// Writes a string to `stderr` without panicking on `BrokenPipe`.
pub fn write_stderr_safe(text: &str) -> io::Result<bool> {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    if !write_all_pipe_safe(&mut handle, text.as_bytes())? {
        return Ok(false);
    }
    flush_pipe_safe(&mut handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BrokenPipeWriter;

    impl Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
    }

    #[test]
    fn broken_pipe_is_handled_cleanly_without_panic() {
        let mut writer = BrokenPipeWriter;
        assert!(!write_all_pipe_safe(&mut writer, b"hello").unwrap());
        assert!(!flush_pipe_safe(&mut writer).unwrap());
    }

    #[test]
    fn color_policy_respects_no_color_and_dumb_term() {
        assert!(!should_use_color(
            ColorMode::Auto,
            false,
            None,
            Some("xterm-256color")
        ));
        assert!(!should_use_color(
            ColorMode::Auto,
            true,
            Some("1"),
            Some("xterm-256color")
        ));
        assert!(!should_use_color(
            ColorMode::Auto,
            true,
            Some(""),
            Some("xterm-256color")
        ));
        assert!(!should_use_color(ColorMode::Auto, true, None, Some("dumb")));
        assert!(should_use_color(
            ColorMode::Auto,
            true,
            None,
            Some("xterm-256color")
        ));
        assert!(should_use_color(
            ColorMode::Always,
            false,
            Some("1"),
            Some("dumb")
        ));
        assert!(!should_use_color(
            ColorMode::Never,
            true,
            None,
            Some("xterm-256color")
        ));
    }

    #[test]
    fn ascii_policy_detects_forced_dumb_linux_and_c_locale() {
        assert!(should_use_ascii(
            true,
            Some("xterm-256color"),
            Some("ru_RU.UTF-8")
        ));
        assert!(should_use_ascii(false, Some("dumb"), Some("en_US.UTF-8")));
        assert!(should_use_ascii(false, Some("linux"), Some("en_US.UTF-8")));
        assert!(should_use_ascii(false, Some("xterm-256color"), Some("C")));
        assert!(should_use_ascii(
            false,
            Some("xterm-256color"),
            Some("POSIX")
        ));
        assert!(!should_use_ascii(
            false,
            Some("xterm-256color"),
            Some("ru_RU.UTF-8")
        ));
    }

    #[test]
    fn ascii_glyph_set_contains_only_ascii_chars() {
        let g = GlyphSet::new(true);
        for s in [
            g.hline,
            g.arrow_up,
            g.arrow_down,
            g.marker_selected,
            g.marker_leak,
            g.marker_orphan,
            g.delta_label,
            g.bullet,
        ] {
            assert!(s.is_ascii(), "expected ASCII glyph, got {s:?}");
        }
    }
}
