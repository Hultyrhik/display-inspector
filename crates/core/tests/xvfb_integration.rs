//! Integration tests exercising `X11Backend` against a real ephemeral `Xvfb` server
//! (skipped gracefully if `Xvfb` is not installed or socket listeners are blocked by a sandbox).

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use display_inspector_core::{
    ConnectionTarget, DisplayBackend, LeakStatus, PidSource, ProcessStatus, ResourceKind,
    X11Backend,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{CloseDown, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

const HELPER_ENV: &str = "DI_TEST_LEAKER_DISPLAY";

struct XvfbGuard {
    display: String,
    child: Child,
}

impl XvfbGuard {
    fn start() -> Option<Self> {
        let base_display = 120 + (std::process::id() % 80);
        for offset in 0..3 {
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
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
                Err(_) => return None,
            };

            let deadline = Instant::now() + Duration::from_millis(800);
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
                    // Sandbox or environment blocks UNIX socket listener binding; fail fast.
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

/// Child-process helper invoked by `xvfb_pipelined_poll_self_tagging_and_retain_permanent_cursor_leak`
/// so the leaking client has its own OS PID and genuinely exits while leaving `RetainPermanent`
/// cursors behind on `Xvfb`.
#[test]
#[ignore]
fn helper_retain_permanent_leaker() {
    let Ok(display) = std::env::var(HELPER_ENV) else {
        return;
    };
    let (leaker_conn, screen_num) =
        RustConnection::connect(Some(&display)).expect("connect leaker client");
    let root = leaker_conn.setup().roots[screen_num].root;
    let client_base = leaker_conn.setup().resource_id_base;

    leaker_conn
        .set_close_down_mode(CloseDown::RETAIN_PERMANENT)
        .expect("set_close_down_mode");

    let pix = leaker_conn.generate_id().expect("generate pixmap id");
    leaker_conn
        .create_pixmap(1, pix, root, 1, 1)
        .expect("create_pixmap");

    for _ in 0..12 {
        let cid = leaker_conn.generate_id().expect("generate cursor id");
        leaker_conn
            .create_cursor(cid, pix, pix, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0, 0)
            .expect("create_cursor");
    }

    // Sync before exiting so all cursors are materialized on Xvfb.
    leaker_conn
        .get_input_focus()
        .expect("sync request")
        .reply()
        .expect("sync reply");

    println!("LEAKER_CLIENT_ID=0x{client_base:08x}");
}

#[test]
fn xvfb_pipelined_poll_self_tagging_and_retain_permanent_cursor_leak() {
    let Some(xvfb) = XvfbGuard::start() else {
        eprintln!(
            "Xvfb unavailable or UNIX listener restricted in this environment; skipping integration test."
        );
        return;
    };

    let target = ConnectionTarget {
        display: Some(xvfb.display.clone()),
        xauthority: None,
        io_timeout: Duration::from_secs(3),
    };
    let mut backend = X11Backend::connect(target).expect("connect to Xvfb");

    // 1. Initial poll should find our own connection tagged `[self]` and `Ok`.
    let snap1 = backend.poll_clients().expect("initial poll_clients");
    assert!(
        snap1.server.extensions.xres_version.is_some(),
        "Xvfb must report XRes version"
    );
    let self_client = snap1
        .clients
        .iter()
        .find(|c| c.is_self)
        .expect("inspector's own connection must be tagged is_self");
    assert_eq!(self_client.leak_status, LeakStatus::Ok);
    assert_eq!(self_client.pid, Some(std::process::id()));
    let self_detail = snap1
        .details_by_client
        .get(&self_client.client_id)
        .expect("detail for self client");
    if snap1.server.extensions.supports_xres_1_2() {
        assert_eq!(self_detail.pid_source, PidSource::XResLocalClientPid);
    }

    // 2. Run a separate child process that sets RetainPermanent, leaks 12 Cursors, and EXITS.
    let current_exe = std::env::current_exe().expect("locate test binary");
    let output = Command::new(current_exe)
        .args([
            "--exact",
            "helper_retain_permanent_leaker",
            "--ignored",
            "--nocapture",
        ])
        .env(HELPER_ENV, &xvfb.display)
        .output()
        .expect("spawn leaker helper process");
    assert!(
        output.status.success(),
        "leaker helper failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let leaker_client_id = stdout
        .lines()
        .find_map(|line| line.strip_prefix("LEAKER_CLIENT_ID=0x"))
        .and_then(|hex| u32::from_str_radix(hex.trim(), 16).ok())
        .expect("helper must report LEAKER_CLIENT_ID");

    // Give Xvfb a brief moment to finalize client close-down while retaining resources.
    thread::sleep(Duration::from_millis(50));

    // 3. Poll again: the exited child's XID slot must remain in XRes as OrphanedLeak with >= 12 Cursors!
    let snap2 = backend
        .poll_clients()
        .expect("poll_clients after retain leak");
    let leaked = snap2
        .clients
        .iter()
        .find(|c| c.client_id == leaker_client_id)
        .expect("RetainPermanent client slot must still exist in XRes after process exit");

    assert!(!leaked.is_self);
    assert!(
        matches!(
            leaked.process_status,
            ProcessStatus::RetainedNoPid | ProcessStatus::ExitedOrphaned
        ),
        "expected RetainedNoPid or ExitedOrphaned, got {:?}",
        leaked.process_status
    );
    assert_eq!(leaked.leak_status, LeakStatus::OrphanedLeak);
    assert!(
        leaked
            .leak_reason
            .as_deref()
            .unwrap_or_default()
            .contains("Cursor"),
        "expected Cursor in leak reason, got: {:?}",
        leaked.leak_reason
    );

    let detail = backend
        .poll_client_detail(leaker_client_id)
        .expect("poll_client_detail")
        .expect("detail for retained client");
    let cursor_row = detail
        .resources
        .iter()
        .find(|r| r.kind == ResourceKind::Cursor)
        .expect("Cursor row must be present in breakdown");
    assert!(
        cursor_row.count >= 12,
        "expected >= 12 leaked cursors, got {}",
        cursor_row.count
    );
    assert_eq!(detail.summary.leak_status, LeakStatus::OrphanedLeak);
    assert!(backend.atom_cache_len() > 0);
}
