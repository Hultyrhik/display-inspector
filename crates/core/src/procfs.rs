//! Safe Linux `/proc` process inspection, PID-reuse protection, container detection,
//! and human-readable application name resolution (ADR-005, ADR-008).
//!
//! All parsers handle malformed inputs, empty `cmdline` (zombies), spaces/parentheses
//! inside `/proc/<pid>/stat` `comm`, and `EACCES`/`ENOENT` (PARSEC, `hidepid=2`)
//! without panics or `unsafe` code.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::model::{ContainerKind, ProcessIdentity, ProcessStatus, WindowInfo};
use crate::system_info::redact_sensitive_cmdline;

/// Parsed fields extracted safely from `/proc/<pid>/stat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStatInfo {
    pub pid: u32,
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    /// Process start time in clock ticks since boot (field 22 of `/proc/<pid>/stat`).
    pub starttime_ticks: u64,
}

/// Parsed fields from `/proc/<pid>/status`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcStatusInfo {
    pub uid: Option<u32>,
    pub vm_rss_bytes: Option<u64>,
    pub has_vm_size: bool,
    pub is_kthread_flag: Option<bool>,
}

/// Complete best-effort metadata gathered for a single local process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessDetails {
    pub identity: ProcessIdentity,
    pub stat: ProcStatInfo,
    pub status: ProcessStatus,
    pub uid: Option<u32>,
    pub user_name: Option<String>,
    pub vm_rss_bytes: Option<u64>,
    pub exe_path: Option<PathBuf>,
    pub cmdline_args: Vec<String>,
    pub redacted_cmdline: Option<String>,
    pub container: ContainerKind,
    pub is_kernel_thread: bool,
    pub open_x11_sockets: Vec<String>,
}

/// Outcome of probing `/proc/<pid>` for an existing process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessProbeResult {
    Alive(Box<ProcessDetails>),
    Exited,
    Restricted,
}

/// Result of verifying whether a previously recorded [`ProcessIdentity`] is still the exact same process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessIdentityCheck {
    AliveSameProcess(ProcStatInfo),
    Exited,
    PidReused { new_starttime_ticks: u64 },
    Restricted,
}

/// Parses `/proc/<pid>/stat` strictly using first `'('` and last `')'` (`rfind(')')`).
///
/// Linux allows spaces and nested parentheses inside `comm` (e.g. `(Web Content (1))`),
/// so naive whitespace splitting corrupts `state`, `ppid`, and `starttime_ticks`.
#[must_use]
pub fn parse_proc_stat(content: &str) -> Option<ProcStatInfo> {
    let trimmed = content.trim();
    let open_paren = trimmed.find('(')?;
    let close_paren = trimmed.rfind(')')?;
    if close_paren <= open_paren {
        return None;
    }

    let pid_str = trimmed.get(..open_paren)?.trim();
    let pid = pid_str.parse::<u32>().ok()?;
    let comm = trimmed.get(open_paren + 1..close_paren)?.to_owned();

    let after = trimmed.get(close_paren + 1..)?.trim_start();
    let mut fields = after.split_whitespace();

    // Field 3 (index 0 after `)`): process state char (R, S, D, Z, T, t, X, I, ...).
    let state = fields.next()?.chars().next()?;
    // Field 4 (index 1 after `)`): ppid.
    let ppid = fields.next()?.parse::<u32>().ok()?;
    // Field 22 (index 19 after `)`): starttime_ticks.
    // We already consumed indices 0 and 1, so skip 17 more to land on index 19.
    let starttime_ticks = fields.nth(17)?.parse::<u64>().ok()?;

    Some(ProcStatInfo {
        pid,
        comm,
        state,
        ppid,
        starttime_ticks,
    })
}

/// Parses `/proc/<pid>/cmdline` bytes separated by NUL (`\0`).
///
/// Returns `None` for empty buffers (typical for zombies and kernel threads).
#[must_use]
pub fn parse_proc_cmdline(raw: &[u8]) -> Option<Vec<String>> {
    if raw.is_empty() {
        return None;
    }
    let args: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    if args.is_empty() {
        None
    } else {
        Some(args)
    }
}

/// Parses `Uid:`, `VmRSS:`, `VmSize:`, and `Kthread:` from `/proc/<pid>/status`.
#[must_use]
pub fn parse_proc_status(content: &str) -> ProcStatusInfo {
    let mut info = ProcStatusInfo::default();
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            info.uid = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u32>().ok());
        } else if let Some(rest) = line.strip_prefix("VmRSS:") {
            info.vm_rss_bytes = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .map(|kib| kib.saturating_mul(1024));
        } else if line.starts_with("VmSize:") {
            info.has_vm_size = true;
        } else if let Some(rest) = line.strip_prefix("Kthread:") {
            info.is_kthread_flag = rest.trim().parse::<u8>().ok().map(|v| v != 0);
        }
    }
    info
}

/// Maps a Linux `/proc/<pid>/stat` state character to [`ProcessStatus`].
#[must_use]
pub const fn map_proc_state(state: char) -> ProcessStatus {
    match state {
        'R' => ProcessStatus::Running,
        'S' | 'I' => ProcessStatus::Sleeping,
        'T' | 't' => ProcessStatus::Stopped,
        'Z' => ProcessStatus::Zombie,
        'D' => ProcessStatus::UninterruptibleDiskGpu,
        'X' | 'x' => ProcessStatus::ExitedOrphaned,
        _ => ProcessStatus::Sleeping,
    }
}

/// Determines whether a process looks like a Linux kernel thread (e.g. `kthreadd` PID 2).
///
/// Crucial for rejecting container-namespaced `_NET_WM_PID = 2` false positives (ADR-005).
#[must_use]
pub fn is_kernel_thread(
    stat: &ProcStatInfo,
    status: Option<&ProcStatusInfo>,
    cmdline_empty: bool,
    exe_missing: bool,
) -> bool {
    if stat.pid == 2 || stat.ppid == 2 {
        return true;
    }
    if let Some(st) = status {
        if st.is_kthread_flag == Some(true) {
            return true;
        }
        if !st.has_vm_size && stat.state != 'Z' && cmdline_empty {
            return true;
        }
    }
    stat.state != 'Z' && cmdline_empty && exe_missing && stat.ppid == 0
}

/// Detects Snap, Flatpak, or generic container runtimes from cgroup/exe/cmdline hints.
#[must_use]
pub fn detect_container(
    cgroup_content: Option<&str>,
    exe_path: Option<&Path>,
    cmdline: &[String],
) -> ContainerKind {
    let exe_str = exe_path.map(|p| p.to_string_lossy()).unwrap_or_default();
    let cgroup = cgroup_content.unwrap_or_default();

    if cgroup.contains("app-flatpak-")
        || cgroup.contains("flatpak")
        || exe_str.contains("/app/")
        || cmdline
            .iter()
            .any(|arg| arg.contains("flatpak") || arg == "bwrap")
    {
        return ContainerKind::Flatpak;
    }

    if cgroup.contains("snap.")
        || exe_str.starts_with("/snap/")
        || cmdline.iter().any(|arg| arg.starts_with("/snap/"))
    {
        return ContainerKind::Snap;
    }

    if cgroup.contains("docker")
        || cgroup.contains("containerd")
        || cgroup.contains("kubepods")
        || cgroup.contains("podman")
        || cgroup.contains("/lxc/")
        || cgroup.contains("libpod-")
    {
        return ContainerKind::Container;
    }

    ContainerKind::Native
}

const GENERIC_WRAPPERS: &[&str] = &[
    "bwrap",
    "flatpak",
    "snap",
    "env",
    "sh",
    "bash",
    "dash",
    "zsh",
    "python",
    "python2",
    "python3",
    "perl",
    "ruby",
    "node",
    "nodejs",
    "electron",
    "java",
    "javaw",
    "mono",
    "dotnet",
    "wine",
    "wine-preloader",
    "wine64-preloader",
];

fn is_generic_wrapper(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    GENERIC_WRAPPERS.iter().any(|&w| lower == w)
        || lower.starts_with("python3.")
        || lower.starts_with("python2.")
}

fn extract_snap_app_name(exe_path: Option<&Path>, cmdline: &[String]) -> Option<String> {
    let candidates = exe_path
        .map(|p| p.to_string_lossy().into_owned())
        .into_iter()
        .chain(cmdline.iter().cloned());

    for path in candidates {
        if let Some(rest) = path.strip_prefix("/snap/") {
            if let Some(pkg) = rest.split('/').next() {
                if !pkg.is_empty() && pkg != "bin" && pkg != "core" {
                    return Some(pkg.to_owned());
                }
            }
        }
    }
    None
}

fn extract_script_or_jar_name(cmdline: &[String]) -> Option<String> {
    let mut skip_next = false;
    for arg in cmdline.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "-m" || arg == "-c" || arg == "-e" || arg == "-cp" || arg == "-classpath" {
            if arg == "-m" {
                // Next argument is the Python module name; keep it on the next iteration.
                continue;
            }
            skip_next = true;
            continue;
        }
        if arg == "-jar" {
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        let candidate = Path::new(arg)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(arg.as_str())
            .trim();
        if !candidate.is_empty() && !is_generic_wrapper(candidate) {
            return Some(candidate.to_owned());
        }
    }
    None
}

/// Resolves a human-readable application name, avoiding opaque wrapper names like `bwrap` or `python3`.
#[must_use]
pub fn resolve_app_name(
    windows: &[WindowInfo],
    comm: Option<&str>,
    exe_path: Option<&Path>,
    cmdline: &[String],
    client_id: u32,
    is_server_slot: bool,
) -> String {
    let wm_class_name = windows.iter().find_map(|w| {
        w.wm_class.as_ref().and_then(|(instance, class)| {
            if !class.trim().is_empty() {
                Some(class.trim().to_owned())
            } else if !instance.trim().is_empty() {
                Some(instance.trim().to_owned())
            } else {
                None
            }
        })
    });

    let exe_basename = exe_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let comm_trimmed = comm.map(str::trim).filter(|s| !s.is_empty());

    // Prefer non-wrapper binary name or comm; if it's a wrapper (python3/java/bwrap/electron),
    // promote WM_CLASS, Snap package name, or script/jar name first.
    let raw_proc_name = exe_basename.or(comm_trimmed);
    if let Some(proc_name) = raw_proc_name {
        if is_generic_wrapper(proc_name) {
            if let Some(cls) = wm_class_name {
                return cls;
            }
            if let Some(snap_name) = extract_snap_app_name(exe_path, cmdline) {
                return snap_name;
            }
            if let Some(script) = extract_script_or_jar_name(cmdline) {
                return script;
            }
        }
        if let Some(snap_name) = extract_snap_app_name(exe_path, cmdline) {
            if proc_name == "snap" || proc_name == "sh" || proc_name == "bash" {
                return snap_name;
            }
        }
        return proc_name.to_owned();
    }

    if let Some(cls) = wm_class_name {
        return cls;
    }

    if let Some(title) = windows
        .iter()
        .find_map(|w| w.title.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    {
        return title.to_owned();
    }

    if is_server_slot {
        return "X Server".to_owned();
    }

    format!("client-0x{client_id:08x}")
}

/// Checks whether a previously observed `(pid, starttime_ticks)` identity is still the exact same process.
#[must_use]
pub fn verify_process_identity(identity: ProcessIdentity) -> ProcessIdentityCheck {
    let stat_path = PathBuf::from(format!("/proc/{}/stat", identity.pid));
    match fs::read_to_string(&stat_path) {
        Ok(content) => match parse_proc_stat(&content) {
            Some(stat) if stat.starttime_ticks == identity.starttime_ticks => {
                ProcessIdentityCheck::AliveSameProcess(stat)
            }
            Some(stat) => ProcessIdentityCheck::PidReused {
                new_starttime_ticks: stat.starttime_ticks,
            },
            None => ProcessIdentityCheck::Exited,
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => ProcessIdentityCheck::Exited,
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            ProcessIdentityCheck::Restricted
        }
        Err(_) => ProcessIdentityCheck::Exited,
    }
}

/// Pure helper verifying an identity against an already-read `/proc/<pid>/stat` payload.
#[must_use]
pub fn verify_process_identity_from_stat(
    identity: ProcessIdentity,
    stat_content: Option<&str>,
) -> ProcessIdentityCheck {
    let Some(content) = stat_content else {
        return ProcessIdentityCheck::Exited;
    };
    match parse_proc_stat(content) {
        Some(stat) if stat.starttime_ticks == identity.starttime_ticks => {
            ProcessIdentityCheck::AliveSameProcess(stat)
        }
        Some(stat) => ProcessIdentityCheck::PidReused {
            new_starttime_ticks: stat.starttime_ticks,
        },
        None => ProcessIdentityCheck::Exited,
    }
}

/// Reads process details for `pid` from `/proc/<pid>`, gracefully handling `ENOENT`/`EACCES`.
#[must_use]
pub fn probe_process(pid: u32, unix_socket_map: &HashMap<u64, String>) -> ProcessProbeResult {
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    let stat_content = match fs::read_to_string(proc_dir.join("stat")) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return ProcessProbeResult::Exited,
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            return ProcessProbeResult::Restricted;
        }
        Err(_) => return ProcessProbeResult::Exited,
    };

    let Some(stat) = parse_proc_stat(&stat_content) else {
        return ProcessProbeResult::Exited;
    };

    let status_info = fs::read_to_string(proc_dir.join("status"))
        .ok()
        .map(|s| parse_proc_status(&s));

    let cmdline_raw = fs::read(proc_dir.join("cmdline")).ok();
    let cmdline_args = cmdline_raw
        .as_deref()
        .and_then(parse_proc_cmdline)
        .unwrap_or_default();
    let cmdline_empty = cmdline_args.is_empty();
    let redacted_cmdline = if cmdline_args.is_empty() {
        None
    } else {
        Some(redact_sensitive_cmdline(&cmdline_args.join(" ")))
    };

    let exe_path = fs::read_link(proc_dir.join("exe")).ok();
    let exe_missing = exe_path.is_none();

    let cgroup_content = fs::read_to_string(proc_dir.join("cgroup")).ok();
    let container = detect_container(
        cgroup_content.as_deref(),
        exe_path.as_deref(),
        &cmdline_args,
    );

    let kthread = is_kernel_thread(&stat, status_info.as_ref(), cmdline_empty, exe_missing);
    let uid = status_info.as_ref().and_then(|s| s.uid);
    let user_name = uid.and_then(resolve_username_for_uid);
    let vm_rss_bytes = status_info.as_ref().and_then(|s| s.vm_rss_bytes);
    let open_x11_sockets = read_open_x11_sockets(pid, unix_socket_map);

    let identity = ProcessIdentity {
        pid: stat.pid,
        starttime_ticks: stat.starttime_ticks,
    };
    let status = map_proc_state(stat.state);

    ProcessProbeResult::Alive(Box::new(ProcessDetails {
        identity,
        stat,
        status,
        uid,
        user_name,
        vm_rss_bytes,
        exe_path,
        cmdline_args,
        redacted_cmdline,
        container,
        is_kernel_thread: kthread,
        open_x11_sockets,
    }))
}

/// Parses `/proc/net/unix` into a map of `socket_inode -> path` for X11/Wayland sockets.
#[must_use]
pub fn load_display_unix_socket_inodes() -> HashMap<u64, String> {
    let Ok(content) = fs::read_to_string("/proc/net/unix") else {
        return HashMap::new();
    };
    parse_proc_net_unix_display_sockets(&content)
}

/// Pure parser for `/proc/net/unix` extracting socket inodes pointing to X11 or Wayland sockets.
#[must_use]
pub fn parse_proc_net_unix_display_sockets(content: &str) -> HashMap<u64, String> {
    let mut map = HashMap::new();
    for line in content.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 8 {
            continue;
        }
        let Ok(inode) = parts[6].parse::<u64>() else {
            continue;
        };
        let path = parts[7];
        if path.contains("X11-unix") || path.contains("wayland-") {
            map.insert(inode, path.to_owned());
        }
    }
    map
}

fn read_open_x11_sockets(pid: u32, unix_socket_map: &HashMap<u64, String>) -> Vec<String> {
    if unix_socket_map.is_empty() {
        return Vec::new();
    }
    let fd_dir = PathBuf::from(format!("/proc/{pid}/fd"));
    let Ok(entries) = fs::read_dir(&fd_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten().take(512) {
        let Ok(target) = fs::read_link(entry.path()) else {
            continue;
        };
        let target_str = target.to_string_lossy();
        if let Some(inode_str) = target_str
            .strip_prefix("socket:[")
            .and_then(|s| s.strip_suffix(']'))
        {
            if let Ok(inode) = inode_str.parse::<u64>() {
                if let Some(path) = unix_socket_map.get(&inode) {
                    if !found.contains(path) {
                        found.push(path.clone());
                    }
                }
            }
        }
    }
    found.sort();
    found
}

fn resolve_username_for_uid(uid: u32) -> Option<String> {
    let content = fs::read_to_string("/etc/passwd").ok()?;
    for line in content.lines() {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _pw = fields.next()?;
        let uid_str = fields.next()?;
        if uid_str.parse::<u32>().ok() == Some(uid) {
            return Some(name.to_owned());
        }
    }
    None
}

/// Reads the local hostname from `/proc/sys/kernel/hostname` (safe, zero FFI).
#[must_use]
pub fn local_hostname() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_stat_handles_spaces_and_nested_parentheses_in_comm() {
        // Synthetic /proc/<pid>/stat line with spaces and nested parens in comm:
        // pid (comm) state ppid pgrp session tty_nr tpgid flags minflt cminflt majflt cmajflt
        // utime stime cutime cstime priority nice num_threads itrealvalue starttime ...
        let line = "4242 (My (Test) App) S 100 4242 4242 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 4 0 987654321 123456 500";
        let stat = parse_proc_stat(line).unwrap();
        assert_eq!(stat.pid, 4242);
        assert_eq!(stat.comm, "My (Test) App");
        assert_eq!(stat.state, 'S');
        assert_eq!(stat.ppid, 100);
        assert_eq!(stat.starttime_ticks, 987_654_321);
    }

    #[test]
    fn parse_proc_stat_handles_zombie_and_rejects_malformed() {
        let zombie =
            "9001 (Web Content (1)) Z 1 9001 9001 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 555111 0 0";
        let stat = parse_proc_stat(zombie).unwrap();
        assert_eq!(stat.comm, "Web Content (1)");
        assert_eq!(stat.state, 'Z');
        assert_eq!(map_proc_state(stat.state), ProcessStatus::Zombie);
        assert_eq!(stat.starttime_ticks, 555_111);

        assert!(parse_proc_stat("").is_none());
        assert!(parse_proc_stat("1234 missing parens").is_none());
        assert!(parse_proc_stat("1234 (short) S 1").is_none());
    }

    #[test]
    fn parse_proc_cmdline_handles_empty_and_nul_delimited_buffers() {
        assert_eq!(parse_proc_cmdline(b""), None);
        assert_eq!(parse_proc_cmdline(b"\0\0"), None);
        assert_eq!(
            parse_proc_cmdline(b"/usr/bin/python3\0/opt/app/main.py\0--flag\0"),
            Some(vec![
                "/usr/bin/python3".to_owned(),
                "/opt/app/main.py".to_owned(),
                "--flag".to_owned(),
            ])
        );
    }

    #[test]
    fn verify_process_identity_detects_pid_reuse_on_starttime_change() {
        let original = ProcessIdentity {
            pid: 5555,
            starttime_ticks: 100_000,
        };
        let same_stat = "5555 (demo) S 1 5555 5555 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 100000 0 0";
        let reused_stat = "5555 (other) R 1 5555 5555 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 200000 0 0";

        assert!(matches!(
            verify_process_identity_from_stat(original, Some(same_stat)),
            ProcessIdentityCheck::AliveSameProcess(_)
        ));
        assert_eq!(
            verify_process_identity_from_stat(original, Some(reused_stat)),
            ProcessIdentityCheck::PidReused {
                new_starttime_ticks: 200_000
            }
        );
        assert_eq!(
            verify_process_identity_from_stat(original, None),
            ProcessIdentityCheck::Exited
        );
    }

    #[test]
    fn container_detection_identifies_flatpak_snap_and_docker() {
        assert_eq!(
            detect_container(
                Some("0::/user.slice/user-1000.slice/app-flatpak-org.mozilla.firefox-123.scope"),
                None,
                &[],
            ),
            ContainerKind::Flatpak
        );
        assert_eq!(
            detect_container(
                None,
                Some(Path::new("/snap/firefox/456/usr/lib/firefox/firefox")),
                &[],
            ),
            ContainerKind::Snap
        );
        assert_eq!(
            detect_container(Some("0::/docker/abcdef123456"), None, &[]),
            ContainerKind::Container
        );
        assert_eq!(
            detect_container(
                Some("0::/user.slice/user-1000.slice/session-2.scope"),
                Some(Path::new("/usr/bin/xterm")),
                &[],
            ),
            ContainerKind::Native
        );
    }

    #[test]
    fn resolve_app_name_unwraps_python_and_bwrap_to_real_app() {
        let windows = vec![WindowInfo {
            xid: 0x0200_0001,
            title: Some("My Tool".to_owned()),
            wm_class: Some(("mytool".to_owned(), "MyTool".to_owned())),
            wm_pid: Some(100),
            wm_client_machine: None,
        }];
        assert_eq!(
            resolve_app_name(
                &windows,
                Some("bwrap"),
                Some(Path::new("/usr/bin/bwrap")),
                &["bwrap".to_owned()],
                0x0200_0000,
                false,
            ),
            "MyTool"
        );
        assert_eq!(
            resolve_app_name(
                &[],
                Some("python3"),
                Some(Path::new("/usr/bin/python3")),
                &[
                    "/usr/bin/python3".to_owned(),
                    "-u".to_owned(),
                    "/opt/tools/inspector_gui.py".to_owned(),
                ],
                0x0200_0000,
                false,
            ),
            "inspector_gui.py"
        );
    }

    #[test]
    fn kernel_thread_check_catches_kthreadd_pid_2() {
        let stat = ProcStatInfo {
            pid: 2,
            comm: "kthreadd".to_owned(),
            state: 'S',
            ppid: 0,
            starttime_ticks: 1,
        };
        assert!(is_kernel_thread(&stat, None, true, true));
    }

    #[test]
    fn proc_net_unix_parser_extracts_display_sockets() {
        let sample = "\
Num       RefCount Protocol Flags    Type St Inode Path
0000000000000000: 00000002 00000000 00010000 0001 01 12345 @/tmp/.X11-unix/X0
0000000000000000: 00000002 00000000 00010000 0001 01 67890 /run/user/1000/wayland-0
0000000000000000: 00000002 00000000 00010000 0001 01 99999 /run/dbus/system_bus_socket
";
        let map = parse_proc_net_unix_display_sockets(sample);
        assert_eq!(
            map.get(&12345).map(String::as_str),
            Some("@/tmp/.X11-unix/X0")
        );
        assert_eq!(
            map.get(&67890).map(String::as_str),
            Some("/run/user/1000/wayland-0")
        );
        assert!(!map.contains_key(&99999));
    }
}
