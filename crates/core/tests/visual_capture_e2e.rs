//! End-to-end visual capture tests under ephemeral `Xvfb` (task `028`).
//!
//! Verifies:
//! 1. Capturing real offscreen & post-exit orphaned `RetainPermanent` Pixmaps in 1:1 RGBA.
//! 2. Exact pixel verification against the drawn red/amber warning pattern from `fixtures`.
//! 3. Duplicate-leak visual clustering (`DuplicateVisualCluster`) across identical leaked Pixmaps.
//! 4. Valid PNG encoding via `CapturedImage::to_png()`.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use display_inspector_core::{
    cleanup_retained_client, run_test_app, ConnectionTarget, ElementLeakState, ElementLeakTracker,
    ResourceKind, TestAppConfig, TestAppScenario, VisualCaptureConfig, X11Backend,
};
use x11rb::rust_connection::RustConnection;

fn require_xvfb() -> bool {
    matches!(
        std::env::var("DISPLAY_INSPECTOR_REQUIRE_XVFB").as_deref(),
        Ok("1" | "true" | "TRUE")
    )
}

struct XvfbGuard {
    display: String,
    child: Child,
}

impl XvfbGuard {
    fn start() -> Option<Self> {
        let base_display = 180 + (std::process::id() % 40);
        for offset in 0..4 {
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

            let deadline = Instant::now() + Duration::from_millis(900);
            while Instant::now() < deadline {
                if Path::new(&sock_path).exists() && RustConnection::connect(Some(&display)).is_ok()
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

#[test]
fn xvfb_captures_orphaned_leaked_pixmaps_in_full_size_and_clusters_duplicates() {
    let Some(xvfb) = XvfbGuard::start() else {
        if require_xvfb() {
            panic!("Xvfb is required (DISPLAY_INSPECTOR_REQUIRE_XVFB=1) but failed to start");
        }
        eprintln!("Xvfb unavailable or UNIX listener restricted; skipping visual E2E test.");
        return;
    };

    let display = xvfb.display.clone();

    // Launch leak-orphan-retain in a child process so it has its own OS PID and genuinely exits
    // (avoiding `[self]` suppression on `self_pid`), leaving 4 identical 32x32 warning-stripe
    // Pixmaps + Cursors retained permanently.
    let child_out = Command::new(std::env::current_exe().expect("current test binary"))
        .args([
            "--ignored",
            "--exact",
            "helper_visual_leak_orphan_retain",
            "--nocapture",
        ])
        .env("DI_VISUAL_ORPHAN_DISPLAY", &display)
        .output()
        .expect("spawn helper_visual_leak_orphan_retain");
    assert!(
        child_out.status.success(),
        "helper_visual_leak_orphan_retain failed: {}",
        String::from_utf8_lossy(&child_out.stderr)
    );
    let orphan_client_id: u32 = String::from_utf8_lossy(&child_out.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("ORPHAN_CLIENT_ID="))
        .expect("helper must emit ORPHAN_CLIENT_ID")
        .trim()
        .parse()
        .expect("valid u32 client_id");

    // Give Xvfb a brief moment to finalize client close-down while retaining resources.
    thread::sleep(Duration::from_millis(50));

    let mut backend = X11Backend::connect(ConnectionTarget::for_display(display.clone()))
        .expect("connect X11Backend");
    let mut tracker = ElementLeakTracker::new();
    let visual_cfg = VisualCaptureConfig {
        include_active_cursor: false,
        ..VisualCaptureConfig::default()
    };

    let snap = backend
        .capture_client_visuals(orphan_client_id, &visual_cfg, &mut tracker)
        .expect("capture_client_visuals must succeed")
        .expect("retained client must be present");

    assert!(snap.capture_stats.orphaned_elements > 0);

    let captured_32x32: Vec<_> = snap
        .elements
        .iter()
        .filter(|e| {
            e.resource_kind == ResourceKind::Pixmap
                && e.image
                    .as_ref()
                    .is_some_and(|img| img.width == 32 && img.height == 32)
        })
        .collect();

    assert!(
        captured_32x32.len() >= 4,
        "expected >=4 captured 32x32 orphaned pixmaps, got {}",
        captured_32x32.len()
    );

    // Verify exact pixel at border (0, 0) matches variant 0 warm yellow RGB(255, 230, 80)!
    let sample_img = captured_32x32[0].image.as_ref().expect("captured image");
    assert_eq!(captured_32x32[0].leak_state, ElementLeakState::OrphanedLeak);
    assert_eq!(sample_img.pixel_at(0, 0), Some([255, 230, 80, 255]));

    // Verify duplicate clustering grouped the 4 identical orphaned Pixmaps!
    assert!(
        snap.duplicate_clusters
            .iter()
            .any(|c| c.width == 32 && c.height == 32 && c.element_xids.len() >= 4),
        "expected duplicate cluster of >=4 identical 32x32 leaked pixmaps"
    );

    // Verify 1:1 PNG encoding succeeds cleanly.
    let png = sample_img.to_png().expect("encode captured pixmap to PNG");
    assert_eq!(
        &png[0..8],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    );

    cleanup_retained_client(Some(&display), orphan_client_id).expect("cleanup retained client");
}

#[test]
#[ignore]
fn helper_visual_leak_orphan_retain() {
    let Ok(display) = std::env::var("DI_VISUAL_ORPHAN_DISPLAY") else {
        return;
    };
    let mut cfg = TestAppConfig::for_scenario(TestAppScenario::LeakOrphanRetain);
    cfg.display = Some(display);
    cfg.count = 6;
    cfg.pixmap_width = 32;
    cfg.pixmap_height = 32;
    let summary = run_test_app(&cfg).expect("leak-orphan-retain must succeed");
    assert!(summary.retained_after_exit);
    println!("ORPHAN_CLIENT_ID={}", summary.client_id);
}
