//! End-to-end `Xvfb` test suite for QA/CI Watchdog mode (task 018).
//!
//! Verifies:
//! 1. `demo-leak --resource cursor --retain-after-exit` + Watchdog `--until-exit --fail-on-leak`
//!    -> exit code `10`, valid `report.json` and `junit.xml`.
//! 2. `demo-leak --cleanup` + Watchdog `--until-exit --fail-on-leak` -> exit code `0`.
//! 3. `--wait-for-app-secs 5` waits for an app launched 1 second after Watchdog starts.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use display_inspector_core::{ConnectionTarget, X11Backend, DEMO_LEAK_APP_NAME};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_display-inspector")
}

fn require_xvfb() -> bool {
    matches!(
        std::env::var("DISPLAY_INSPECTOR_REQUIRE_XVFB").as_deref(),
        Ok("1" | "true" | "TRUE")
    ) || matches!(std::env::var("CI").as_deref(), Ok("1" | "true" | "TRUE"))
}

struct XvfbGuard {
    display: String,
    child: Child,
}

impl XvfbGuard {
    fn start(offset_seed: u32) -> Option<Self> {
        let base_display = 240 + ((std::process::id() + offset_seed) % 30);
        for offset in 0..5 {
            let num = base_display + offset;
            let lock_path = format!("/tmp/.X{num}-lock");
            let sock_path = format!("/tmp/.X11-unix/X{num}");
            if Path::new(&lock_path).exists() || Path::new(&sock_path).exists() {
                continue;
            }
            let display = format!(":{num}");
            let mut child = match Command::new("Xvfb")
                .args([
                    &display,
                    "-screen",
                    "0",
                    "640x480x24",
                    "-nolisten",
                    "tcp",
                    "-noreset",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(_) => return None,
            };

            let deadline = Instant::now() + Duration::from_millis(1200);
            while Instant::now() < deadline {
                if Path::new(&sock_path).exists()
                    && X11Backend::connect(ConnectionTarget::for_display(display.clone())).is_ok()
                {
                    return Some(Self { display, child });
                }
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }

            let _ = child.kill();
            let _ = child.wait();
            if let Some(mut stderr) = child.stderr.take() {
                let mut err_text = String::new();
                let _ = stderr.read_to_string(&mut err_text);
                if err_text.contains("failed to bind listener")
                    || err_text.contains("failed to create listener")
                {
                    return None;
                }
            }
        }
        None
    }
}

impl Drop for XvfbGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn acquire_xvfb(offset_seed: u32) -> Option<XvfbGuard> {
    let guard = XvfbGuard::start(offset_seed);
    if guard.is_none() {
        if require_xvfb() {
            panic!("Xvfb is required (CI/DISPLAY_INSPECTOR_REQUIRE_XVFB=1) but failed to start");
        }
        eprintln!("WARNING: Xvfb unavailable or UNIX listener restricted; skipping E2E test.");
    }
    guard
}

#[test]
fn e2e_watchdog_detects_retained_orphan_leak_and_writes_reports() {
    let Some(xvfb) = acquire_xvfb(1) else {
        return;
    };
    let display = xvfb.display.clone();
    let dir = std::env::temp_dir().join(format!("di-wd-orphan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let report_json = dir.join("report.json");
    let junit_xml = dir.join("junit.xml");

    let mut demo = Command::new(bin_path())
        .args([
            "demo-leak",
            "--display",
            &display,
            "--resource",
            "cursor",
            "--count",
            "12",
            "--rate",
            "0",
            "--hold-seconds",
            "2",
            "--retain-after-exit",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn demo-leak");

    let output = Command::new(bin_path())
        .args([
            "--display",
            &display,
            "-a",
            DEMO_LEAK_APP_NAME,
            "--wait-for-app-secs",
            "5",
            "--until-exit",
            "--post-exit-grace-secs",
            "1",
            "--fail-on-leak",
            "-o",
            report_json.to_str().unwrap(),
            "--junit-xml",
            junit_xml.to_str().unwrap(),
        ])
        .output()
        .expect("run watchdog");

    let _ = demo.wait();

    assert_eq!(
        output.status.code(),
        Some(10),
        "expected exit code 10 for retained leak, stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let json_text = std::fs::read_to_string(&report_json).expect("read report.json");
    assert!(json_text.contains("\"schema_version\": \"1.0\""));
    let junit_text = std::fs::read_to_string(&junit_xml).expect("read junit.xml");
    assert!(junit_text.contains("<testsuites "));
    assert!(junit_text.contains("<failure "));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn e2e_watchdog_passes_for_clean_control_client() {
    let Some(xvfb) = acquire_xvfb(7) else {
        return;
    };
    let display = xvfb.display.clone();

    let mut demo = Command::new(bin_path())
        .args([
            "demo-leak",
            "--display",
            &display,
            "--resource",
            "cursor",
            "--count",
            "5",
            "--rate",
            "0",
            "--hold-seconds",
            "2",
            "--cleanup",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn clean demo-leak");

    let output = Command::new(bin_path())
        .args([
            "--display",
            &display,
            "-a",
            DEMO_LEAK_APP_NAME,
            "--wait-for-app-secs",
            "5",
            "--until-exit",
            "--post-exit-grace-secs",
            "1",
            "--fail-on-leak",
            "--quiet",
        ])
        .output()
        .expect("run watchdog");

    let _ = demo.wait();

    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit code 0 for clean client, stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("PASS |"));
}

#[test]
fn e2e_watchdog_wait_for_app_catches_delayed_start() {
    let Some(xvfb) = acquire_xvfb(13) else {
        return;
    };
    let display = xvfb.display.clone();
    let display_for_thread = display.clone();

    let starter = thread::spawn(move || {
        thread::sleep(Duration::from_millis(1000));
        let mut child = Command::new(bin_path())
            .args([
                "demo-leak",
                "--display",
                &display_for_thread,
                "--resource",
                "cursor",
                "--count",
                "3",
                "--rate",
                "0",
                "--hold-seconds",
                "2",
                "--cleanup",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn delayed demo-leak");
        let _ = child.wait();
    });

    let output = Command::new(bin_path())
        .args([
            "--display",
            &display,
            "-a",
            DEMO_LEAK_APP_NAME,
            "--wait-for-app-secs",
            "5",
            "--watch-seconds",
            "1",
            "--fail-on-leak",
            "--quiet",
        ])
        .output()
        .expect("run watchdog with wait-for-app");

    let _ = starter.join();

    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit code 0 after delayed start, stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
