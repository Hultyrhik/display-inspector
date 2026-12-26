//! Unified timestamp formatting with local timezone (`YYYY-MM-DD HH:MM:SS`) and explicit
//! `UTC±HH:MM` offset reporting.
//!
//! Zero external dependencies and zero `unsafe` code: local timezone offsets are resolved
//! from `TZ` (`UTC±HH[:MM]` or `:/path/to/tzfile`) and `/etc/localtime` (RFC 8536 TZif
//! v1/v2/v3 parser) with graceful fallback to UTC.

use std::env;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::logging::format_unix_timestamp_utc;

const SECS_PER_HOUR: i32 = 3_600;
const SECS_PER_MINUTE: i32 = 60;
const MAX_ABS_OFFSET_SECS: i32 = 18 * SECS_PER_HOUR;

/// Formatted timestamp capturing both wall-clock local time and explicit UTC offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimestampInfo {
    /// Seconds since Unix epoch (`1970-01-01 00:00:00 UTC`).
    pub unix_secs: u64,
    /// Local wall-clock time formatted as `YYYY-MM-DD HH:MM:SS`.
    pub local_formatted: String,
    /// Signed offset from UTC in seconds (east positive, e.g. `+25200` for `UTC+07:00`).
    pub utc_offset_secs: i32,
    /// Explicit offset label formatted as `UTC+HH:MM` or `UTC-HH:MM`.
    pub utc_offset_label: String,
}

impl TimestampInfo {
    /// Formats as `YYYY-MM-DD HH:MM:SS UTC±HH:MM` for report headers.
    #[must_use]
    pub fn with_offset(&self) -> String {
        format!("{} {}", self.local_formatted, self.utc_offset_label)
    }

    /// Formats as `YYYYMMDD_HHMMSS` for safe export filenames.
    #[must_use]
    pub fn filename_stamp(&self) -> String {
        format_filename_timestamp(self.unix_secs, self.utc_offset_secs)
    }
}

#[derive(Debug, Clone)]
enum LocalTimeZone {
    Fixed(i32),
    Tzif {
        transitions: Vec<i64>,
        type_indices: Vec<u8>,
        offsets: Vec<i32>,
        default_offset: i32,
    },
}

impl LocalTimeZone {
    fn offset_at(&self, unix_secs: u64) -> i32 {
        match self {
            Self::Fixed(offset) => *offset,
            Self::Tzif {
                transitions,
                type_indices,
                offsets,
                default_offset,
            } => {
                if transitions.is_empty() || offsets.is_empty() {
                    return *default_offset;
                }
                let ts = i64::try_from(unix_secs).unwrap_or(i64::MAX);
                let pos = transitions.partition_point(|&t| t <= ts);
                if pos == 0 {
                    return *default_offset;
                }
                let type_idx = type_indices.get(pos - 1).copied().unwrap_or(0);
                offsets
                    .get(usize::from(type_idx))
                    .copied()
                    .unwrap_or(*default_offset)
            }
        }
    }
}

fn cached_timezone() -> &'static LocalTimeZone {
    static TZ: OnceLock<LocalTimeZone> = OnceLock::new();
    TZ.get_or_init(detect_local_timezone)
}

fn detect_local_timezone() -> LocalTimeZone {
    if let Ok(tz_env) = env::var("TZ") {
        let trimmed = tz_env.trim();
        if let Some(fixed) = parse_fixed_tz_env(trimmed) {
            return LocalTimeZone::Fixed(fixed);
        }
        if let Some(path_str) = trimmed.strip_prefix(':') {
            if let Ok(bytes) = fs::read(Path::new(path_str)) {
                if let Some(tz) = parse_tzif(&bytes) {
                    return tz;
                }
            }
        } else if !trimmed.is_empty() && !trimmed.contains('/') {
            let zone_path = Path::new("/usr/share/zoneinfo").join(trimmed);
            if let Ok(bytes) = fs::read(&zone_path) {
                if let Some(tz) = parse_tzif(&bytes) {
                    return tz;
                }
            }
        } else if !trimmed.is_empty() {
            let zone_path = if trimmed.starts_with('/') {
                Path::new(trimmed).to_path_buf()
            } else {
                Path::new("/usr/share/zoneinfo").join(trimmed)
            };
            if let Ok(bytes) = fs::read(&zone_path) {
                if let Some(tz) = parse_tzif(&bytes) {
                    return tz;
                }
            }
        }
    }

    if let Ok(bytes) = fs::read(Path::new("/etc/localtime")) {
        if let Some(tz) = parse_tzif(&bytes) {
            return tz;
        }
    }

    LocalTimeZone::Fixed(0)
}

/// Parses fixed `TZ` forms like `"UTC"`, `"UTC+7"`, `"UTC+07:00"`, `"UTC-05:30"`, `"GMT+3"`.
#[must_use]
pub fn parse_fixed_tz_env(value: &str) -> Option<i32> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("UTC")
        || trimmed.eq_ignore_ascii_case("GMT")
        || trimmed.eq_ignore_ascii_case("Z")
    {
        return Some(0);
    }

    let rest = trimmed
        .strip_prefix("UTC")
        .or_else(|| trimmed.strip_prefix("utc"))
        .or_else(|| trimmed.strip_prefix("GMT"))
        .or_else(|| trimmed.strip_prefix("gmt"))?;

    let (sign, digits) = if let Some(r) = rest.strip_prefix('+') {
        (1_i32, r)
    } else {
        let r = rest.strip_prefix('-')?;
        (-1_i32, r)
    };

    let (hours_str, mins_str) = match digits.split_once(':') {
        Some((h, m)) => (h, m),
        None => (digits, "0"),
    };
    let hours: i32 = hours_str.parse().ok()?;
    let mins: i32 = mins_str.parse().ok()?;
    if !(0..=18).contains(&hours) || !(0..=59).contains(&mins) {
        return None;
    }
    let total = sign.saturating_mul(hours * SECS_PER_HOUR + mins * SECS_PER_MINUTE);
    if total.abs() <= MAX_ABS_OFFSET_SECS {
        Some(total)
    } else {
        None
    }
}

/// Parses an RFC 8536 TZif buffer (v1, v2, v3, v4), preferring the 64-bit v2+ block when present.
fn parse_tzif(bytes: &[u8]) -> Option<LocalTimeZone> {
    let (v1_tz, v1_end, version) = parse_tzif_block(bytes, 0, false)?;
    if version >= b'2' {
        if let Some((v2_tz, _, _)) = parse_tzif_block(bytes, v1_end, true) {
            return Some(v2_tz);
        }
    }
    Some(v1_tz)
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_be_bytes(arr))
}

fn read_i32_be(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(i32::from_be_bytes(arr))
}

fn read_i64_be(bytes: &[u8], offset: usize) -> Option<i64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    let arr: [u8; 8] = slice.try_into().ok()?;
    Some(i64::from_be_bytes(arr))
}

fn parse_tzif_block(
    bytes: &[u8],
    header_offset: usize,
    use_64bit: bool,
) -> Option<(LocalTimeZone, usize, u8)> {
    let header = bytes.get(header_offset..header_offset.checked_add(44)?)?;
    if &header[0..4] != b"TZif" {
        return None;
    }
    let version = header[4];

    let isut_cnt = usize::try_from(read_u32_be(header, 20)?).ok()?;
    let isstd_cnt = usize::try_from(read_u32_be(header, 24)?).ok()?;
    let leap_cnt = usize::try_from(read_u32_be(header, 28)?).ok()?;
    let time_cnt = usize::try_from(read_u32_be(header, 32)?).ok()?;
    let type_cnt = usize::try_from(read_u32_be(header, 36)?).ok()?;
    let char_cnt = usize::try_from(read_u32_be(header, 40)?).ok()?;

    if type_cnt == 0 || time_cnt > 100_000 || type_cnt > 10_000 {
        return None;
    }

    let time_size = if use_64bit { 8 } else { 4 };
    let leap_size = if use_64bit { 12 } else { 8 };

    let mut cursor = header_offset.checked_add(44)?;

    let mut transitions = Vec::with_capacity(time_cnt);
    for _ in 0..time_cnt {
        let t = if use_64bit {
            read_i64_be(bytes, cursor)?
        } else {
            i64::from(read_i32_be(bytes, cursor)?)
        };
        transitions.push(t);
        cursor = cursor.checked_add(time_size)?;
    }

    let indices_end = cursor.checked_add(time_cnt)?;
    let type_indices = bytes.get(cursor..indices_end)?.to_vec();
    cursor = indices_end;

    let mut offsets = Vec::with_capacity(type_cnt);
    let mut default_offset = None;
    for _ in 0..type_cnt {
        let utoff = read_i32_be(bytes, cursor)?;
        let isdst = *bytes.get(cursor.checked_add(4)?)?;
        if default_offset.is_none() && isdst == 0 {
            default_offset = Some(utoff);
        }
        offsets.push(utoff);
        cursor = cursor.checked_add(6)?;
    }

    let default_offset = default_offset
        .or_else(|| offsets.first().copied())
        .unwrap_or(0);

    // Advance past abbreviations, leap records, isstd, and isut indicators to locate v2 header.
    cursor = cursor
        .checked_add(char_cnt)?
        .checked_add(leap_cnt.checked_mul(leap_size)?)?
        .checked_add(isstd_cnt)?
        .checked_add(isut_cnt)?;

    Some((
        LocalTimeZone::Tzif {
            transitions,
            type_indices,
            offsets,
            default_offset,
        },
        cursor,
        version,
    ))
}

/// Returns the local UTC offset in seconds at `unix_secs`.
#[must_use]
pub fn local_utc_offset_secs(unix_secs: u64) -> i32 {
    cached_timezone().offset_at(unix_secs)
}

/// Returns the current Unix timestamp in whole seconds.
#[must_use]
pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Builds a [`TimestampInfo`] for the current local time.
#[must_use]
pub fn current_local_timestamp() -> TimestampInfo {
    let unix_secs = current_unix_secs();
    resolve_timestamp(unix_secs)
}

/// Builds a [`TimestampInfo`] for `unix_secs` using the host's detected local timezone.
#[must_use]
pub fn resolve_timestamp(unix_secs: u64) -> TimestampInfo {
    let offset = local_utc_offset_secs(unix_secs);
    resolve_timestamp_with_offset(unix_secs, offset)
}

/// Builds a [`TimestampInfo`] for `unix_secs` and an explicit signed UTC offset in seconds.
#[must_use]
pub fn resolve_timestamp_with_offset(unix_secs: u64, utc_offset_secs: i32) -> TimestampInfo {
    let clamped_offset = utc_offset_secs.clamp(-MAX_ABS_OFFSET_SECS, MAX_ABS_OFFSET_SECS);
    TimestampInfo {
        unix_secs,
        local_formatted: format_local_timestamp(unix_secs, clamped_offset),
        utc_offset_secs: clamped_offset,
        utc_offset_label: format_utc_offset(clamped_offset),
    }
}

/// Formats `unix_secs` shifted by `utc_offset_secs` as `YYYY-MM-DD HH:MM:SS`.
#[must_use]
pub fn format_local_timestamp(unix_secs: u64, utc_offset_secs: i32) -> String {
    let shifted = if utc_offset_secs >= 0 {
        unix_secs.saturating_add(u64::from(utc_offset_secs.unsigned_abs()))
    } else {
        unix_secs.saturating_sub(u64::from(utc_offset_secs.unsigned_abs()))
    };
    format_unix_timestamp_utc(shifted)
}

/// Formats `unix_secs` shifted by `utc_offset_secs` as `YYYYMMDD_HHMMSS` for filenames.
#[must_use]
pub fn format_filename_timestamp(unix_secs: u64, utc_offset_secs: i32) -> String {
    let formatted = format_local_timestamp(unix_secs, utc_offset_secs);
    // Input is fixed `YYYY-MM-DD HH:MM:SS`.
    let mut out = String::with_capacity(15);
    for ch in formatted.chars() {
        if ch.is_ascii_digit() {
            out.push(ch);
        } else if ch == ' ' {
            out.push('_');
        }
    }
    out
}

/// Formats a signed UTC offset in seconds as `UTC+HH:MM` or `UTC-HH:MM`.
#[must_use]
pub fn format_utc_offset(offset_secs: i32) -> String {
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    let hours = abs / 3_600;
    let minutes = (abs % 3_600) / 60;
    format!("UTC{sign}{hours:02}:{minutes:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_offsets_cleanly() {
        assert_eq!(format_utc_offset(0), "UTC+00:00");
        assert_eq!(format_utc_offset(7 * 3600), "UTC+07:00");
        assert_eq!(format_utc_offset(-(5 * 3600 + 30 * 60)), "UTC-05:30");
    }

    #[test]
    fn formats_local_and_filename_timestamps() {
        // 1_798_286_400 == 2026-12-26 12:00:00 UTC
        let ts = resolve_timestamp_with_offset(1_798_286_400, 7 * 3600);
        assert_eq!(ts.local_formatted, "2026-12-26 19:00:00");
        assert_eq!(ts.utc_offset_label, "UTC+07:00");
        assert_eq!(ts.with_offset(), "2026-12-26 19:00:00 UTC+07:00");
        assert_eq!(ts.filename_stamp(), "20261226_190000");

        let neg = resolve_timestamp_with_offset(1_798_286_400, -5 * 3600);
        assert_eq!(neg.local_formatted, "2026-12-26 07:00:00");
        assert_eq!(neg.utc_offset_label, "UTC-05:00");
        assert_eq!(neg.filename_stamp(), "20261226_070000");
    }

    #[test]
    fn parses_fixed_tz_env_values() {
        assert_eq!(parse_fixed_tz_env("UTC"), Some(0));
        assert_eq!(parse_fixed_tz_env("UTC+7"), Some(7 * 3600));
        assert_eq!(parse_fixed_tz_env("UTC+07:00"), Some(7 * 3600));
        assert_eq!(parse_fixed_tz_env("UTC-05:30"), Some(-(5 * 3600 + 1800)));
        assert_eq!(parse_fixed_tz_env("GMT+3"), Some(3 * 3600));
        assert_eq!(parse_fixed_tz_env("Europe/Moscow"), None);
        assert_eq!(parse_fixed_tz_env("UTC+25:00"), None);
    }

    #[test]
    fn parses_minimal_tzif_v2_transition_table() {
        let mut buf = Vec::new();
        // v1 header (44 bytes), version '2', 0 transitions, 1 type (UTC)
        buf.extend_from_slice(b"TZif2");
        buf.resize(20, 0);
        buf.extend_from_slice(&0_u32.to_be_bytes()); // isut
        buf.extend_from_slice(&0_u32.to_be_bytes()); // isstd
        buf.extend_from_slice(&0_u32.to_be_bytes()); // leap
        buf.extend_from_slice(&0_u32.to_be_bytes()); // time
        buf.extend_from_slice(&1_u32.to_be_bytes()); // type
        buf.extend_from_slice(&4_u32.to_be_bytes()); // char
        buf.extend_from_slice(&0_i32.to_be_bytes()); // utoff
        buf.push(0); // isdst
        buf.push(0); // desigidx
        buf.extend_from_slice(b"UTC\0");

        // v2 header (44 bytes), 1 transition at t=1000 switching from +03:00 to +07:00
        buf.extend_from_slice(b"TZif2");
        buf.resize(buf.len() + 15, 0);
        buf.extend_from_slice(&0_u32.to_be_bytes()); // isut
        buf.extend_from_slice(&0_u32.to_be_bytes()); // isstd
        buf.extend_from_slice(&0_u32.to_be_bytes()); // leap
        buf.extend_from_slice(&1_u32.to_be_bytes()); // time
        buf.extend_from_slice(&2_u32.to_be_bytes()); // type
        buf.extend_from_slice(&8_u32.to_be_bytes()); // char
        buf.extend_from_slice(&1000_i64.to_be_bytes()); // transition time
        buf.push(1); // type index at t=1000
        buf.extend_from_slice(&(3 * 3600_i32).to_be_bytes()); // type 0 (+03:00)
        buf.push(0);
        buf.push(0);
        buf.extend_from_slice(&(7 * 3600_i32).to_be_bytes()); // type 1 (+07:00)
        buf.push(0);
        buf.push(4);
        buf.extend_from_slice(b"MSK\0NOV\0");

        let parsed = parse_tzif(&buf);
        assert!(parsed.is_some());
        if let Some(tz) = parsed {
            assert_eq!(tz.offset_at(500), 3 * 3600);
            assert_eq!(tz.offset_at(1000), 7 * 3600);
            assert_eq!(tz.offset_at(2000), 7 * 3600);
        }
    }
}
