//! Multi-display auto-discovery, smart `XAUTHORITY` resolution, and secret-safe `.Xauthority` parsing.
//!
//! Designed for Astra Linux 1.7/1.8 (Fly / terminal sessions), Ubuntu 24.04/26.04
//! (GNOME Wayland `.mutter-Xwaylandauth.*`, KDE `xauth_*`), `xrdp`, `Xvnc`, `Xvfb`,
//! and SSH-forwarded sessions.
//!
//! Security guarantee: raw `MIT-MAGIC-COOKIE-1` bytes are **never** formatted via
//! `Debug` or `Display` and are **never** emitted into logs, CLI output, or GUI labels.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use x11rb_protocol::xauth::Family;

/// Maximum bytes allowed in a single binary `.Xauthority` field (GAP-02 hardening).
pub const MAX_XAUTH_FIELD_BYTES: usize = 4096;

/// Wrapper preventing raw cookie bytes from ever leaking into `Debug` logs or panics.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretCookie(Vec<u8>);

impl SecretCookie {
    /// Wraps raw cookie bytes.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Consumes the wrapper and returns the inner cookie bytes for X11 handshake only.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    /// Returns the cookie byte length without exposing contents.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` when the cookie is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretCookie([REDACTED; {} bytes])", self.0.len())
    }
}

impl fmt::Display for SecretCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Transport backing a discovered display endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayTransport {
    UnixSocket,
    AbstractUnix,
    SshTcp,
    WaylandSocket,
}

impl DisplayTransport {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnixSocket => "unix",
            Self::AbstractUnix => "abstract",
            Self::SshTcp => "ssh-tcp",
            Self::WaylandSocket => "wayland",
        }
    }
}

impl fmt::Display for DisplayTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Detected server type for a discovered display endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscoveredServerKind {
    Xorg,
    XWayland,
    XWaylandIdle,
    Xvnc,
    Xrdp,
    Xvfb,
    Wayland,
    Unknown,
}

impl DiscoveredServerKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xorg => "Xorg",
            Self::XWayland => "XWayland",
            Self::XWaylandIdle => "XWayland (on-demand idle)",
            Self::Xvnc => "Xvnc",
            Self::Xrdp => "Xrdp",
            Self::Xvfb => "Xvfb",
            Self::Wayland => "Wayland",
            Self::Unknown => "Unknown",
        }
    }

    #[must_use]
    pub const fn short_badge(self) -> &'static str {
        match self {
            Self::Xorg => "Xorg",
            Self::XWayland => "XWayland",
            Self::XWaylandIdle => "XWayland-idle",
            Self::Xvnc => "Xvnc",
            Self::Xrdp => "Xrdp",
            Self::Xvfb => "Xvfb",
            Self::Wayland => "Wayland",
            Self::Unknown => "Unknown",
        }
    }

    /// Returns a user-friendly badge that avoids showing `Unknown` for known X11 endpoints.
    #[must_use]
    pub const fn display_badge(self, is_x11: bool) -> &'static str {
        match self {
            Self::Unknown if is_x11 => "X11",
            other => other.short_badge(),
        }
    }
}

impl fmt::Display for DiscoveredServerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Status of an `XAUTHORITY` file without exposing any cookie bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthFileStatus {
    NotRequired,
    Matched { display: u16 },
    ReadableNoMatch,
    Readable,
    Missing,
    PermissionDenied,
    Malformed,
}

impl AuthFileStatus {
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::NotRequired => "not required".to_owned(),
            Self::Matched { display } => format!("cookie matched for :{display}"),
            Self::ReadableNoMatch => "readable (no matching cookie)".to_owned(),
            Self::Readable => "readable".to_owned(),
            Self::Missing => "missing".to_owned(),
            Self::PermissionDenied => "permission denied".to_owned(),
            Self::Malformed => "malformed".to_owned(),
        }
    }
}

impl fmt::Display for AuthFileStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

/// Non-secret metadata produced by inspecting a binary `.Xauthority` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthInspectReport {
    pub path: PathBuf,
    pub status: AuthFileStatus,
    pub entry_count: usize,
    pub matched_display: Option<u16>,
}

/// Priority source from which an `XAUTHORITY` candidate was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XauthSource {
    Explicit,
    Env,
    Home,
    MutterXwayland,
    KdePlasma,
    Gdm,
    DisplayManager,
    SameUidProcess,
}

impl XauthSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Env => "env",
            Self::Home => "home",
            Self::MutterXwayland => "mutter-xwayland",
            Self::KdePlasma => "kde-plasma",
            Self::Gdm => "gdm",
            Self::DisplayManager => "display-manager",
            Self::SameUidProcess => "same-uid-proc",
        }
    }
}

/// Candidate `XAUTHORITY` path paired with its discovery source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XauthCandidate {
    pub path: PathBuf,
    pub source: XauthSource,
}

/// High-level availability status for a discovered display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayAvailability {
    Available,
    IdleOnDemand,
    PermissionDenied,
    SshForwarded,
    WaylandNative,
    Unavailable,
}

impl DisplayAvailability {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "ready",
            Self::IdleOnDemand => "idle (on-demand)",
            Self::PermissionDenied => "permission denied",
            Self::SshForwarded => "ssh-forwarded",
            Self::WaylandNative => "wayland-only",
            Self::Unavailable => "unavailable",
        }
    }
}

impl fmt::Display for DisplayAvailability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One discovered X11, XWayland, SSH-forwarded, or Wayland display endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDisplay {
    pub display: String,
    pub display_number: Option<u32>,
    pub transport: DisplayTransport,
    pub server_kind: DiscoveredServerKind,
    pub owner_uid: Option<u32>,
    pub owner_name: Option<String>,
    pub auth_path: Option<PathBuf>,
    pub auth_status: AuthFileStatus,
    pub availability: DisplayAvailability,
    pub is_current: bool,
    pub hint: Option<String>,
}

impl DiscoveredDisplay {
    /// Returns `true` when this endpoint can be selected as an X11 inspection target.
    #[must_use]
    pub const fn is_x11(&self) -> bool {
        !matches!(self.transport, DisplayTransport::WaylandSocket)
    }

    /// Returns `true` when this display is a local X11 socket on this host.
    #[must_use]
    pub const fn is_local_x11(&self) -> bool {
        matches!(
            self.transport,
            DisplayTransport::UnixSocket | DisplayTransport::AbstractUnix
        )
    }

    /// Returns `true` when this display appears directly selectable and active for X11 inspection.
    #[must_use]
    pub const fn is_working_candidate(&self) -> bool {
        self.is_x11()
            && matches!(
                self.availability,
                DisplayAvailability::Available | DisplayAvailability::SshForwarded
            )
    }
}

/// Parsed `.Xauthority` entry with cookie bytes redacted in `Debug`/`Display`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedXauthEntry {
    pub family_raw: u16,
    pub address: Vec<u8>,
    pub display_num: String,
    pub auth_name: String,
    pub cookie: SecretCookie,
}

/// Reads a big-endian `u16` from an `.Xauthority` stream, returning `Ok(None)` on clean EOF.
pub fn read_xauth_u16<R: Read>(reader: &mut R) -> io::Result<Option<u16>> {
    let mut buf = [0u8; 2];
    match reader.read_exact(&mut buf) {
        Ok(()) => Ok(Some(u16::from_be_bytes(buf))),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(err) => Err(err),
    }
}

/// Reads a length-prefixed byte field from an `.Xauthority` stream with [`MAX_XAUTH_FIELD_BYTES`] cap.
pub fn read_xauth_bytes<R: Read>(reader: &mut R) -> io::Result<Vec<u8>> {
    let len = read_xauth_u16(reader)?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::UnexpectedEof, "truncated Xauthority record")
    })?;
    let len_usize = usize::from(len);
    if len_usize > MAX_XAUTH_FIELD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Xauthority field length {len_usize} exceeds safety limit {MAX_XAUTH_FIELD_BYTES}"
            ),
        ));
    }
    let mut data = Vec::new();
    let mut limited = reader.take(u64::from(len));
    let read = limited.read_to_end(&mut data)?;
    if read != len_usize {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated Xauthority field payload",
        ));
    }
    Ok(data)
}

/// Parses all valid records from a binary `.Xauthority` stream.
pub fn parse_xauth_stream<R: Read>(reader: &mut R) -> io::Result<Vec<ParsedXauthEntry>> {
    let mut entries = Vec::new();
    while let Some(family_raw) = read_xauth_u16(reader)? {
        let address = read_xauth_bytes(reader)?;
        let num_bytes = read_xauth_bytes(reader)?;
        let name_bytes = read_xauth_bytes(reader)?;
        let data_bytes = read_xauth_bytes(reader)?;
        entries.push(ParsedXauthEntry {
            family_raw,
            address,
            display_num: String::from_utf8_lossy(&num_bytes).into_owned(),
            auth_name: String::from_utf8_lossy(&name_bytes).into_owned(),
            cookie: SecretCookie::new(data_bytes),
        });
    }
    Ok(entries)
}

/// Finds the first matching `MIT-MAGIC-COOKIE-1` entry for `(family, address, display)`.
pub fn read_matching_xauth_entry<R: Read>(
    reader: &mut R,
    family: Family,
    address: &[u8],
    display: u16,
) -> Option<(Vec<u8>, SecretCookie)> {
    let display_str = display.to_string();
    while let Ok(Some(entry_family_raw)) = read_xauth_u16(reader) {
        let entry_family = Family::from(entry_family_raw);
        let Ok(entry_addr) = read_xauth_bytes(reader) else {
            break;
        };
        let Ok(entry_num) = read_xauth_bytes(reader) else {
            break;
        };
        let Ok(entry_name) = read_xauth_bytes(reader) else {
            break;
        };
        let Ok(entry_data) = read_xauth_bytes(reader) else {
            break;
        };

        let family_ok = entry_family == Family::WILD
            || family == Family::WILD
            || (entry_family == family && (entry_addr.is_empty() || entry_addr == address));
        let number_ok = entry_num.is_empty() || entry_num == display_str.as_bytes();

        if family_ok && number_ok && entry_name == b"MIT-MAGIC-COOKIE-1" {
            return Some((entry_name, SecretCookie::new(entry_data)));
        }
    }
    None
}

/// Inspects an `XAUTHORITY` file for readability and whether it contains a cookie for `display`.
///
/// Cookie bytes are never included in the returned [`AuthInspectReport`].
#[must_use]
pub fn inspect_xauthority_file(path: &Path, display: Option<u16>) -> AuthInspectReport {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return AuthInspectReport {
                path: path.to_path_buf(),
                status: AuthFileStatus::Missing,
                entry_count: 0,
                matched_display: None,
            };
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            return AuthInspectReport {
                path: path.to_path_buf(),
                status: AuthFileStatus::PermissionDenied,
                entry_count: 0,
                matched_display: None,
            };
        }
        Err(_) => {
            return AuthInspectReport {
                path: path.to_path_buf(),
                status: AuthFileStatus::PermissionDenied,
                entry_count: 0,
                matched_display: None,
            };
        }
    };

    let mut reader = BufReader::new(file);
    let entries = match parse_xauth_stream(&mut reader) {
        Ok(list) => list,
        Err(_) => {
            return AuthInspectReport {
                path: path.to_path_buf(),
                status: AuthFileStatus::Malformed,
                entry_count: 0,
                matched_display: None,
            };
        }
    };

    let entry_count = entries.len();
    if let Some(target_disp) = display {
        let target_str = target_disp.to_string();
        let matched = entries.iter().any(|e| {
            e.auth_name == "MIT-MAGIC-COOKIE-1"
                && (e.display_num.is_empty() || e.display_num == target_str)
        });
        if matched {
            return AuthInspectReport {
                path: path.to_path_buf(),
                status: AuthFileStatus::Matched {
                    display: target_disp,
                },
                entry_count,
                matched_display: Some(target_disp),
            };
        }
        return AuthInspectReport {
            path: path.to_path_buf(),
            status: AuthFileStatus::ReadableNoMatch,
            entry_count,
            matched_display: None,
        };
    }

    AuthInspectReport {
        path: path.to_path_buf(),
        status: AuthFileStatus::Readable,
        entry_count,
        matched_display: None,
    }
}

/// Parses a filename like `X0`, `X10`, `X123` into its display number.
#[must_use]
pub fn parse_x11_socket_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('X')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

/// Parses abstract X11 sockets (`@/tmp/.X11-unix/X*`) from `/proc/net/unix` contents.
#[must_use]
pub fn parse_abstract_x11_sockets(proc_net_unix: &str) -> Vec<u32> {
    let mut nums = BTreeSet::new();
    for line in proc_net_unix.lines().skip(1) {
        if let Some(path) = line.split_whitespace().last() {
            if let Some(name) = path.strip_prefix("@/tmp/.X11-unix/") {
                if let Some(num) = parse_x11_socket_name(name) {
                    nums.insert(num);
                }
            }
        }
    }
    nums.into_iter().collect()
}

/// Returns `true` when `display` looks like an SSH-forwarded TCP X11 display (`localhost:10.0`, etc.).
#[must_use]
pub fn is_ssh_forwarded_display(display: &str) -> bool {
    let trimmed = display.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(':')
        || trimmed.starts_with("unix:")
        || trimmed.starts_with("unix/:")
    {
        return false;
    }
    let Some((host, rest)) = trimmed.split_once(':') else {
        return false;
    };
    let num_part = rest.split('.').next().unwrap_or(rest);
    if num_part.is_empty() || !num_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    !host.is_empty() && host != "unix"
}

/// Extracts the display number from strings like `:0`, `:10.0`, `unix/:0`, `localhost:10.0`.
#[must_use]
pub fn parse_display_number(display: &str) -> Option<u32> {
    let trimmed = display.trim();
    let after_colon = if let Some(rest) = trimmed.strip_prefix("unix/:") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("unix:") {
        rest.strip_prefix(':').unwrap_or(rest)
    } else if let Some((_, rest)) = trimmed.split_once(':') {
        rest
    } else {
        return None;
    };
    let num_str = after_colon.split('.').next().unwrap_or(after_colon).trim();
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num_str.parse::<u32>().ok()
}

/// Checks if `name` matches GNOME Wayland's `.mutter-Xwaylandauth.*` filename pattern.
#[must_use]
pub fn is_mutter_xwayland_auth_name(name: &str) -> bool {
    name.starts_with(".mutter-Xwaylandauth.")
}

/// Checks if `name` matches KDE Plasma Wayland's `xauth_*` filename pattern.
#[must_use]
pub fn is_kde_xauth_name(name: &str) -> bool {
    name.starts_with("xauth_")
}

/// Collects candidate `XAUTHORITY` paths in strict priority order for `uid`.
///
/// Never attempts to bypass OS permissions or inspect other users' processes.
#[must_use]
pub fn resolve_xauthority_candidates(
    explicit: Option<&Path>,
    uid: u32,
    env_xauthority: Option<&Path>,
    home_dir: Option<&Path>,
) -> Vec<XauthCandidate> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |path: PathBuf, source: XauthSource| {
        if seen.insert(path.clone()) {
            out.push(XauthCandidate { path, source });
        }
    };

    // 1. Explicit --xauthority
    if let Some(path) = explicit {
        push(path.to_path_buf(), XauthSource::Explicit);
    }

    // 2. $XAUTHORITY
    if let Some(path) = env_xauthority {
        push(path.to_path_buf(), XauthSource::Env);
    }

    // 3. ~/.Xauthority
    if let Some(home) = home_dir {
        push(home.join(".Xauthority"), XauthSource::Home);
    }

    let run_user = PathBuf::from(format!("/run/user/{uid}"));
    let mut mutter_paths = Vec::new();
    let mut kde_paths = Vec::new();
    let mut dm_run_paths = Vec::new();

    if let Ok(entries) = fs::read_dir(&run_user) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_mutter_xwayland_auth_name(&name) {
                mutter_paths.push(entry.path());
            } else if is_kde_xauth_name(&name) {
                kde_paths.push(entry.path());
            } else if name.to_ascii_lowercase().contains("fly") && name.contains("auth") {
                dm_run_paths.push(entry.path());
            }
        }
    }
    mutter_paths.sort();
    kde_paths.sort();
    dm_run_paths.sort();

    // 4. /run/user/$UID/.mutter-Xwaylandauth.* (Ubuntu 24.04 / 26.04 GNOME Wayland)
    for p in mutter_paths {
        push(p, XauthSource::MutterXwayland);
    }

    // 5. /run/user/$UID/xauth_* (KDE Plasma Wayland)
    for p in kde_paths {
        push(p, XauthSource::KdePlasma);
    }

    // 6. /run/user/$UID/gdm/Xauthority
    push(run_user.join("gdm/Xauthority"), XauthSource::Gdm);

    // 7. LightDM / SDDM / Fly DM (Astra Linux)
    for p in dm_run_paths {
        push(p, XauthSource::DisplayManager);
    }
    push(
        PathBuf::from(format!("/run/user/{uid}/.Xauthority")),
        XauthSource::DisplayManager,
    );
    push(
        PathBuf::from("/var/run/lightdm/root/:0"),
        XauthSource::DisplayManager,
    );
    push(
        PathBuf::from(format!(
            "/run/lightdm/{}/xauthority",
            current_username(uid).unwrap_or_default()
        )),
        XauthSource::DisplayManager,
    );
    push(
        PathBuf::from("/run/fly-dm/Xauthority"),
        XauthSource::DisplayManager,
    );
    if let Ok(entries) = fs::read_dir("/tmp") {
        let mut tmp_auths = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("xauth_") || name.starts_with(".fly-Xauthority") {
                if let Ok(meta) = entry.metadata() {
                    if meta.uid() == uid {
                        tmp_auths.push(entry.path());
                    }
                }
            }
        }
        tmp_auths.sort();
        for p in tmp_auths {
            push(p, XauthSource::DisplayManager);
        }
    }

    // 8. Same-UID processes' XAUTHORITY env var (helps over SSH)
    for p in discover_xauthority_from_same_uid_procs(uid) {
        push(p, XauthSource::SameUidProcess);
    }

    out
}

/// Resolves the best matching `XAUTHORITY` file and cookie for a given display number.
///
/// Only checks candidates owned/readable by the current user.
#[must_use]
pub fn resolve_xauthority_for_display(
    explicit: Option<&Path>,
    family: Family,
    address: &[u8],
    display: u16,
) -> Option<(PathBuf, Vec<u8>, SecretCookie)> {
    let uid = current_uid();
    let env_xauth = std::env::var_os("XAUTHORITY")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home_dir = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    let candidates =
        resolve_xauthority_candidates(explicit, uid, env_xauth.as_deref(), home_dir.as_deref());
    for candidate in candidates {
        let Ok(file) = File::open(&candidate.path) else {
            continue;
        };
        let mut reader = BufReader::new(file);
        if let Some((name, cookie)) =
            read_matching_xauth_entry(&mut reader, family, address, display)
        {
            return Some((candidate.path, name, cookie));
        }
    }
    None
}

/// Scans `/proc/<pid>/environ` strictly for processes owned by `uid` to collect `XAUTHORITY` paths.
fn discover_xauthority_from_same_uid_procs(uid: u32) -> Vec<PathBuf> {
    let mut found = BTreeSet::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let pid_dir = entry.path();
        let Ok(meta) = fs::metadata(&pid_dir) else {
            continue;
        };
        if meta.uid() != uid {
            continue;
        }
        let Ok(raw) = fs::read(pid_dir.join("environ")) else {
            continue;
        };
        for item in raw.split(|&b| b == 0) {
            if let Some(val) = item.strip_prefix(b"XAUTHORITY=") {
                if !val.is_empty() {
                    let s = String::from_utf8_lossy(val);
                    found.insert(PathBuf::from(s.as_ref()));
                }
            }
        }
    }
    found.into_iter().collect()
}

/// Discovers all X11, XWayland (including idle on-demand), SSH-forwarded, and Wayland displays.
///
/// Crucially, this function **never** connects to an X11 socket, so it will never accidentally
/// wake up an idle `Xwayland` on-demand socket.
#[must_use]
pub fn discover_displays() -> Vec<DiscoveredDisplay> {
    let uid = current_uid();
    let env_display = std::env::var("DISPLAY").ok().filter(|v| !v.is_empty());
    let env_wayland = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.is_empty());
    let env_xauth = std::env::var_os("XAUTHORITY")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home_dir = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    let current_x11_num = env_display.as_deref().and_then(parse_display_number);
    let current_is_ssh = env_display.as_deref().is_some_and(is_ssh_forwarded_display);

    let candidates =
        resolve_xauthority_candidates(None, uid, env_xauth.as_deref(), home_dir.as_deref());
    let inspected_auths: Vec<AuthInspectReport> = candidates
        .iter()
        .filter(|c| c.path.exists() || c.source == XauthSource::Env)
        .map(|c| inspect_xauthority_file(&c.path, None))
        .collect();

    let live_servers = scan_live_x_servers();
    let mut username_cache: BTreeMap<u32, Option<String>> = BTreeMap::new();
    let mut lookup_user = |owner_uid: u32| -> Option<String> {
        username_cache
            .entry(owner_uid)
            .or_insert_with(|| current_username(owner_uid))
            .clone()
    };

    let mut displays_by_num: BTreeMap<u32, DiscoveredDisplay> = BTreeMap::new();

    // 1. Filesystem sockets: /tmp/.X11-unix/X*
    if let Ok(entries) = fs::read_dir("/tmp/.X11-unix") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(num) = parse_x11_socket_name(&name) else {
                continue;
            };
            let path = entry.path();
            let meta = fs::metadata(&path).ok();
            let owner_uid = meta.as_ref().map(MetadataExt::uid);
            let owner_name = owner_uid.and_then(&mut lookup_user);
            let (server_kind, has_live_pid) =
                classify_x11_server(num, &live_servers, env_wayland.is_some());
            let (auth_path, auth_status) = pick_best_auth_for_display(
                num,
                &inspected_auths,
                &candidates,
                owner_uid == Some(uid),
            );
            let availability = if !has_live_pid && server_kind == DiscoveredServerKind::XWaylandIdle
            {
                DisplayAvailability::IdleOnDemand
            } else if owner_uid.is_some() && owner_uid != Some(uid) && uid != 0 {
                DisplayAvailability::PermissionDenied
            } else {
                DisplayAvailability::Available
            };
            let hint = build_display_hint(availability, server_kind, owner_uid, uid, &auth_status);
            let is_current = !current_is_ssh && current_x11_num == Some(num);

            displays_by_num.insert(
                num,
                DiscoveredDisplay {
                    display: format!(":{num}"),
                    display_number: Some(num),
                    transport: DisplayTransport::UnixSocket,
                    server_kind,
                    owner_uid,
                    owner_name,
                    auth_path,
                    auth_status,
                    availability,
                    is_current,
                    hint,
                },
            );
        }
    }

    // 2. Abstract UNIX sockets from /proc/net/unix
    if let Ok(raw_unix) = fs::read_to_string("/proc/net/unix") {
        for num in parse_abstract_x11_sockets(&raw_unix) {
            if displays_by_num.contains_key(&num) {
                continue;
            }
            let (server_kind, has_live_pid) =
                classify_x11_server(num, &live_servers, env_wayland.is_some());
            let (auth_path, auth_status) =
                pick_best_auth_for_display(num, &inspected_auths, &candidates, true);
            let availability = if !has_live_pid && server_kind == DiscoveredServerKind::XWaylandIdle
            {
                DisplayAvailability::IdleOnDemand
            } else {
                DisplayAvailability::Available
            };
            let hint = build_display_hint(availability, server_kind, Some(uid), uid, &auth_status);
            let is_current = !current_is_ssh && current_x11_num == Some(num);
            displays_by_num.insert(
                num,
                DiscoveredDisplay {
                    display: format!(":{num}"),
                    display_number: Some(num),
                    transport: DisplayTransport::AbstractUnix,
                    server_kind,
                    owner_uid: Some(uid),
                    owner_name: lookup_user(uid),
                    auth_path,
                    auth_status,
                    availability,
                    is_current,
                    hint,
                },
            );
        }
    }

    let mut result: Vec<DiscoveredDisplay> = displays_by_num.into_values().collect();

    // 3. SSH-forwarded DISPLAY (e.g. localhost:10.0)
    if let Some(ref spec) = env_display {
        if is_ssh_forwarded_display(spec) {
            let num = parse_display_number(spec);
            let (auth_path, auth_status) = match num {
                Some(n) => pick_best_auth_for_display(n, &inspected_auths, &candidates, true),
                None => (env_xauth.clone(), AuthFileStatus::Readable),
            };
            let hint = if result.iter().any(DiscoveredDisplay::is_local_x11) {
                Some(
                    "DISPLAY is forwarded via SSH; local displays exist on this host (use -D :0 etc.)"
                        .to_owned(),
                )
            } else {
                Some("SSH X11 forwarding session".to_owned())
            };
            result.push(DiscoveredDisplay {
                display: spec.clone(),
                display_number: num,
                transport: DisplayTransport::SshTcp,
                server_kind: DiscoveredServerKind::Unknown,
                owner_uid: Some(uid),
                owner_name: lookup_user(uid),
                auth_path,
                auth_status,
                availability: DisplayAvailability::SshForwarded,
                is_current: true,
                hint,
            });
        }
    }

    // 4. Wayland sockets: /run/user/$UID/wayland-*
    let run_user = PathBuf::from(format!("/run/user/{uid}"));
    if let Ok(entries) = fs::read_dir(&run_user) {
        let mut wl_names = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("wayland-") && !name.ends_with(".lock") {
                wl_names.push((name, entry.path()));
            }
        }
        wl_names.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path) in wl_names {
            let meta = fs::metadata(&path).ok();
            let owner_uid = meta.as_ref().map(MetadataExt::uid);
            let owner_name = owner_uid.and_then(&mut lookup_user);
            let is_current = env_wayland.as_deref() == Some(name.as_str());
            result.push(DiscoveredDisplay {
                display: name,
                display_number: None,
                transport: DisplayTransport::WaylandSocket,
                server_kind: DiscoveredServerKind::Wayland,
                owner_uid,
                owner_name,
                auth_path: None,
                auth_status: AuthFileStatus::NotRequired,
                availability: DisplayAvailability::WaylandNative,
                is_current,
                hint: Some("Native Wayland compositor socket".to_owned()),
            });
        }
    }

    result
}

/// Returns a warning banner when the active `DISPLAY` is SSH-forwarded while local displays exist.
#[must_use]
pub fn ssh_forward_warning(displays: &[DiscoveredDisplay]) -> Option<String> {
    let forwarded = displays
        .iter()
        .find(|d| d.is_current && d.transport == DisplayTransport::SshTcp)?;
    let locals: Vec<&str> = displays
        .iter()
        .filter(|d| d.is_local_x11())
        .map(|d| d.display.as_str())
        .collect();
    if locals.is_empty() {
        return None;
    }
    Some(format!(
        "SSH-forwarded DISPLAY ({}) is active, while local displays exist on this host: {}. Use -D <DISPLAY> or press 'D' to inspect local sessions.",
        forwarded.display,
        locals.join(", ")
    ))
}

fn pick_best_auth_for_display(
    display_num: u32,
    inspected: &[AuthInspectReport],
    candidates: &[XauthCandidate],
    same_owner: bool,
) -> (Option<PathBuf>, AuthFileStatus) {
    let target_u16 = u16::try_from(display_num).ok();
    for candidate in candidates {
        if let Some(target) = target_u16 {
            let report = inspect_xauthority_file(&candidate.path, Some(target));
            if matches!(report.status, AuthFileStatus::Matched { .. }) {
                return (Some(report.path), report.status);
            }
        }
    }
    if let Some(first_readable) = inspected.iter().find(|r| {
        matches!(
            r.status,
            AuthFileStatus::Readable | AuthFileStatus::ReadableNoMatch
        )
    }) {
        return (
            Some(first_readable.path.clone()),
            first_readable.status.clone(),
        );
    }
    if !same_owner {
        return (None, AuthFileStatus::PermissionDenied);
    }
    (None, AuthFileStatus::Missing)
}

fn build_display_hint(
    availability: DisplayAvailability,
    server_kind: DiscoveredServerKind,
    owner_uid: Option<u32>,
    my_uid: u32,
    auth_status: &AuthFileStatus,
) -> Option<String> {
    match availability {
        DisplayAvailability::IdleOnDemand => {
            Some("Idle XWayland socket (not probed to avoid waking it)".to_owned())
        }
        DisplayAvailability::PermissionDenied => Some(format!(
            "Owned by UID {} (current UID {my_uid}); run as session owner",
            owner_uid.unwrap_or(0)
        )),
        _ => match auth_status {
            AuthFileStatus::Matched { .. } => None,
            AuthFileStatus::PermissionDenied => {
                Some("XAUTHORITY cookie unreadable (check permissions)".to_owned())
            }
            AuthFileStatus::Missing if server_kind != DiscoveredServerKind::Wayland => {
                Some("No matching XAUTHORITY cookie found".to_owned())
            }
            _ => None,
        },
    }
}

/// Scans `/tmp/.X<N>-lock` files and `/proc/<pid>/comm` to detect live X server types without
/// touching any socket.
fn scan_live_x_servers() -> BTreeMap<u32, String> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir("/tmp") else {
        return map;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(".X") else {
            continue;
        };
        let Some(num_str) = rest.strip_suffix("-lock") else {
            continue;
        };
        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(num) = num_str.parse::<u32>() else {
            continue;
        };
        let Ok(pid_text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(pid) = pid_text.trim().parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        if let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) {
            let trimmed = comm.trim().to_owned();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("x") {
                map.insert(num, trimmed);
                continue;
            }
        }
        // Fallback: inspect `/proc/<pid>/cmdline` (argv[0]) or `/proc/<pid>/exe` symlink target
        // when `comm` is generic (`X`) or unreadable/wrapped (e.g., `Xorg.wrap`).
        if let Ok(raw_cmd) = fs::read(format!("/proc/{pid}/cmdline")) {
            if let Some(argv0) = raw_cmd.split(|&b| b == 0).next() {
                let s = String::from_utf8_lossy(argv0);
                if let Some(base) = Path::new(s.as_ref()).file_name().and_then(|n| n.to_str()) {
                    let trimmed = base.trim();
                    if !trimmed.is_empty() {
                        map.insert(num, trimmed.to_owned());
                        continue;
                    }
                }
            }
        }
        if let Ok(exe_path) = fs::read_link(format!("/proc/{pid}/exe")) {
            if let Some(base) = exe_path.file_name().and_then(|n| n.to_str()) {
                let trimmed = base.trim();
                if !trimmed.is_empty() {
                    map.insert(num, trimmed.to_owned());
                }
            }
        }
    }
    map
}

fn classify_x11_server(
    display_num: u32,
    live_servers: &BTreeMap<u32, String>,
    has_wayland_env: bool,
) -> (DiscoveredServerKind, bool) {
    if let Some(comm) = live_servers.get(&display_num) {
        let lower = comm.to_ascii_lowercase();
        let kind = if lower.contains("xvfb") {
            DiscoveredServerKind::Xvfb
        } else if lower.contains("xwayland") {
            DiscoveredServerKind::XWayland
        } else if lower.contains("xvnc") || lower.contains("vnc") {
            DiscoveredServerKind::Xvnc
        } else if lower.contains("xrdp") {
            DiscoveredServerKind::Xrdp
        } else if lower.contains("xorg") || lower.contains("xfree86") || lower == "x" {
            DiscoveredServerKind::Xorg
        } else if lower.contains("gnome-shell")
            || lower.contains("mutter")
            || lower.contains("kwin")
            || lower.contains("sway")
            || lower.contains("hyprland")
            || lower.contains("weston")
        {
            DiscoveredServerKind::XWayland
        } else {
            DiscoveredServerKind::Unknown
        };
        return (kind, true);
    }

    if has_wayland_env {
        return (DiscoveredServerKind::XWaylandIdle, false);
    }
    (DiscoveredServerKind::Unknown, false)
}

fn current_uid() -> u32 {
    fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0)
}

fn current_username(uid: u32) -> Option<String> {
    let raw = fs::read_to_string("/etc/passwd").ok()?;
    for line in raw.lines() {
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

/// Formats discovered displays into a compact aligned ASCII/UTF-8 table for `--list-displays`.
#[must_use]
pub fn format_display_table(displays: &[DiscoveredDisplay]) -> String {
    let mut out = String::new();
    if let Some(warn) = ssh_forward_warning(displays) {
        out.push_str(&format!("WARNING: {warn}\n\n"));
    }
    if displays.is_empty() {
        out.push_str("No X11 or Wayland displays discovered.\n");
        return out;
    }

    out.push_str(&format!(
        "{:<16} {:<10} {:<24} {:<12} {:<30} {}\n",
        "DISPLAY", "TRANSPORT", "SERVER TYPE", "OWNER", "AUTH / XAUTHORITY", "STATUS / HINT"
    ));
    out.push_str(&"-".repeat(118));
    out.push('\n');

    for d in displays {
        let disp = if d.is_current {
            format!("* {}", d.display)
        } else {
            format!("  {}", d.display)
        };
        let owner = d
            .owner_name
            .clone()
            .or_else(|| d.owner_uid.map(|u| format!("uid:{u}")))
            .unwrap_or_else(|| "-".to_owned());
        let auth = match (&d.auth_path, &d.auth_status) {
            (Some(path), status) => format!("{} ({})", path.display(), status.summary()),
            (None, status) => status.summary(),
        };
        let status = match &d.hint {
            Some(hint) => format!("{} — {hint}", d.availability.as_str()),
            None => d.availability.as_str().to_owned(),
        };
        out.push_str(&format!(
            "{disp:<16} {:<10} {:<24} {:<12} {:<30} {status}\n",
            d.transport.as_str(),
            d.server_kind.as_str(),
            owner,
            auth,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn encode_xauth_record(
        family: u16,
        addr: &[u8],
        display_num: &[u8],
        name: &[u8],
        data: &[u8],
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&family.to_be_bytes());
        for field in [addr, display_num, name, data] {
            let len = u16::try_from(field.len()).unwrap();
            buf.extend_from_slice(&len.to_be_bytes());
            buf.extend_from_slice(field);
        }
        buf
    }

    #[test]
    fn parses_x11_socket_names_including_multidigit() {
        assert_eq!(parse_x11_socket_name("X0"), Some(0));
        assert_eq!(parse_x11_socket_name("X10"), Some(10));
        assert_eq!(parse_x11_socket_name("X123"), Some(123));
        assert_eq!(parse_x11_socket_name("X0-lock"), None);
        assert_eq!(parse_x11_socket_name("wayland-0"), None);
        assert_eq!(parse_x11_socket_name("X"), None);
    }

    #[test]
    fn parses_abstract_x11_sockets_from_proc_net_unix() {
        let sample = "\
Num       RefCount Protocol Flags    Type St Inode Path
00000000: 00000002 00000000 00010000 0001 01 12345 @/tmp/.X11-unix/X0
00000000: 00000002 00000000 00010000 0001 01 12346 @/tmp/.X11-unix/X10
00000000: 00000002 00000000 00010000 0001 01 12347 /tmp/.X11-unix/X1
00000000: 00000002 00000000 00010000 0001 01 12348 @/run/user/1000/dbus
";
        assert_eq!(parse_abstract_x11_sockets(sample), vec![0, 10]);
    }

    #[test]
    fn detects_mutter_and_kde_auth_filenames() {
        assert!(is_mutter_xwayland_auth_name(".mutter-Xwaylandauth.ABC123"));
        assert!(!is_mutter_xwayland_auth_name(".Xauthority"));
        assert!(is_kde_xauth_name("xauth_XyZ789"));
        assert!(!is_kde_xauth_name("wayland-0"));
    }

    #[test]
    fn detects_ssh_forwarded_displays_and_warning() {
        assert!(is_ssh_forwarded_display("localhost:10.0"));
        assert!(is_ssh_forwarded_display("127.0.0.1:11.0"));
        assert!(!is_ssh_forwarded_display(":0"));
        assert!(!is_ssh_forwarded_display(":10.0"));
        assert!(!is_ssh_forwarded_display("unix/:0"));

        let displays = vec![
            DiscoveredDisplay {
                display: ":0".to_owned(),
                display_number: Some(0),
                transport: DisplayTransport::UnixSocket,
                server_kind: DiscoveredServerKind::Xorg,
                owner_uid: Some(1000),
                owner_name: Some("user".to_owned()),
                auth_path: None,
                auth_status: AuthFileStatus::Missing,
                availability: DisplayAvailability::Available,
                is_current: false,
                hint: None,
            },
            DiscoveredDisplay {
                display: "localhost:10.0".to_owned(),
                display_number: Some(10),
                transport: DisplayTransport::SshTcp,
                server_kind: DiscoveredServerKind::Unknown,
                owner_uid: Some(1000),
                owner_name: Some("user".to_owned()),
                auth_path: None,
                auth_status: AuthFileStatus::Readable,
                availability: DisplayAvailability::SshForwarded,
                is_current: true,
                hint: None,
            },
        ];
        let warn = ssh_forward_warning(&displays).expect("should warn");
        assert!(warn.contains("localhost:10.0"));
        assert!(warn.contains(":0"));
    }

    #[test]
    fn secret_cookie_never_leaks_in_debug_or_display() {
        let raw_secret = b"SUPER_SECRET_COOKIE_1234";
        let cookie = SecretCookie::new(raw_secret.to_vec());
        let dbg = format!("{cookie:?}");
        let disp = format!("{cookie}");
        assert!(!dbg.contains("SUPER_SECRET"));
        assert!(!disp.contains("SUPER_SECRET"));
        assert!(dbg.contains("REDACTED"));
        assert_eq!(disp, "[REDACTED]");

        let entry = ParsedXauthEntry {
            family_raw: 256,
            address: b"host".to_vec(),
            display_num: "0".to_owned(),
            auth_name: "MIT-MAGIC-COOKIE-1".to_owned(),
            cookie,
        };
        assert!(!format!("{entry:?}").contains("SUPER_SECRET"));
    }

    #[test]
    fn xauth_binary_matching_finds_display_without_leaking_cookie() {
        let mut raw = Vec::new();
        raw.extend(encode_xauth_record(
            256,
            b"myhost",
            b"1",
            b"MIT-MAGIC-COOKIE-1",
            b"COOKIE_FOR_ONE_!",
        ));
        raw.extend(encode_xauth_record(
            256,
            b"myhost",
            b"0",
            b"MIT-MAGIC-COOKIE-1",
            b"COOKIE_FOR_ZERO!",
        ));

        let mut cursor = Cursor::new(&raw);
        let (name, cookie) =
            read_matching_xauth_entry(&mut cursor, Family::LOCAL, b"myhost", 0).expect("match :0");
        assert_eq!(name, b"MIT-MAGIC-COOKIE-1");
        assert_eq!(cookie.len(), 16);
        assert!(!format!("{cookie:?}").contains("COOKIE_FOR_ZERO"));
        assert_eq!(cookie.into_bytes(), b"COOKIE_FOR_ZERO!");
    }

    #[test]
    fn inspect_xauthority_file_reports_match_and_missing_safely() {
        let tmp_dir = std::env::temp_dir().join("di_test_xauth_011");
        let _ = fs::create_dir_all(&tmp_dir);
        let path = tmp_dir.join("sample.Xauthority");
        let raw = encode_xauth_record(
            256,
            b"host",
            b"7",
            b"MIT-MAGIC-COOKIE-1",
            b"0123456789abcdef",
        );
        fs::write(&path, raw).expect("write sample xauth");

        let matched = inspect_xauthority_file(&path, Some(7));
        assert_eq!(matched.status, AuthFileStatus::Matched { display: 7 });
        assert_eq!(matched.entry_count, 1);
        assert!(!format!("{matched:?}").contains("0123456789abcdef"));

        let no_match = inspect_xauthority_file(&path, Some(9));
        assert_eq!(no_match.status, AuthFileStatus::ReadableNoMatch);

        let missing = inspect_xauthority_file(&tmp_dir.join("does_not_exist"), Some(0));
        assert_eq!(missing.status, AuthFileStatus::Missing);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&tmp_dir);
    }

    #[test]
    fn parse_display_number_handles_variants() {
        assert_eq!(parse_display_number(":0"), Some(0));
        assert_eq!(parse_display_number(":10.0"), Some(10));
        assert_eq!(parse_display_number("unix/:2"), Some(2));
        assert_eq!(parse_display_number("localhost:11.0"), Some(11));
        assert_eq!(parse_display_number(""), None);
        assert_eq!(parse_display_number("invalid"), None);
    }
}
