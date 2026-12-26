//! End-to-end `Xvfb` leak detection suite for `display-inspector demo-leak` (task 010).
//!
//! Spawns an isolated `Xvfb` instance and exercises the real compiled `display-inspector`
//! binary across:
//! 1. Live `Cursor` growth -> verifies `display-inspector-demo-leak` identity, live cursor
//!    count reaching exact target (`>= 20`), and `LeakDetector` flagging growth/leak.
//! 2. Post-exit retained leak (`--retain-after-exit`) -> after process exit, verifies
//!    `OrphanedLeak` with `Cursor >= 15`, then verifies `--cleanup-xid` reclaims the slot.
//! 3. Clean control client (`--cleanup`) -> after process exit, verifies zero orphaned leaks.
//! 4. Bounded inherited-FD scenario (`--inherit-fd-seconds 2`) -> verifies the client slot
//!    survives briefly after parent exit and disappears cleanly once the child helper exits.
//!
//! In CI (`CI=true`) or when `DISPLAY_INSPECTOR_REQUIRE_XVFB=1`, missing/blocked `Xvfb` fails
//! the test explicitly. Locally in restricted sandboxes without UNIX listener support, it
//! prints a clear warning and skips gracefully.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use display_inspector_core::{
    ConnectionTarget, DisplayBackend, LeakDetector, LeakDetectorConfig, LeakStatus, ResourceKind,
    X11Backend, DEMO_LEAK_APP_NAME,
};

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
        let base_display = 200 + ((std::process::id() + offset_seed) % 40);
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

fn parse_client_id(stdout: &str) -> Option<u32> {
    for token in stdout.split_whitespace() {
        if let Some(hex) = token.strip_prefix("client_id=0x") {
            let clean = hex.trim_matches(|c: char| !c.is_ascii_hexdigit());
            if let Ok(val) = u32::from_str_radix(clean, 16) {
                return Some(val);
            }
        }
    }
    None
}

fn cursor_count(detail: &display_inspector_core::AppDetailedSnapshot) -> u64 {
    detail
        .resources
        .iter()
        .find(|r| r.kind == ResourceKind::Cursor)
        .map_or(0, |r| r.count)
}

#[test]
fn e2e_demo_leak_live_cursor_growth() {
    let Some(xvfb) = acquire_xvfb(1) else {
        return;
    };
    let display = xvfb.display.clone();

    let mut backend = X11Backend::connect(ConnectionTarget::for_display(display.clone()))
        .expect("connect X11Backend to Xvfb");

    let mut child = Command::new(bin_path())
        .args([
            "demo-leak",
            "--display",
            &display,
            "--resource",
            "cursor",
            "--count",
            "20",
            "--rate",
            "6",
            "--hold-seconds",
            "2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn demo-leak");

    let demo_pid = child.id();
    let mut detector = LeakDetector::new(LeakDetectorConfig::default());
    let mut observed_counts: Vec<u64> = Vec::new();
    let mut saw_distinct_name = false;
    let mut last_verdict = LeakStatus::Ok;
    let mut sample_idx = 0u64;

    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Ok(snap) = backend.poll_clients() {
            if let Some(detail) = snap
                .details_by_client
                .values()
                .find(|d| d.summary.pid == Some(demo_pid))
            {
                let mut evaluated = detail.clone();
                // Check distinct WM_CLASS / WM_NAME separation from [self].
                if evaluated.windows.iter().any(|w| {
                    w.title.as_deref() == Some(DEMO_LEAK_APP_NAME)
                        || w.wm_class
                            .as_ref()
                            .is_some_and(|(_, cls)| cls == DEMO_LEAK_APP_NAME)
                }) {
                    saw_distinct_name = true;
                }
                assert!(!evaluated.summary.is_self, "demo-leak must not be [self]");

                let cur = cursor_count(&evaluated);
                if observed_counts.last().copied() != Some(cur) && cur > 0 {
                    observed_counts.push(cur);
                    // Feed real captured XRes frames into LeakDetector across rolling subwindows.
                    detector.evaluate_client(&mut evaluated, sample_idx * 10, true);
                    last_verdict = evaluated.summary.leak_status;
                    sample_idx += 1;
                }
                if cur >= 20 && sample_idx >= 3 {
                    break;
                }
            }
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        thread::sleep(Duration::from_millis(80));
    }

    let output = child.wait_with_output().expect("wait demo-leak");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "demo-leak failed:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        saw_distinct_name,
        "expected distinct window identity '{DEMO_LEAK_APP_NAME}' in polled snapshot"
    );
    assert!(
        observed_counts.iter().copied().max().unwrap_or(0) >= 20,
        "expected live cursor count to reach >= 20, observed={observed_counts:?}"
    );
    assert!(
        matches!(last_verdict, LeakStatus::Growing | LeakStatus::SuspectedLeak),
        "expected LeakDetector to flag Growing/SuspectedLeak for live cursor growth, got {last_verdict:?} (counts={observed_counts:?})"
    );
}

#[test]
fn e2e_demo_leak_retain_after_exit_and_cleanup() {
    let Some(xvfb) = acquire_xvfb(11) else {
        return;
    };
    let display = xvfb.display.clone();

    let output = Command::new(bin_path())
        .args([
            "demo-leak",
            "--display",
            &display,
            "--resource",
            "cursor",
            "--count",
            "15",
            "--rate",
            "0",
            "--hold-seconds",
            "0",
            "--retain-after-exit",
        ])
        .output()
        .expect("run demo-leak --retain-after-exit");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "demo-leak --retain-after-exit failed:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stdout.contains("--cleanup-xid"),
        "expected cleanup hint in stdout:\n{stdout}"
    );
    let retained_xid =
        parse_client_id(&stdout).expect("stdout must contain client_id=0x... for retained slot");
    let xid_arg = format!("0x{retained_xid:08x}");

    let mut backend = X11Backend::connect(ConnectionTarget::for_display(display.clone()))
        .expect("connect X11Backend");
    let snap = backend.poll_clients().expect("poll after retain exit");
    let orphan = snap
        .details_by_client
        .get(&retained_xid)
        .expect("retained client slot must remain in XRes after process exit");
    assert_eq!(orphan.summary.leak_status, LeakStatus::OrphanedLeak);
    assert!(
        cursor_count(orphan) >= 15,
        "expected >= 15 orphaned cursors, got {}",
        cursor_count(orphan)
    );

    // Clean up via CLI `--cleanup-xid`.
    let cleanup = Command::new(bin_path())
        .args([
            "demo-leak",
            "--display",
            &display,
            "--cleanup-xid",
            &xid_arg,
        ])
        .output()
        .expect("run demo-leak --cleanup-xid");
    assert!(
        cleanup.status.success(),
        "cleanup-xid failed: {}",
        String::from_utf8_lossy(&cleanup.stderr)
    );

    let snap_after = backend.poll_clients().expect("poll after cleanup-xid");
    assert!(
        snap_after
            .clients
            .iter()
            .all(|c| c.client_id != retained_xid),
        "retained client slot {xid_arg} must disappear after --cleanup-xid"
    );
}

#[test]
fn e2e_demo_leak_cleanup_control_no_false_positives() {
    let Some(xvfb) = acquire_xvfb(21) else {
        return;
    };
    let display = xvfb.display.clone();

    let output = Command::new(bin_path())
        .args([
            "demo-leak",
            "--display",
            &display,
            "--resource",
            "cursor",
            "--count",
            "15",
            "--rate",
            "0",
            "--hold-seconds",
            "0",
            "--cleanup",
        ])
        .output()
        .expect("run demo-leak --cleanup");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "demo-leak --cleanup failed:\nstdout={stdout}\nstderr={stderr}"
    );
    let client_id = parse_client_id(&stdout).expect("stdout must contain client_id=0x...");

    let mut backend =
        X11Backend::connect(ConnectionTarget::for_display(display)).expect("connect X11Backend");
    // Allow Xvfb a brief moment to finish closing the disconnected client socket.
    // Note: once demo-leak closes cleanly, Xvfb may immediately recycle the same XID base
    // slot for our own inspector connection (`is_self == true`), which confirms release!
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut snap = backend.poll_clients().expect("poll after clean exit");
    while snap
        .clients
        .iter()
        .any(|c| !c.is_self && c.client_id == client_id)
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(50));
        snap = backend.poll_clients().expect("poll after clean exit");
    }
    assert!(
        snap.clients
            .iter()
            .filter(|c| !c.is_self)
            .all(|c| c.client_id != client_id),
        "clean control client must disappear completely after exit (non-self clients: {:?})",
        snap.clients
            .iter()
            .filter(|c| !c.is_self)
            .map(|c| (c.client_id, c.total_objects, c.leak_status))
            .collect::<Vec<_>>()
    );
    assert!(
        snap.clients
            .iter()
            .all(|c| c.leak_status != LeakStatus::OrphanedLeak),
        "clean control run must produce 0 OrphanedLeak false positives"
    );
}

#[test]
fn e2e_demo_leak_inherit_fd_auto_expires() {
    let Some(xvfb) = acquire_xvfb(31) else {
        return;
    };
    let display = xvfb.display.clone();

    let output = Command::new(bin_path())
        .args([
            "demo-leak",
            "--display",
            &display,
            "--resource",
            "cursor",
            "--count",
            "6",
            "--rate",
            "0",
            "--hold-seconds",
            "0",
            "--inherit-fd-seconds",
            "2",
        ])
        .output()
        .expect("run demo-leak --inherit-fd-seconds");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "demo-leak --inherit-fd-seconds failed:\nstdout={stdout}\nstderr={stderr}"
    );
    let client_id = parse_client_id(&stdout).expect("stdout must contain client_id=0x...");

    let mut backend =
        X11Backend::connect(ConnectionTarget::for_display(display)).expect("connect X11Backend");

    // Immediately after parent exits, child helper must still keep the X11 socket open.
    let snap_held = backend.poll_clients().expect("poll while FD held");
    assert!(
        snap_held.clients.iter().any(|c| c.client_id == client_id),
        "expected X11 slot {client_id:#x} to stay alive via inherited FD child helper"
    );

    // Wait for child helper's 2-second TTL to expire and confirm automatic cleanup.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut disappeared = false;
    while Instant::now() < deadline {
        let snap = backend.poll_clients().expect("poll after FD TTL");
        if snap.clients.iter().all(|c| c.client_id != client_id) {
            disappeared = true;
            break;
        }
        thread::sleep(Duration::from_millis(150));
    }
    assert!(
        disappeared,
        "inherited-FD client slot {client_id:#x} must close automatically after TTL"
    );
}
