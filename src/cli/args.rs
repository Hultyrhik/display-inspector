//! Command-line definition (`clap` derive), shell completions, and manpage generation.

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{generate, Shell};
use clap_mangen::Man;
use display_inspector_core::{
    app_version, parse_plus_f64, parse_plus_u64, InspectorError, ResourceThreshold,
    DEFAULT_POST_EXIT_GRACE_SECS,
};

use super::terminal::ColorMode;

/// Color output mode argument for `clap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum ColorArg {
    #[default]
    Auto,
    Always,
    Never,
}

impl From<ColorArg> for ColorMode {
    fn from(value: ColorArg) -> Self {
        match value {
            ColorArg::Auto => Self::Auto,
            ColorArg::Always => Self::Always,
            ColorArg::Never => Self::Never,
        }
    }
}

/// Supported export file formats for `--format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormatArg {
    Txt,
    Json,
    Csv,
    Md,
}

impl From<ExportFormatArg> for display_inspector_core::ExportFormat {
    fn from(value: ExportFormatArg) -> Self {
        match value {
            ExportFormatArg::Txt => Self::Txt,
            ExportFormatArg::Json => Self::Json,
            ExportFormatArg::Csv => Self::Csv,
            ExportFormatArg::Md => Self::Md,
        }
    }
}

/// Supported shell completion targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ShellArg {
    Bash,
    Zsh,
    Fish,
}

impl From<ShellArg> for Shell {
    fn from(value: ShellArg) -> Self {
        match value {
            ShellArg::Bash => Self::Bash,
            ShellArg::Zsh => Self::Zsh,
            ShellArg::Fish => Self::Fish,
        }
    }
}

/// Linux display server resource inspector and leak detector (CLI, TUI, and GUI).
#[derive(Debug, Clone, Parser)]
#[command(
    name = "display-inspector",
    version = app_version(),
    about = "Linux display server resource inspector and leak detector",
    long_about = "Inspect X11/XWayland clients, detect live and post-exit resource leaks, monitor 1-second history (up to 10,000 records), and export diagnostic reports.",
    after_help = "Examples:\n  display-inspector\n  display-inspector -a firefox\n  display-inspector -a firefox --once\n  display-inspector --leaks-only --once\n  display-inspector -a demo --pid 12345 -o report.txt\n  display-inspector demo-leak --resource cursor --count 25 --rate 5\n  display-inspector --system-info --debug\n  display-inspector --probe-display --display :99\n  display-inspector completions bash"
)]
pub struct Cli {
    /// Case-insensitive application selector (matches app name, WM_CLASS, exe basename, or window title).
    #[arg(short = 'a', long = "app", value_name = "NAME")]
    pub app: Option<String>,

    /// Select or disambiguate a client by exact process ID.
    #[arg(short = 'p', long = "pid", value_name = "PID")]
    pub pid: Option<u32>,

    /// Select or disambiguate a client by XID base (hex like 0x00400000 or decimal).
    #[arg(
        short = 'i',
        long = "id",
        alias = "client-id",
        value_name = "XID",
        value_parser = parse_u32_hex_or_dec
    )]
    pub id: Option<u32>,

    /// Print a single non-interactive snapshot (client list or selected app) to stdout and exit.
    #[arg(long = "once")]
    pub once: bool,

    /// Destination path for saving a history report (format inferred from extension or --format).
    #[arg(short = 'o', long = "output", value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Output format for -o / --output reports (txt, json, csv, md).
    #[arg(long = "format", value_enum, value_name = "FORMAT")]
    pub format: Option<ExportFormatArg>,

    /// Export a sanitized diagnostic bug-report bundle (.tar.gz).
    #[arg(long = "export-bundle", value_name = "PATH")]
    pub export_bundle: Option<PathBuf>,

    /// Mask /home/<user>, active username, and local hostname in exported reports/bundles.
    #[arg(long = "anonymize")]
    pub anonymize: bool,

    /// Save a Baseline ("Before") snapshot JSON file for later comparison.
    #[arg(long = "save-baseline", value_name = "PATH")]
    pub save_baseline: Option<PathBuf>,

    /// Compare current snapshot against a previously saved Baseline JSON file.
    #[arg(long = "diff-baseline", value_name = "PATH")]
    pub diff_baseline: Option<PathBuf>,

    /// QA/CI Watchdog: monitor the selected application for exactly N seconds.
    #[arg(
        long = "watch-seconds",
        value_name = "N",
        conflicts_with = "until_exit"
    )]
    pub watch_seconds: Option<u64>,

    /// QA/CI Watchdog: monitor until the target process exits, plus post-exit grace check.
    #[arg(long = "until-exit", conflicts_with = "watch_seconds")]
    pub until_exit: bool,

    /// Safety timeout in seconds for --until-exit (exits with code 124 on expiry).
    #[arg(long = "max-wait-seconds", value_name = "T")]
    pub max_wait_seconds: Option<u64>,

    /// Seconds to keep checking after process exit for OrphanedLeak (default: 3).
    #[arg(
        long = "post-exit-grace-secs",
        value_name = "S",
        default_value_t = DEFAULT_POST_EXIT_GRACE_SECS
    )]
    pub post_exit_grace_secs: u64,

    /// Wait up to W seconds for the target application to appear on the display server.
    #[arg(long = "wait-for-app-secs", value_name = "W")]
    pub wait_for_app_secs: Option<u64>,

    /// Ignore initial startup allocations for S seconds and auto-capture Baseline after warmup.
    #[arg(long = "warmup-seconds", value_name = "S", default_value_t = 0)]
    pub warmup_seconds: u64,

    /// Return exit code 10 if SuspectedLeak or OrphanedLeak is detected.
    #[arg(long = "fail-on-leak")]
    pub fail_on_leak: bool,

    /// Fail (exit code 10) if total objects exceed N.
    #[arg(long = "max-objects", value_name = "N")]
    pub max_objects: Option<u64>,

    /// Fail (exit code 10) if object growth over Baseline exceeds +N.
    #[arg(
        long = "max-object-growth",
        value_name = "+N",
        value_parser = parse_plus_u64
    )]
    pub max_object_growth: Option<u64>,

    /// Fail (exit code 10) if estimated memory exceeds MB (MiB).
    #[arg(long = "max-memory-mb", value_name = "MB")]
    pub max_memory_mb: Option<f64>,

    /// Fail (exit code 10) if memory growth over Baseline exceeds +MB (MiB).
    #[arg(
        long = "max-memory-growth-mb",
        value_name = "+MB",
        value_parser = parse_plus_f64
    )]
    pub max_memory_growth_mb: Option<f64>,

    /// Fail (exit code 10) if a resource count exceeds N (repeatable, e.g. Cursor=50).
    #[arg(
        long = "max-resource",
        value_name = "TYPE=N",
        value_parser = ResourceThreshold::parse
    )]
    pub max_resource: Vec<ResourceThreshold>,

    /// Fail (exit code 10) if a resource grows over Baseline by more than +N (e.g. Cursor=+2).
    #[arg(
        long = "max-resource-growth",
        value_name = "TYPE=+N",
        value_parser = ResourceThreshold::parse
    )]
    pub max_resource_growth: Vec<ResourceThreshold>,

    /// Reference JSON baseline file from a previous release for Watchdog comparison.
    #[arg(long = "baseline-file", value_name = "PATH")]
    pub baseline_file: Option<PathBuf>,

    /// Write a standard JUnit XML report for CI systems (GitHub Actions, GitLab CI, Jenkins).
    #[arg(long = "junit-xml", value_name = "PATH")]
    pub junit_xml: Option<PathBuf>,

    /// Print only a concise single-line PASS/FAIL verdict in Watchdog mode.
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Show extended server diagnostics, poll timings, raw XIDs/atoms, and Debug Info log buffer.
    #[arg(short = 'd', long = "debug", global = true)]
    pub debug: bool,

    /// Opt-in X11 RECORD XID lifecycle tracing (Create*/Free* per XID) for the selected app.
    #[arg(long = "trace-xid", alias = "trace-requests")]
    pub trace_xid: bool,

    /// Show only clients with leak or orphan indicators (always excludes [self]).
    #[arg(long = "leaks-only", alias = "only-leaking")]
    pub leaks_only: bool,

    /// Control ANSI color output (auto respects NO_COLOR and TERM=dumb).
    #[arg(long = "color", value_enum, default_value_t = ColorArg::Auto)]
    pub color: ColorArg,

    /// Force ASCII-only table borders and indicators (useful for Astra Linux TTY / legacy SSH).
    #[arg(long = "ascii")]
    pub ascii: bool,

    /// Write structured tracing logs to the specified file.
    #[arg(long = "log-file", value_name = "PATH")]
    pub log_file: Option<PathBuf>,

    /// Launch the graphical interface (single-binary GUI mode).
    #[arg(short = 'g', long = "gui")]
    pub gui: bool,

    /// Target X11 display specification (e.g. :0, :99, localhost:10.0).
    #[arg(short = 'D', long = "display", value_name = "SPEC", global = true)]
    pub display: Option<String>,

    /// Explicit path to an XAUTHORITY cookie file (overrides smart auto-discovery).
    #[arg(long = "xauthority", value_name = "PATH", global = true)]
    pub xauthority: Option<PathBuf>,

    /// List all discovered X11, XWayland, SSH-forwarded, and Wayland displays and exit.
    #[arg(long = "list-displays")]
    pub list_displays: bool,

    /// Print full OS, display-stack, output-pipeline, and data-source provenance report.
    #[arg(long = "system-info")]
    pub system_info: bool,

    /// Run a single-shot X11 client and leak probe table.
    #[arg(long = "probe-display")]
    pub probe_display: bool,

    /// Capture visual elements (windows, pixmaps, cursor) for a client.
    #[arg(long = "inspect-visual")]
    pub inspect_visual: bool,

    /// Directory to dump captured PNG visual elements into (with --inspect-visual).
    #[arg(long = "dump-visual", value_name = "DIR")]
    pub dump_visual: Option<PathBuf>,

    /// Generate man page `display-inspector.1` into the specified directory (packaging helper).
    #[arg(long = "generate-manpage", value_name = "DIR", hide = true)]
    pub generate_manpage: Option<PathBuf>,

    /// Subcommands for shell completions and built-in test fixture apps.
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Top-level CLI subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum Commands {
    /// Generate shell completion scripts for bash, zsh, or fish.
    Completions {
        /// Target shell.
        #[arg(value_enum)]
        shell: ShellArg,
    },

    /// Run built-in valid, leaking, or invalid test fixture applications.
    #[command(name = "test-app")]
    TestApp(TestAppArgs),

    /// Interactive generator of reproducible resource leaks and clean control clients.
    #[command(name = "demo-leak")]
    DemoLeak(DemoLeakArgs),

    /// Fast, non-intrusive environment self-check (OS, security, sockets, extensions, DRM, GUI).
    #[command(name = "doctor")]
    Doctor(DoctorArgs),
}

/// Format selector for `display-inspector doctor --format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum DoctorFormatArg {
    #[default]
    Text,
    Json,
}

/// Arguments for the `doctor` self-check subcommand (task 021).
#[derive(Debug, Clone, Default, Args)]
pub struct DoctorArgs {
    /// Output format (text or json).
    #[arg(long = "format", value_enum, default_value_t = DoctorFormatArg::Text)]
    pub format: DoctorFormatArg,

    /// Skip the live X11 server round-trip probe.
    #[arg(long = "no-probe")]
    pub no_probe: bool,

    /// Use ASCII-only separators in text output (implies no color).
    #[arg(long = "ascii")]
    pub ascii: bool,
}

/// Arguments for the interactive `demo-leak` generator subcommand (task 010).
#[derive(Debug, Clone, Args)]
pub struct DemoLeakArgs {
    /// Resource kind to create (cursor, pixmap, gc, window, mixed).
    #[arg(long = "resource", value_name = "KIND", default_value = "cursor")]
    pub resource: String,

    /// Total number of test objects to create (safety cap: 2000 unless --allow-large).
    #[arg(long = "count", value_name = "N", default_value_t = 30)]
    pub count: u32,

    /// Creation rate in objects per second (0 = instant burst).
    #[arg(long = "rate", value_name = "N", default_value_t = 5)]
    pub rate: u32,

    /// Optional staircase interval in seconds (creates bursts separated by pauses).
    #[arg(long = "staircase-interval-secs", value_name = "S")]
    pub staircase_interval_secs: Option<u64>,

    /// How many seconds to hold the connection open after creating resources.
    #[arg(long = "hold-seconds", value_name = "S", default_value_t = 5)]
    pub hold_seconds: u64,

    /// Pixmap dimensions formatted as WxH (e.g. 64x64, 128x128).
    #[arg(
        long = "pixmap-size",
        value_name = "WxH",
        default_value = "64x64",
        value_parser = parse_dimensions
    )]
    pub pixmap_size: (u16, u16),

    /// Call SetCloseDownMode(RetainPermanent) so resources survive after process exit.
    #[arg(long = "retain-after-exit")]
    pub retain_after_exit: bool,

    /// Spawn a bounded helper holding the inherited X11 socket FD open for S seconds after exit.
    #[arg(long = "inherit-fd-seconds", value_name = "S")]
    pub inherit_fd_seconds: Option<u64>,

    /// Healthy control mode: explicitly free all created resources before exiting.
    #[arg(long = "cleanup")]
    pub cleanup: bool,

    /// Allow exceeding safety limits (--count, pixmap bytes, hold/inherit-fd seconds).
    #[arg(long = "allow-large")]
    pub allow_large: bool,

    /// Clean up a retained client slot by XID base (hex like 0x00400000 or decimal).
    #[arg(long = "cleanup-xid", value_name = "XID", value_parser = parse_u32_hex_or_dec)]
    pub cleanup_xid: Option<u32>,

    /// Internal helper flag holding inherited stdin FD open for S seconds.
    #[arg(long = "internal-hold-fd-seconds", value_name = "S", hide = true)]
    pub internal_hold_fd_seconds: Option<u64>,
}

/// Arguments for the `test-app` fixture subcommand.
#[derive(Debug, Clone, Default, Args)]
pub struct TestAppArgs {
    /// List all available fixture scenarios.
    #[arg(long = "list")]
    pub list: bool,

    /// Scenario name to execute.
    #[arg(long = "scenario", value_name = "NAME")]
    pub scenario: Option<String>,

    /// Number of test objects to create.
    #[arg(long = "count", value_name = "N")]
    pub count: Option<u32>,

    /// How long to hold created resources (milliseconds).
    #[arg(long = "hold-ms", value_name = "MS")]
    pub hold_ms: Option<u64>,

    /// Delay between creation steps (milliseconds).
    #[arg(long = "step-delay-ms", value_name = "MS")]
    pub step_delay_ms: Option<u64>,

    /// Pixmap dimensions formatted as WxH (e.g. 64x64).
    #[arg(long = "pixmap-size", value_name = "WxH", value_parser = parse_dimensions)]
    pub pixmap_size: Option<(u16, u16)>,

    /// Allow exceeding default fixture safety limits.
    #[arg(long = "allow-large")]
    pub allow_large: bool,

    /// Clean up a retained client slot by XID base (hex or decimal).
    #[arg(long = "cleanup-xid", value_name = "XID", value_parser = parse_u32_hex_or_dec)]
    pub cleanup_xid: Option<u32>,
}

/// Parses an XID in hexadecimal (`0x...`) or decimal format.
pub fn parse_u32_hex_or_dec(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let parsed = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16)
    } else {
        trimmed.parse::<u32>()
    };
    parsed
        .map_err(|_| format!("invalid XID value '{raw}' (expected hex like 0x00400000 or decimal)"))
}

/// Parses pixmap dimensions formatted as `WxH` (e.g. `64x64`).
pub fn parse_dimensions(raw: &str) -> Result<(u16, u16), String> {
    let Some((w_str, h_str)) = raw.split_once('x').or_else(|| raw.split_once('X')) else {
        return Err(format!(
            "invalid --pixmap-size '{raw}' (expected WxH, e.g. 64x64)"
        ));
    };
    let w = w_str
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid width in --pixmap-size '{raw}'"))?;
    let h = h_str
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid height in --pixmap-size '{raw}'"))?;
    Ok((w, h))
}

/// Writes shell completion script for `shell` into `writer`.
pub fn generate_completions(shell: ShellArg, writer: &mut impl Write) {
    let mut cmd = Cli::command();
    generate(Shell::from(shell), &mut cmd, "display-inspector", writer);
}

/// Renders and writes `display-inspector.1` man page into `dir`.
pub fn generate_manpage(dir: &Path) -> Result<PathBuf, InspectorError> {
    std::fs::create_dir_all(dir).map_err(|err| {
        InspectorError::io(
            "create manpage output directory",
            Some(dir.to_path_buf()),
            err,
        )
    })?;
    let out_path = dir.join("display-inspector.1");
    let cmd = Cli::command();
    let man = Man::new(cmd);
    let mut buf = Vec::new();
    man.render(&mut buf)
        .map_err(|err| InspectorError::io("render manpage", Some(out_path.clone()), err))?;
    std::fs::write(&out_path, buf)
        .map_err(|err| InspectorError::io("write manpage file", Some(out_path.clone()), err))?;
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("display-inspector");
        full.extend_from_slice(args);
        Cli::try_parse_from(full)
    }

    #[test]
    fn parses_core_cli_flags() {
        let cli = parse(&[
            "-a",
            "Firefox",
            "-p",
            "4242",
            "-i",
            "0x02400000",
            "--once",
            "-o",
            "/tmp/out.txt",
            "-d",
            "--leaks-only",
            "--color",
            "never",
            "--ascii",
            "-D",
            ":99",
            "--log-file",
            "/tmp/di.log",
        ])
        .unwrap();
        assert_eq!(cli.app.as_deref(), Some("Firefox"));
        assert_eq!(cli.pid, Some(4242));
        assert_eq!(cli.id, Some(0x0240_0000));
        assert!(cli.once);
        assert_eq!(cli.output, Some(PathBuf::from("/tmp/out.txt")));
        assert!(cli.debug);
        assert!(cli.leaks_only);
        assert_eq!(cli.color, ColorArg::Never);
        assert!(cli.ascii);
        assert_eq!(cli.display.as_deref(), Some(":99"));
        assert_eq!(cli.log_file, Some(PathBuf::from("/tmp/di.log")));
    }

    #[test]
    fn preserves_legacy_aliases_and_flags() {
        let cli = parse(&[
            "--gui",
            "--system-info",
            "--probe-display",
            "--inspect-visual",
            "--client-id",
            "0x00400000",
            "--dump-visual",
            "/tmp/visual-out",
            "--only-leaking",
        ])
        .unwrap();
        assert!(cli.gui);
        assert!(cli.system_info);
        assert!(cli.probe_display);
        assert!(cli.inspect_visual);
        assert_eq!(cli.id, Some(0x0040_0000));
        assert_eq!(cli.dump_visual, Some(PathBuf::from("/tmp/visual-out")));
        assert!(cli.leaks_only);
    }

    #[test]
    fn parses_test_app_subcommand_and_global_flags() {
        let cli = parse(&[
            "test-app",
            "--scenario",
            "leak-pixmap",
            "--display",
            ":120",
            "--count",
            "8",
            "--pixmap-size",
            "32x32",
            "--hold-ms",
            "100",
            "--debug",
        ])
        .unwrap();
        assert_eq!(cli.display.as_deref(), Some(":120"));
        assert!(cli.debug);
        let Some(Commands::TestApp(sub)) = cli.command else {
            panic!("expected TestApp subcommand");
        };
        assert_eq!(sub.scenario.as_deref(), Some("leak-pixmap"));
        assert_eq!(sub.count, Some(8));
        assert_eq!(sub.pixmap_size, Some((32, 32)));
        assert_eq!(sub.hold_ms, Some(100));
    }

    #[test]
    fn parses_completions_and_generates_scripts() {
        for (name, expected_needle) in [
            ("bash", "display-inspector"),
            ("zsh", "display-inspector"),
            ("fish", "display-inspector"),
        ] {
            let cli = parse(&["completions", name]).unwrap();
            let Some(Commands::Completions { shell }) = cli.command else {
                panic!("expected Completions subcommand");
            };
            let mut buf = Vec::new();
            generate_completions(shell, &mut buf);
            let script = String::from_utf8(buf).unwrap();
            assert!(!script.is_empty());
            assert!(script.contains(expected_needle));
        }
    }

    #[test]
    fn generates_manpage_file() {
        let dir = std::env::temp_dir().join(format!("di-man-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = generate_manpage(&dir).unwrap();
        assert!(path.exists());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("display-inspector"));
        assert!(text.contains(".TH"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_flags_and_dimensions() {
        assert!(parse(&["--invalid-smoke-flag"]).is_err());
        assert!(parse(&["--log-file"]).is_err());
        assert!(parse(&["--display"]).is_err());
        assert!(parse(&["test-app", "--unknown"]).is_err());
        assert!(parse(&["test-app", "--pixmap-size", "bad"]).is_err());
        assert!(parse(&["--id", "not-hex"]).is_err());
    }

    #[test]
    fn help_contains_system_info_and_examples() {
        let mut cmd = Cli::command();
        let help = cmd.render_help().to_string();
        assert!(help.contains("--system-info"));
        assert!(help.contains("--app"));
        assert!(help.contains("completions"));
        assert!(help.contains("demo-leak"));
    }

    #[test]
    fn parses_demo_leak_defaults_and_full_flags() {
        let cli_def = parse(&["demo-leak"]).unwrap();
        let Some(Commands::DemoLeak(def)) = cli_def.command else {
            panic!("expected DemoLeak subcommand");
        };
        assert_eq!(def.resource, "cursor");
        assert_eq!(def.count, 30);
        assert_eq!(def.rate, 5);
        assert_eq!(def.hold_seconds, 5);
        assert_eq!(def.pixmap_size, (64, 64));
        assert!(!def.retain_after_exit);
        assert!(!def.cleanup);
        assert!(!def.allow_large);
        assert_eq!(def.staircase_interval_secs, None);
        assert_eq!(def.inherit_fd_seconds, None);
        assert_eq!(def.cleanup_xid, None);

        let cli_full = parse(&[
            "demo-leak",
            "--display",
            ":99",
            "--resource",
            "pixmap",
            "--count",
            "20",
            "--rate",
            "10",
            "--staircase-interval-secs",
            "4",
            "--hold-seconds",
            "8",
            "--pixmap-size",
            "128x96",
            "--retain-after-exit",
            "--inherit-fd-seconds",
            "6",
            "--cleanup",
            "--allow-large",
        ])
        .unwrap();
        assert_eq!(cli_full.display.as_deref(), Some(":99"));
        let Some(Commands::DemoLeak(full)) = cli_full.command else {
            panic!("expected DemoLeak subcommand");
        };
        assert_eq!(full.resource, "pixmap");
        assert_eq!(full.count, 20);
        assert_eq!(full.rate, 10);
        assert_eq!(full.staircase_interval_secs, Some(4));
        assert_eq!(full.hold_seconds, 8);
        assert_eq!(full.pixmap_size, (128, 96));
        assert!(full.retain_after_exit);
        assert_eq!(full.inherit_fd_seconds, Some(6));
        assert!(full.cleanup);
        assert!(full.allow_large);

        let cli_clean = parse(&["demo-leak", "--cleanup-xid", "0x00400000"]).unwrap();
        let Some(Commands::DemoLeak(clean)) = cli_clean.command else {
            panic!("expected DemoLeak subcommand");
        };
        assert_eq!(clean.cleanup_xid, Some(0x0040_0000));
    }

    #[test]
    fn parses_watchdog_flags_and_rejects_conflicting_modes() {
        let cli = parse(&[
            "-a",
            "demo",
            "--until-exit",
            "--max-wait-seconds",
            "30",
            "--post-exit-grace-secs",
            "2",
            "--wait-for-app-secs",
            "5",
            "--warmup-seconds",
            "1",
            "--fail-on-leak",
            "--max-objects",
            "100",
            "--max-object-growth",
            "+10",
            "--max-memory-mb",
            "16.5",
            "--max-memory-growth-mb",
            "+2.5",
            "--max-resource",
            "Cursor=50",
            "--max-resource-growth",
            "Pixmap=+4",
            "--baseline-file",
            "/tmp/base.json",
            "--junit-xml",
            "/tmp/junit.xml",
            "--quiet",
        ])
        .unwrap();
        assert!(cli.until_exit);
        assert_eq!(cli.max_wait_seconds, Some(30));
        assert_eq!(cli.post_exit_grace_secs, 2);
        assert_eq!(cli.wait_for_app_secs, Some(5));
        assert_eq!(cli.warmup_seconds, 1);
        assert!(cli.fail_on_leak);
        assert_eq!(cli.max_objects, Some(100));
        assert_eq!(cli.max_object_growth, Some(10));
        assert_eq!(cli.max_memory_mb, Some(16.5));
        assert_eq!(cli.max_memory_growth_mb, Some(2.5));
        assert_eq!(cli.max_resource.len(), 1);
        assert_eq!(cli.max_resource_growth.len(), 1);
        assert_eq!(cli.baseline_file, Some(PathBuf::from("/tmp/base.json")));
        assert_eq!(cli.junit_xml, Some(PathBuf::from("/tmp/junit.xml")));
        assert!(cli.quiet);

        assert!(parse(&["-a", "demo", "--watch-seconds", "5", "--until-exit"]).is_err());
        assert!(parse(&["-a", "demo", "--max-resource", "bad"]).is_err());
        assert!(parse(&["-a", "demo", "--max-object-growth", "-1"]).is_err());
    }
}
