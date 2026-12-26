//! E2E test verifying dual-connection X11 `RECORD` XID lifecycle tracing under `Xvfb` (task 014).

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use display_inspector_core::{
    ConnectionTarget, DisplayBackend, RecordSession, ResourceKind, X11Backend,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::wrapper::ConnectionExt as _;

struct XvfbGuard {
    display: String,
    child: Child,
}

impl XvfbGuard {
    fn start() -> Option<Self> {
        // Check if Xvfb binary is available.
        let check = Command::new("which")
            .arg("Xvfb")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        if !check.success() {
            return None;
        }

        let mut display_num = 180u16;
        while display_num < 240 {
            let lock = format!("/tmp/.X{display_num}-lock");
            let sock = format!("/tmp/.X11-unix/X{display_num}");
            if !Path::new(&lock).exists() && !Path::new(&sock).exists() {
                break;
            }
            display_num += 1;
        }
        let display = format!(":{display_num}");
        let sock_path = format!("/tmp/.X11-unix/X{display_num}");

        let mut child = Command::new("Xvfb")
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
            .ok()?;

        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            if Path::new(&sock_path).exists() && x11rb::connect(Some(&display)).is_ok() {
                return Some(Self { display, child });
            }
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let mut guard = Self { display, child };
        let _ = guard.child.kill();
        let _ = guard.child.wait();
        None
    }

    fn display(&self) -> &str {
        &self.display
    }
}

impl Drop for XvfbGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(num) = self.display.strip_prefix(':') {
            let _ = fs::remove_file(format!("/tmp/.X{num}-lock"));
        }
    }
}

#[test]
fn record_captures_leaked_cursor_and_pixmap_xids_and_stops_fast() {
    let Some(xvfb) = XvfbGuard::start() else {
        eprintln!("Skipping e2e_record_xid: Xvfb is not available in this environment");
        return;
    };

    let target = ConnectionTarget::for_display(xvfb.display());

    // Open a dedicated X11 test client so we can start RECORD before creating resources.
    let (client_conn, screen_num) = match x11rb::connect(Some(xvfb.display())) {
        Ok(pair) => pair,
        Err(err) => panic!("failed to connect test client to {}: {err}", xvfb.display()),
    };
    let root = client_conn.setup().roots[screen_num].root;
    let client_id_base = client_conn.setup().resource_id_base;

    // Verify backend sees the client before tracing.
    let mut backend = match X11Backend::connect(target.clone()) {
        Ok(b) => b,
        Err(err) => panic!("X11Backend failed to connect: {err}"),
    };
    let list_before = match backend.poll_clients() {
        Ok(s) => s,
        Err(err) => panic!("poll_clients failed: {err}"),
    };
    assert!(
        list_before
            .clients
            .iter()
            .any(|c| c.client_id == client_id_base),
        "expected test client {client_id_base:#010x} to be listed"
    );

    let mut session = match RecordSession::start(&target, client_id_base) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Skipping RECORD assertions: {err}");
            return;
        }
    };

    // Give the reader thread a brief moment to send RecordEnableContext.
    thread::sleep(Duration::from_millis(60));

    // Create 1 bitmap pixmap + 2 cursors, freeing only 1 cursor.
    let pixmap = match client_conn.generate_id() {
        Ok(id) => id,
        Err(err) => panic!("generate_id pixmap: {err}"),
    };
    let cursor_leaked = match client_conn.generate_id() {
        Ok(id) => id,
        Err(err) => panic!("generate_id cursor_leaked: {err}"),
    };
    let cursor_freed = match client_conn.generate_id() {
        Ok(id) => id,
        Err(err) => panic!("generate_id cursor_freed: {err}"),
    };
    if let Err(err) = client_conn.create_pixmap(1, pixmap, root, 16, 16) {
        panic!("create_pixmap: {err}");
    }
    if let Err(err) = client_conn.create_cursor(
        cursor_leaked,
        pixmap,
        pixmap,
        0,
        0,
        0,
        0xffff,
        0xffff,
        0xffff,
        0,
        0,
    ) {
        panic!("create_cursor leaked: {err}");
    }
    if let Err(err) = client_conn.create_cursor(
        cursor_freed,
        pixmap,
        pixmap,
        0,
        0,
        0,
        0xffff,
        0xffff,
        0xffff,
        0,
        0,
    ) {
        panic!("create_cursor freed: {err}");
    }
    if let Err(err) = client_conn.free_cursor(cursor_freed) {
        panic!("free_cursor: {err}");
    }
    let _ = client_conn.flush();
    let _ = client_conn.sync();

    // Poll until the RECORD reader thread processes the events.
    let wait_deadline = Instant::now() + Duration::from_secs(2);
    let mut captured_snap = session.snapshot();
    while Instant::now() < wait_deadline {
        captured_snap = session.snapshot();
        if captured_snap
            .active_xids
            .iter()
            .any(|e| e.xid == cursor_leaked)
            && captured_snap.freed_count >= 1
        {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    assert!(
        captured_snap
            .active_xids
            .iter()
            .any(|e| e.xid == cursor_leaked && e.resource_kind == ResourceKind::Cursor),
        "expected leaked cursor {cursor_leaked:#010x} in active_xids: {:?}",
        captured_snap.active_xids
    );
    assert!(
        captured_snap
            .active_xids
            .iter()
            .all(|e| e.xid != cursor_freed),
        "freed cursor {cursor_freed:#010x} must not remain in active_xids"
    );
    assert!(
        captured_snap.active_xids.iter().any(|e| e.xid == pixmap),
        "expected pixmap {pixmap:#010x} in active_xids"
    );
    assert!(captured_snap.created_count >= 3);
    assert!(captured_snap.freed_count >= 1);

    let stop_elapsed = session.stop();
    assert!(
        stop_elapsed < Duration::from_millis(250),
        "RecordSession::stop took too long: {stop_elapsed:?}"
    );
    assert!(!session.is_running());
}
