//! Case-insensitive application selector (`-a`), conflict resolution, fuzzy suggestions,
//! and native Wayland process hints.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use display_inspector_core::{
    format_client_id, AppResourceSummary, ClientListSnapshot, ContainerKind,
};

/// Filter criteria used to locate a single display server client.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppMatchQuery {
    pub name: Option<String>,
    pub pid: Option<u32>,
    pub client_id: Option<u32>,
}

/// Candidate process found in `/proc` that looks like a native Wayland client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandProcessHint {
    pub pid: u32,
    pub name: String,
}

/// Result of matching [`AppMatchQuery`] against a [`ClientListSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppMatchOutcome {
    /// Exactly one client matched (index into `snapshot.clients`).
    Single(usize),
    /// Two or more clients matched (indices into `snapshot.clients`, sorted by leak/objects/client_id).
    Conflict(Vec<usize>),
    /// Zero clients matched; includes similar X11 names and possible native Wayland processes.
    NotFound {
        suggestions: Vec<String>,
        wayland_active: bool,
        wayland_processes: Vec<WaylandProcessHint>,
    },
}

/// Extracts candidate searchable strings for a client from summary + detailed metadata.
#[derive(Debug, Clone)]
struct ClientSearchFields {
    exact_names: Vec<String>,
    window_titles: Vec<String>,
    is_self: bool,
}

fn collect_client_fields(
    summary: &AppResourceSummary,
    snapshot: &ClientListSnapshot,
) -> ClientSearchFields {
    let mut exact_names = vec![summary.app_name.to_lowercase()];
    let mut window_titles = Vec::new();

    if let Some(detail) = snapshot.details_by_client.get(&summary.client_id) {
        if let Some(exe) = &detail.exe_path {
            if let Some(file_name) = exe.file_name().and_then(|n| n.to_str()) {
                let lower = file_name.to_lowercase();
                if !lower.is_empty() && !exact_names.contains(&lower) {
                    exact_names.push(lower);
                }
            }
        }
        for win in &detail.windows {
            if let Some((instance, class)) = &win.wm_class {
                let inst_l = instance.trim().to_lowercase();
                let cls_l = class.trim().to_lowercase();
                if !inst_l.is_empty() && !exact_names.contains(&inst_l) {
                    exact_names.push(inst_l);
                }
                if !cls_l.is_empty() && !exact_names.contains(&cls_l) {
                    exact_names.push(cls_l);
                }
            }
            if let Some(title) = &win.title {
                let title_l = title.trim().to_lowercase();
                if !title_l.is_empty() {
                    window_titles.push(title_l);
                }
            }
        }
    }

    ClientSearchFields {
        exact_names,
        window_titles,
        is_self: summary.is_self,
    }
}

/// Returns `true` when the user explicitly asked for `display-inspector` or `demo-leak`.
fn query_explicitly_targets_self(query_lower: &str) -> bool {
    query_lower.contains("display-inspector") || query_lower.contains("demo-leak")
}

/// Matches a client list snapshot against `query` using 2-tier priority:
/// 1. Exact match on `app_name`, `WM_CLASS` (instance/class), or executable basename.
/// 2. Substring match on those fields or any window title (Unicode case-folding).
///
/// `[self]` is excluded from false conflicts unless the user explicitly queries
/// `display-inspector`/`demo-leak` or supplies its exact `--pid` / `--id`.
#[must_use]
pub fn match_app_in_snapshot(
    snapshot: &ClientListSnapshot,
    query: &AppMatchQuery,
) -> AppMatchOutcome {
    let wayland_active = is_wayland_session_active(snapshot);
    let q_name = query
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    // First filter by explicit PID / Client ID if supplied.
    let eligible: Vec<usize> = snapshot
        .clients
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            if let Some(pid) = query.pid {
                if c.pid != Some(pid) {
                    return false;
                }
            }
            if let Some(cid) = query.client_id {
                if c.client_id != cid {
                    return false;
                }
            }
            true
        })
        .map(|(idx, _)| idx)
        .collect();

    let Some(needle) = q_name else {
        return finalize_indices(snapshot, eligible, None, wayland_active);
    };

    let allow_self =
        query_explicitly_targets_self(&needle) || query.pid.is_some() || query.client_id.is_some();

    let mut exact_matches = Vec::new();
    let mut substr_matches = Vec::new();

    for idx in eligible {
        let client = &snapshot.clients[idx];
        let fields = collect_client_fields(client, snapshot);
        if fields.is_self && !allow_self {
            continue;
        }
        if fields.exact_names.iter().any(|n| n == &needle) {
            exact_matches.push(idx);
        } else if fields.exact_names.iter().any(|n| n.contains(&needle))
            || fields.window_titles.iter().any(|t| t.contains(&needle))
        {
            substr_matches.push(idx);
        }
    }

    let chosen = if !exact_matches.is_empty() {
        exact_matches
    } else {
        substr_matches
    };

    finalize_indices(snapshot, chosen, Some(&needle), wayland_active)
}

fn finalize_indices(
    snapshot: &ClientListSnapshot,
    mut indices: Vec<usize>,
    needle: Option<&str>,
    wayland_active: bool,
) -> AppMatchOutcome {
    indices.sort_by(|&a, &b| {
        let ca = &snapshot.clients[a];
        let cb = &snapshot.clients[b];
        cb.leak_status
            .cmp(&ca.leak_status)
            .then_with(|| cb.total_objects.cmp(&ca.total_objects))
            .then_with(|| ca.client_id.cmp(&cb.client_id))
    });

    match indices.len() {
        1 => AppMatchOutcome::Single(indices[0]),
        0 => {
            let suggestions = needle
                .map(|n| suggest_similar_clients(&snapshot.clients, n, 5))
                .unwrap_or_default();
            let wayland_processes = if wayland_active {
                needle
                    .map(|n| find_matching_proc_names_not_in_x11(n, snapshot))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            AppMatchOutcome::NotFound {
                suggestions,
                wayland_active,
                wayland_processes,
            }
        }
        _ => AppMatchOutcome::Conflict(indices),
    }
}

/// Checks whether the environment/server indicates an active Wayland session.
#[must_use]
pub fn is_wayland_session_active(snapshot: &ClientListSnapshot) -> bool {
    if snapshot
        .server
        .wayland_display
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return true;
    }
    if snapshot
        .server
        .xdg_session_type
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("wayland"))
    {
        return true;
    }
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
}

/// Scans `/proc` for running processes whose `comm` matches `needle` case-insensitively
/// and whose PID is NOT currently registered as an X11 client.
#[must_use]
pub fn find_matching_proc_names_not_in_x11(
    needle: &str,
    snapshot: &ClientListSnapshot,
) -> Vec<WaylandProcessHint> {
    let x11_pids: BTreeSet<u32> = snapshot.clients.iter().filter_map(|c| c.pid).collect();
    find_matching_proc_names_in_dir(Path::new("/proc"), needle, &x11_pids, 5)
}

/// Pure testable helper scanning a `/proc`-like directory for matching non-X11 PIDs.
#[must_use]
pub fn find_matching_proc_names_in_dir(
    proc_root: &Path,
    needle: &str,
    exclude_pids: &BTreeSet<u32>,
    max_results: usize,
) -> Vec<WaylandProcessHint> {
    let q = needle.trim().to_lowercase();
    if q.is_empty() || max_results == 0 {
        return Vec::new();
    }

    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };

    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = file_name.parse::<u32>() else {
            continue;
        };
        if exclude_pids.contains(&pid) {
            continue;
        }
        let comm_path = entry.path().join("comm");
        let Ok(comm_raw) = fs::read_to_string(comm_path) else {
            continue;
        };
        let comm = comm_raw.trim();
        if comm.is_empty() {
            continue;
        }
        if comm.to_lowercase().contains(&q) {
            matches.push(WaylandProcessHint {
                pid,
                name: comm.to_owned(),
            });
            if matches.len() >= max_results {
                break;
            }
        }
    }
    matches.sort_by_key(|m| m.pid);
    matches
}

/// Returns up to `limit` similar client names using substring + Levenshtein distance.
#[must_use]
pub fn suggest_similar_clients(
    clients: &[AppResourceSummary],
    needle: &str,
    limit: usize,
) -> Vec<String> {
    let q = needle.trim().to_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut seen = BTreeSet::new();
    let mut scored: Vec<(usize, String)> = Vec::new();

    for c in clients {
        if c.is_self {
            continue;
        }
        let key = c.app_name.to_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        let dist = if key.contains(&q) || q.contains(&key) {
            0
        } else {
            levenshtein(&key, &q)
        };
        let threshold = (q.chars().count().max(key.chars().count()) / 2).max(2);
        if dist <= threshold {
            scored.push((dist, c.app_name.clone()));
        }
    }

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, name)| name)
        .collect()
}

/// Unicode-aware Levenshtein edit distance.
#[must_use]
pub fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];

    for (i, ac) in a.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b_chars.len()]
}

/// Returns the first non-empty window title for a client, if any.
#[must_use]
pub fn primary_window_title(snapshot: &ClientListSnapshot, client_id: u32) -> Option<String> {
    snapshot
        .details_by_client
        .get(&client_id)?
        .windows
        .iter()
        .filter_map(|w| w.title.as_deref())
        .map(str::trim)
        .find(|t| !t.is_empty())
        .map(str::to_owned)
}

/// Formats a client's display name including `[self]` and container badge.
#[must_use]
pub fn format_client_badge_name(client: &AppResourceSummary) -> String {
    let mut out = client.app_name.clone();
    if client.is_self {
        out.push_str(" [self]");
    }
    if client.container != ContainerKind::Native {
        if let Some(badge) = client.container.badge() {
            out.push_str(" [");
            out.push_str(badge);
            out.push(']');
        }
    }
    out.push(' ');
    out.push_str(client.protocol.badge());
    out
}

/// Builds a copy-pasteable disambiguation command for a candidate client.
#[must_use]
pub fn disambiguation_command(app_query: &str, client: &AppResourceSummary) -> String {
    if let Some(pid) = client.pid {
        format!("display-inspector -a {app_query} --pid {pid}")
    } else {
        format!(
            "display-inspector -a {app_query} --id {}",
            format_client_id(client.client_id)
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use display_inspector_core::{
        AppDetailedSnapshot, DisplayServerInfo, DisplayServerKind, ExtensionCapabilities,
        LeakStatus, PidSource, ProcessStatus, WindowInfo,
    };

    use super::*;

    fn make_server(wayland_display: Option<&str>) -> DisplayServerInfo {
        DisplayServerInfo {
            kind: DisplayServerKind::XWayland,
            display: Some(":0".to_owned()),
            wayland_display: wayland_display.map(str::to_owned),
            xdg_session_type: wayland_display.map(|_| "wayland".to_owned()),
            xdg_current_desktop: Some("GNOME".to_owned()),
            xwayland_on_demand_idle: false,
            vendor: "TestX".to_owned(),
            release_number: 12_000_000,
            protocol_version: (11, 0),
            resource_id_base: 0x0200_0000,
            resource_id_mask: 0x001f_ffff,
            extensions: ExtensionCapabilities::default(),
            monitor_summary: None,
            timestamp: "2026-12-26 12:00:00".to_owned(),
            poll_duration_ms: 1,
            warnings: Vec::new(),
        }
    }

    fn make_client(
        name: &str,
        client_id: u32,
        pid: Option<u32>,
        is_self: bool,
        title: Option<&str>,
        wm_class: Option<(&str, &str)>,
    ) -> (AppResourceSummary, AppDetailedSnapshot) {
        let summary = AppResourceSummary {
            app_name: name.to_owned(),
            is_self,
            container: ContainerKind::Native,
            protocol: display_inspector_core::ClientProtocol::X11,
            client_id,
            client_mask: 0x001f_ffff,
            pid,
            process_identity: None,
            process_status: ProcessStatus::Running,
            total_objects: 10,
            pixmap_bytes: 1024,
            other_resource_bytes: 0,
            total_estimated_bytes: 1024,
            leak_status: LeakStatus::Ok,
            leak_reason: None,
        };
        let detail = AppDetailedSnapshot {
            summary: summary.clone(),
            timestamp: "2026-12-26 12:00:00".to_owned(),
            ppid: Some(1),
            uid: Some(1000),
            user_name: Some("user".to_owned()),
            exe_path: Some(PathBuf::from(format!("/usr/bin/{name}"))),
            cmdline: None,
            proc_state_char: Some('S'),
            vm_rss_bytes: None,
            windows: if title.is_some() || wm_class.is_some() {
                vec![WindowInfo {
                    xid: client_id + 1,
                    title: title.map(str::to_owned),
                    wm_class: wm_class.map(|(a, b)| (a.to_owned(), b.to_owned())),
                    wm_pid: pid,
                    wm_client_machine: None,
                }]
            } else {
                Vec::new()
            },
            resources: Vec::new(),
            leak_explanations: Vec::new(),
            pid_source: PidSource::XResLocalClientPid,
            open_x11_sockets: Vec::new(),
            debug_notes: Vec::new(),
            trace_summary: None,
            gpu_metrics: None,
        };
        (summary, detail)
    }

    fn build_snapshot(
        wayland_display: Option<&str>,
        items: Vec<(AppResourceSummary, AppDetailedSnapshot)>,
    ) -> ClientListSnapshot {
        let mut clients = Vec::new();
        let mut details = BTreeMap::new();
        for (s, d) in items {
            details.insert(s.client_id, d);
            clients.push(s);
        }
        ClientListSnapshot {
            server: make_server(wayland_display),
            clients,
            details_by_client: details,
        }
    }

    #[test]
    fn exact_match_wins_over_substring_and_excludes_self() {
        let snap = build_snapshot(
            None,
            vec![
                make_client(
                    "display-inspector",
                    0x0100_0000,
                    Some(10),
                    true,
                    Some("app inspector"),
                    None,
                ),
                make_client("app", 0x0200_0000, Some(20), false, Some("Main"), None),
                make_client(
                    "app-helper",
                    0x0300_0000,
                    Some(30),
                    false,
                    Some("Helper"),
                    None,
                ),
            ],
        );

        let q = AppMatchQuery {
            name: Some("APP".to_owned()),
            ..AppMatchQuery::default()
        };
        assert_eq!(match_app_in_snapshot(&snap, &q), AppMatchOutcome::Single(1));
    }

    #[test]
    fn substring_matches_cyrillic_window_title_case_insensitively() {
        let snap = build_snapshot(
            None,
            vec![make_client(
                "myoffice",
                0x0200_0000,
                Some(200),
                false,
                Some("МойОфис Текст — Отчёт.docx"),
                Some(("soffice", "Soffice")),
            )],
        );

        let q = AppMatchQuery {
            name: Some("мойофис текст".to_owned()),
            ..AppMatchQuery::default()
        };
        assert_eq!(match_app_in_snapshot(&snap, &q), AppMatchOutcome::Single(0));
    }

    #[test]
    fn multiple_matches_return_conflict_and_pid_disambiguates() {
        let snap = build_snapshot(
            None,
            vec![
                make_client(
                    "firefox",
                    0x0200_0000,
                    Some(100),
                    false,
                    Some("Tab A"),
                    None,
                ),
                make_client(
                    "firefox",
                    0x0300_0000,
                    Some(200),
                    false,
                    Some("Tab B"),
                    None,
                ),
            ],
        );

        let q = AppMatchQuery {
            name: Some("firefox".to_owned()),
            ..AppMatchQuery::default()
        };
        assert_eq!(
            match_app_in_snapshot(&snap, &q),
            AppMatchOutcome::Conflict(vec![0, 1])
        );

        let q_pid = AppMatchQuery {
            name: Some("firefox".to_owned()),
            pid: Some(200),
            client_id: None,
        };
        assert_eq!(
            match_app_in_snapshot(&snap, &q_pid),
            AppMatchOutcome::Single(1)
        );
    }

    #[test]
    fn not_found_provides_fuzzy_suggestions_and_wayland_hint() {
        let snap = build_snapshot(
            Some("wayland-0"),
            vec![make_client(
                "firefox",
                0x0200_0000,
                Some(100),
                false,
                None,
                None,
            )],
        );

        let q = AppMatchQuery {
            name: Some("firefx".to_owned()),
            ..AppMatchQuery::default()
        };
        match match_app_in_snapshot(&snap, &q) {
            AppMatchOutcome::NotFound {
                suggestions,
                wayland_active,
                ..
            } => {
                assert!(wayland_active);
                assert!(suggestions.iter().any(|s| s == "firefox"));
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn proc_scanner_finds_non_x11_process_hint() {
        let dir = std::env::temp_dir().join(format!("di-proc-hint-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("111")).unwrap();
        fs::write(dir.join("111/comm"), "kitty\n").unwrap();
        fs::create_dir_all(dir.join("222")).unwrap();
        fs::write(dir.join("222/comm"), "kitty\n").unwrap();

        let mut exclude = BTreeSet::new();
        exclude.insert(111);

        let hits = find_matching_proc_names_in_dir(&dir, "KIT", &exclude, 5);
        assert_eq!(
            hits,
            vec![WaylandProcessHint {
                pid: 222,
                name: "kitty".to_owned(),
            }]
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
