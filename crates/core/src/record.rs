//! Non-blocking dual-connection X11 `RECORD` XID lifecycle tracer (task `014`).
//!
//! Architecture:
//! - Strictly opt-in per `client_xid_base` so normal 1-second `XRes` polling adds zero overhead.
//! - Uses two independent `x11rb` connections (`TimedStream` + zero `unsafe`):
//!   1. `data_conn`: moved into a dedicated background thread executing `RecordEnableContext`
//!      and streaming `FROM_CLIENT` X11 request packets.
//!   2. `control_conn`: retained on [`RecordSession`] so [`RecordSession::stop`] (and `Drop`)
//!      can immediately issue `RecordDisableContext` + `RecordFreeContext` without blocking on
//!      the streaming reply, guaranteeing clean shutdown (< 200 ms) and zero leaked `MaxClients` slots.
//! - Tracks pre-existing resources explicitly (`FreedPreExisting`), enforces memory bounds
//!   (`DEFAULT_MAX_ACTIVE_XIDS = 100_000`, `DEFAULT_MAX_TRACE_EVENTS = 10_000`), and exposes a
//!   newest-first event feed plus age-sorted unfreed XIDs.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::record::{ConnectionExt as _, Context, ElementHeader, Range, Range16, Range8};
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::backend::{connect_timed_x11, TimedStream};
use crate::error::InspectorError;
use crate::model::{format_client_id, ConnectionTarget, ResourceKind, TraceSummary};
use crate::time::{current_unix_secs, format_local_timestamp};

/// Maximum number of simultaneously tracked live (unfreed) XIDs.
pub const DEFAULT_MAX_ACTIVE_XIDS: usize = 100_000;

/// Maximum number of recent `Create*`/`Free*` events kept in the ring buffer (newest-first).
pub const DEFAULT_MAX_TRACE_EVENTS: usize = 10_000;

/// Short poll timeout on `DataConnection` so shutdown checks stay responsive even on idle servers.
pub const DEFAULT_RECORD_DATA_IO_TIMEOUT: Duration = Duration::from_millis(120);

/// `RECORD` reply category constants (X Record Extension Protocol v1.13).
pub const RECORD_CATEGORY_FROM_SERVER: u8 = 0;
pub const RECORD_CATEGORY_FROM_CLIENT: u8 = 1;
pub const RECORD_CATEGORY_CLIENT_STARTED: u8 = 2;
pub const RECORD_CATEGORY_CLIENT_DIED: u8 = 3;
pub const RECORD_CATEGORY_START_OF_DATA: u8 = 4;
pub const RECORD_CATEGORY_END_OF_DATA: u8 = 5;

/// Core X11 major opcodes decoded by this tracer.
pub const OPCODE_CREATE_WINDOW: u8 = 1;
pub const OPCODE_DESTROY_WINDOW: u8 = 4;
pub const OPCODE_CREATE_PIXMAP: u8 = 53;
pub const OPCODE_FREE_PIXMAP: u8 = 54;
pub const OPCODE_CREATE_GC: u8 = 55;
pub const OPCODE_FREE_GC: u8 = 60;
pub const OPCODE_CREATE_COLORMAP: u8 = 78;
pub const OPCODE_FREE_COLORMAP: u8 = 79;
pub const OPCODE_CREATE_CURSOR: u8 = 93;
pub const OPCODE_CREATE_GLYPH_CURSOR: u8 = 94;
pub const OPCODE_FREE_CURSOR: u8 = 95;

/// `RENDER` extension minor opcodes.
pub const RENDER_MINOR_CREATE_PICTURE: u8 = 4;
pub const RENDER_MINOR_FREE_PICTURE: u8 = 7;
pub const RENDER_MINOR_CREATE_GLYPH_SET: u8 = 17;
pub const RENDER_MINOR_FREE_GLYPH_SET: u8 = 19;
pub const RENDER_MINOR_CREATE_CURSOR: u8 = 27;
pub const RENDER_MINOR_CREATE_ANIM_CURSOR: u8 = 31;

/// `MIT-SHM` extension minor opcodes.
pub const SHM_MINOR_ATTACH: u8 = 1;
pub const SHM_MINOR_DETACH: u8 = 2;
pub const SHM_MINOR_CREATE_PIXMAP: u8 = 5;
pub const SHM_MINOR_ATTACH_FD: u8 = 6;

/// Dynamically resolved X11 extension major opcodes for the connected server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtensionOpcodes {
    pub render_major: Option<u8>,
    pub shm_major: Option<u8>,
}

/// Decoded lifecycle operation from a single X11 client request packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XidRequestOp {
    Create {
        resource_kind: ResourceKind,
        request_name: &'static str,
        xid: u32,
    },
    Free {
        resource_kind: ResourceKind,
        request_name: &'static str,
        xid: u32,
    },
}

impl XidRequestOp {
    /// Returns the XID targeted by this request.
    #[must_use]
    pub const fn xid(&self) -> u32 {
        match self {
            Self::Create { xid, .. } | Self::Free { xid, .. } => *xid,
        }
    }

    /// Returns the resource kind associated with this request.
    #[must_use]
    pub fn resource_kind(&self) -> &ResourceKind {
        match self {
            Self::Create { resource_kind, .. } | Self::Free { resource_kind, .. } => resource_kind,
        }
    }

    /// Returns the protocol request name.
    #[must_use]
    pub const fn request_name(&self) -> &'static str {
        match self {
            Self::Create { request_name, .. } | Self::Free { request_name, .. } => request_name,
        }
    }
}

/// Lifecycle state of an active tracked XID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackedXidStatus {
    Live,
    UnfreedAfterExit,
}

impl TrackedXidStatus {
    /// Short display label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::UnfreedAfterExit => "UnfreedAfterExit",
        }
    }
}

/// Active (currently unfreed) XID created while `RECORD` tracing was active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedXidEntry {
    pub xid: u32,
    pub resource_kind: ResourceKind,
    pub request_name: &'static str,
    pub created_at_unix: u64,
    pub created_at_display: String,
    pub age_secs: u64,
    pub status: TrackedXidStatus,
}

/// Classification of an entry in the live XID request feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceEventKind {
    Created,
    Freed,
    /// `Free*` arrived for an XID that already existed before `Tracked since`.
    FreedPreExisting,
    /// A `Create*` event was dropped from the active map because `max_active_xids` was reached.
    OverflowDropped,
}

impl TraceEventKind {
    /// Short display label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "Create",
            Self::Freed => "Free",
            Self::FreedPreExisting => "FreedPreExisting",
            Self::OverflowDropped => "Overflow",
        }
    }
}

/// Single event stored in the newest-first `RECORD` ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceEventEntry {
    pub seq: u64,
    pub timestamp_unix: u64,
    pub timestamp_display: String,
    pub request_name: &'static str,
    pub resource_kind: ResourceKind,
    pub xid: u32,
    pub kind: TraceEventKind,
}

/// Read-only point-in-time snapshot of a `RECORD` tracing session for UI/CLI/export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordTraceSnapshot {
    pub client_id: u32,
    pub running: bool,
    pub tracked_since_unix: u64,
    pub tracked_since: String,
    pub total_events: u64,
    pub created_count: u64,
    pub freed_count: u64,
    pub freed_pre_existing_count: u64,
    pub overflow_dropped_count: u64,
    pub malformed_packets_count: u64,
    /// Active unfreed XIDs sorted by `age_secs` descending, then `xid` ascending.
    pub active_xids: Vec<TrackedXidEntry>,
    /// Recent events ordered strictly **newest-first**.
    pub events: Vec<TraceEventEntry>,
    /// Non-fatal reason why tracing stopped or could not start (e.g. `RECORD` disabled).
    pub error: Option<String>,
}

impl RecordTraceSnapshot {
    /// Builds a compact [`TraceSummary`] suitable for embedding in reports and `AppDetailedSnapshot`.
    #[must_use]
    pub fn to_trace_summary(&self) -> TraceSummary {
        let note = if let Some(ref err) = self.error {
            Some(err.clone())
        } else {
            Some(format!(
                "Tracked since {} | created={} freed={} pre_existing={} overflow={} malformed={}",
                self.tracked_since,
                self.created_count,
                self.freed_count,
                self.freed_pre_existing_count,
                self.overflow_dropped_count,
                self.malformed_packets_count,
            ))
        };
        TraceSummary {
            enabled: self.running || self.total_events > 0,
            active_tracked_xids: self.active_xids.len(),
            total_events: self.total_events,
            note,
        }
    }

    /// Formats a concise multi-line summary block for `.txt` / report exports.
    #[must_use]
    pub fn format_export_summary(&self, max_unfreed_lines: usize) -> String {
        let mut out = format!(
            "RECORD XID Trace (client {})\n  Status: {} | Tracked since: {}\n  Events: {} (created={}, freed={}, freed_pre_existing={}, overflow_dropped={}, malformed={})\n  Active unfreed XIDs: {}\n",
            format_client_id(self.client_id),
            if self.running { "running" } else { "stopped" },
            self.tracked_since,
            self.total_events,
            self.created_count,
            self.freed_count,
            self.freed_pre_existing_count,
            self.overflow_dropped_count,
            self.malformed_packets_count,
            self.active_xids.len(),
        );
        if let Some(ref err) = self.error {
            out.push_str("  Note: ");
            out.push_str(err);
            out.push('\n');
        }
        for entry in self.active_xids.iter().take(max_unfreed_lines) {
            out.push_str(&format!(
                "    - {}  {:<12} {:<22} created={} age={}s [{}]\n",
                format_client_id(entry.xid),
                entry.resource_kind.as_str(),
                entry.request_name,
                entry.created_at_display,
                entry.age_secs,
                entry.status.as_str(),
            ));
        }
        if self.active_xids.len() > max_unfreed_lines {
            out.push_str(&format!(
                "    ... and {} more unfreed XIDs\n",
                self.active_xids.len() - max_unfreed_lines
            ));
        }
        out
    }
}

/// Pure in-memory tracker enforcing caps, pre-existing semantics, and newest-first ordering.
#[derive(Debug)]
pub struct XidTraceState {
    client_id: u32,
    tracked_since_unix: u64,
    tracked_since: String,
    max_active_xids: usize,
    max_events: usize,
    next_seq: u64,
    total_events: u64,
    created_count: u64,
    freed_count: u64,
    freed_pre_existing_count: u64,
    overflow_dropped_count: u64,
    malformed_packets_count: u64,
    active: HashMap<u32, TrackedXidEntry>,
    events: VecDeque<TraceEventEntry>,
}

impl XidTraceState {
    /// Creates a new tracker anchored at `tracked_since_unix`.
    #[must_use]
    pub fn new(
        client_id: u32,
        tracked_since_unix: u64,
        max_active_xids: usize,
        max_events: usize,
    ) -> Self {
        Self {
            client_id,
            tracked_since_unix,
            tracked_since: format_local_timestamp(tracked_since_unix, 0),
            max_active_xids,
            max_events,
            next_seq: 1,
            total_events: 0,
            created_count: 0,
            freed_count: 0,
            freed_pre_existing_count: 0,
            overflow_dropped_count: 0,
            malformed_packets_count: 0,
            active: HashMap::new(),
            events: VecDeque::new(),
        }
    }

    /// Updates the display string for `tracked_since` (e.g. with local UTC offset).
    pub fn set_tracked_since_display(&mut self, display: String) {
        self.tracked_since = display;
    }

    /// Records malformed/truncated packets encountered while decoding a `RECORD` payload.
    pub fn add_malformed(&mut self, count: u64) {
        self.malformed_packets_count = self.malformed_packets_count.saturating_add(count);
    }

    /// Applies a decoded [`XidRequestOp`] at timestamp `now_unix`.
    pub fn apply_op(&mut self, op: XidRequestOp, now_unix: u64, now_display: &str) {
        self.total_events = self.total_events.saturating_add(1);
        match op {
            XidRequestOp::Create {
                resource_kind,
                request_name,
                xid,
            } => {
                if !self.active.contains_key(&xid) && self.active.len() >= self.max_active_xids {
                    self.overflow_dropped_count = self.overflow_dropped_count.saturating_add(1);
                    self.push_event(
                        now_unix,
                        now_display,
                        request_name,
                        resource_kind,
                        xid,
                        TraceEventKind::OverflowDropped,
                    );
                    return;
                }
                self.created_count = self.created_count.saturating_add(1);
                self.active.insert(
                    xid,
                    TrackedXidEntry {
                        xid,
                        resource_kind: resource_kind.clone(),
                        request_name,
                        created_at_unix: now_unix,
                        created_at_display: now_display.to_owned(),
                        age_secs: 0,
                        status: TrackedXidStatus::Live,
                    },
                );
                self.push_event(
                    now_unix,
                    now_display,
                    request_name,
                    resource_kind,
                    xid,
                    TraceEventKind::Created,
                );
            }
            XidRequestOp::Free {
                resource_kind,
                request_name,
                xid,
            } => {
                let kind = if self.active.remove(&xid).is_some() {
                    self.freed_count = self.freed_count.saturating_add(1);
                    TraceEventKind::Freed
                } else {
                    // Never underflow: resource existed prior to `Tracked since`.
                    self.freed_pre_existing_count = self.freed_pre_existing_count.saturating_add(1);
                    TraceEventKind::FreedPreExisting
                };
                self.push_event(
                    now_unix,
                    now_display,
                    request_name,
                    resource_kind,
                    xid,
                    kind,
                );
            }
        }
    }

    /// Marks every remaining live XID as [`TrackedXidStatus::UnfreedAfterExit`].
    pub fn mark_client_exited(&mut self) {
        for entry in self.active.values_mut() {
            entry.status = TrackedXidStatus::UnfreedAfterExit;
        }
    }

    /// Produces a cloned snapshot with `age_secs` refreshed and active XIDs sorted oldest-first.
    #[must_use]
    pub fn snapshot(
        &self,
        now_unix: u64,
        running: bool,
        error: Option<String>,
    ) -> RecordTraceSnapshot {
        let mut active_xids: Vec<TrackedXidEntry> = self
            .active
            .values()
            .cloned()
            .map(|mut e| {
                e.age_secs = now_unix.saturating_sub(e.created_at_unix);
                e
            })
            .collect();
        active_xids.sort_by(|a, b| b.age_secs.cmp(&a.age_secs).then_with(|| a.xid.cmp(&b.xid)));

        RecordTraceSnapshot {
            client_id: self.client_id,
            running,
            tracked_since_unix: self.tracked_since_unix,
            tracked_since: self.tracked_since.clone(),
            total_events: self.total_events,
            created_count: self.created_count,
            freed_count: self.freed_count,
            freed_pre_existing_count: self.freed_pre_existing_count,
            overflow_dropped_count: self.overflow_dropped_count,
            malformed_packets_count: self.malformed_packets_count,
            active_xids,
            events: self.events.iter().cloned().collect(),
            error,
        }
    }

    fn push_event(
        &mut self,
        timestamp_unix: u64,
        timestamp_display: &str,
        request_name: &'static str,
        resource_kind: ResourceKind,
        xid: u32,
        kind: TraceEventKind,
    ) {
        if self.max_events == 0 {
            return;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        while self.events.len() >= self.max_events {
            self.events.pop_back();
        }
        self.events.push_front(TraceEventEntry {
            seq,
            timestamp_unix,
            timestamp_display: timestamp_display.to_owned(),
            request_name,
            resource_kind,
            xid,
            kind,
        });
    }
}

#[inline]
fn read_u16(data: &[u8], offset: usize, lsb_first: bool) -> Option<u16> {
    let bytes: [u8; 2] = data.get(offset..offset + 2)?.try_into().ok()?;
    Some(if lsb_first {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    })
}

#[inline]
fn read_u32(data: &[u8], offset: usize, lsb_first: bool) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(if lsb_first {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

/// Returns `(header_len_bytes, declared_packet_len_bytes)` for a single X11 client request.
///
/// Handles both standard 4-byte headers and `BIG-REQUESTS` 8-byte headers (where `u16 length == 0`).
/// Returns `None` when the buffer is truncated or declares a zero/overflowing length.
#[must_use]
pub fn parse_x11_request_frame(data: &[u8], lsb_first: bool) -> Option<(usize, usize)> {
    let len_words_u16 = read_u16(data, 2, lsb_first)?;
    let (hdr_len, len_words) = if len_words_u16 == 0 {
        let big = read_u32(data, 4, lsb_first)?;
        if big < 2 {
            return None;
        }
        (8usize, usize::try_from(big).ok()?)
    } else {
        (4usize, usize::from(len_words_u16))
    };
    let pkt_bytes = len_words.checked_mul(4)?;
    if pkt_bytes < hdr_len || data.len() < pkt_bytes {
        return None;
    }
    Some((hdr_len, pkt_bytes))
}

/// Decodes a single complete X11 client request packet using LSB-first wire order.
#[must_use]
pub fn decode_x11_request_packet(data: &[u8], opcodes: ExtensionOpcodes) -> Option<XidRequestOp> {
    decode_x11_request_packet_with_endian(data, opcodes, true)
}

/// Decodes a single complete X11 client request packet with explicit byte order.
#[must_use]
pub fn decode_x11_request_packet_with_endian(
    data: &[u8],
    opcodes: ExtensionOpcodes,
    lsb_first: bool,
) -> Option<XidRequestOp> {
    let (hdr_len, _pkt_bytes) = parse_x11_request_frame(data, lsb_first)?;
    let major = *data.first()?;
    let minor = *data.get(1)?;
    let first_xid = || read_u32(data, hdr_len, lsb_first);

    match major {
        OPCODE_CREATE_WINDOW => Some(XidRequestOp::Create {
            resource_kind: ResourceKind::Window,
            request_name: "CreateWindow",
            xid: first_xid()?,
        }),
        OPCODE_DESTROY_WINDOW => Some(XidRequestOp::Free {
            resource_kind: ResourceKind::Window,
            request_name: "DestroyWindow",
            xid: first_xid()?,
        }),
        OPCODE_CREATE_PIXMAP => Some(XidRequestOp::Create {
            resource_kind: ResourceKind::Pixmap,
            request_name: "CreatePixmap",
            xid: first_xid()?,
        }),
        OPCODE_FREE_PIXMAP => Some(XidRequestOp::Free {
            resource_kind: ResourceKind::Pixmap,
            request_name: "FreePixmap",
            xid: first_xid()?,
        }),
        OPCODE_CREATE_GC => Some(XidRequestOp::Create {
            resource_kind: ResourceKind::Gc,
            request_name: "CreateGC",
            xid: first_xid()?,
        }),
        OPCODE_FREE_GC => Some(XidRequestOp::Free {
            resource_kind: ResourceKind::Gc,
            request_name: "FreeGC",
            xid: first_xid()?,
        }),
        OPCODE_CREATE_COLORMAP => Some(XidRequestOp::Create {
            resource_kind: ResourceKind::Colormap,
            request_name: "CreateColormap",
            xid: first_xid()?,
        }),
        OPCODE_FREE_COLORMAP => Some(XidRequestOp::Free {
            resource_kind: ResourceKind::Colormap,
            request_name: "FreeColormap",
            xid: first_xid()?,
        }),
        OPCODE_CREATE_CURSOR => Some(XidRequestOp::Create {
            resource_kind: ResourceKind::Cursor,
            request_name: "CreateCursor",
            xid: first_xid()?,
        }),
        OPCODE_CREATE_GLYPH_CURSOR => Some(XidRequestOp::Create {
            resource_kind: ResourceKind::Cursor,
            request_name: "CreateGlyphCursor",
            xid: first_xid()?,
        }),
        OPCODE_FREE_CURSOR => Some(XidRequestOp::Free {
            resource_kind: ResourceKind::Cursor,
            request_name: "FreeCursor",
            xid: first_xid()?,
        }),
        _ if opcodes.render_major == Some(major) => match minor {
            RENDER_MINOR_CREATE_PICTURE => Some(XidRequestOp::Create {
                resource_kind: ResourceKind::Picture,
                request_name: "RenderCreatePicture",
                xid: first_xid()?,
            }),
            RENDER_MINOR_FREE_PICTURE => Some(XidRequestOp::Free {
                resource_kind: ResourceKind::Picture,
                request_name: "RenderFreePicture",
                xid: first_xid()?,
            }),
            RENDER_MINOR_CREATE_GLYPH_SET => Some(XidRequestOp::Create {
                resource_kind: ResourceKind::GlyphSet,
                request_name: "RenderCreateGlyphSet",
                xid: first_xid()?,
            }),
            RENDER_MINOR_FREE_GLYPH_SET => Some(XidRequestOp::Free {
                resource_kind: ResourceKind::GlyphSet,
                request_name: "RenderFreeGlyphSet",
                xid: first_xid()?,
            }),
            RENDER_MINOR_CREATE_CURSOR => Some(XidRequestOp::Create {
                resource_kind: ResourceKind::Cursor,
                request_name: "RenderCreateCursor",
                xid: first_xid()?,
            }),
            RENDER_MINOR_CREATE_ANIM_CURSOR => Some(XidRequestOp::Create {
                resource_kind: ResourceKind::Cursor,
                request_name: "RenderCreateAnimCursor",
                xid: first_xid()?,
            }),
            _ => None,
        },
        _ if opcodes.shm_major == Some(major) => match minor {
            SHM_MINOR_ATTACH => Some(XidRequestOp::Create {
                resource_kind: ResourceKind::ShmSeg,
                request_name: "ShmAttach",
                xid: first_xid()?,
            }),
            SHM_MINOR_DETACH => Some(XidRequestOp::Free {
                resource_kind: ResourceKind::ShmSeg,
                request_name: "ShmDetach",
                xid: first_xid()?,
            }),
            SHM_MINOR_CREATE_PIXMAP => Some(XidRequestOp::Create {
                resource_kind: ResourceKind::Pixmap,
                request_name: "ShmCreatePixmap",
                xid: first_xid()?,
            }),
            SHM_MINOR_ATTACH_FD => Some(XidRequestOp::Create {
                resource_kind: ResourceKind::ShmSeg,
                request_name: "ShmAttachFd",
                xid: first_xid()?,
            }),
            _ => None,
        },
        _ => None,
    }
}

/// Decodes one or more concatenated X11 client request packets from a `RECORD` payload buffer.
///
/// Returns `(decoded_ops, malformed_packet_count)`.
#[must_use]
pub fn decode_x11_request_stream(
    data: &[u8],
    opcodes: ExtensionOpcodes,
    lsb_first: bool,
) -> (Vec<XidRequestOp>, u64) {
    let mut ops = Vec::new();
    let mut malformed = 0u64;
    let mut offset = 0usize;

    while offset < data.len() {
        let slice = &data[offset..];
        let Some((_hdr_len, pkt_bytes)) = parse_x11_request_frame(slice, lsb_first) else {
            malformed = malformed.saturating_add(1);
            break;
        };
        if let Some(op) =
            decode_x11_request_packet_with_endian(&slice[..pkt_bytes], opcodes, lsb_first)
        {
            ops.push(op);
        }
        offset = offset.saturating_add(pkt_bytes);
    }

    (ops, malformed)
}

/// Queries dynamic major opcodes for `RENDER` and `MIT-SHM` on `conn`.
#[must_use]
pub(crate) fn query_extension_opcodes(conn: &RustConnection<TimedStream>) -> ExtensionOpcodes {
    let render_major = conn
        .query_extension(b"RENDER")
        .ok()
        .and_then(|c| c.reply().ok())
        .filter(|r| r.present)
        .map(|r| r.major_opcode);
    let shm_major = conn
        .query_extension(b"MIT-SHM")
        .ok()
        .and_then(|c| c.reply().ok())
        .filter(|r| r.present)
        .map(|r| r.major_opcode);
    ExtensionOpcodes {
        render_major,
        shm_major,
    }
}

fn empty_range8() -> Range8 {
    Range8 { first: 0, last: 0 }
}

fn empty_range16() -> Range16 {
    Range16 { first: 0, last: 0 }
}

fn build_record_ranges(opcodes: ExtensionOpcodes) -> Vec<Range> {
    let mut ranges = vec![Range {
        core_requests: Range8 {
            first: 1,
            last: 127,
        },
        core_replies: empty_range8(),
        ext_requests: x11rb::protocol::record::ExtRange {
            major: empty_range8(),
            minor: empty_range16(),
        },
        ext_replies: x11rb::protocol::record::ExtRange {
            major: empty_range8(),
            minor: empty_range16(),
        },
        delivered_events: empty_range8(),
        device_events: empty_range8(),
        errors: empty_range8(),
        client_started: false,
        client_died: true,
    }];

    for ext_major in [opcodes.render_major, opcodes.shm_major]
        .into_iter()
        .flatten()
    {
        ranges.push(Range {
            core_requests: empty_range8(),
            core_replies: empty_range8(),
            ext_requests: x11rb::protocol::record::ExtRange {
                major: Range8 {
                    first: ext_major,
                    last: ext_major,
                },
                minor: Range16 { first: 0, last: 40 },
            },
            ext_replies: x11rb::protocol::record::ExtRange {
                major: empty_range8(),
                minor: empty_range16(),
            },
            delivered_events: empty_range8(),
            device_events: empty_range8(),
            errors: empty_range8(),
            client_started: false,
            client_died: false,
        });
    }

    ranges
}

/// Active dual-connection X11 `RECORD` tracer scoped to a single client `XID` base.
///
/// Calling [`Self::stop`] or dropping the value immediately sends `RecordDisableContext` and
/// `RecordFreeContext` over the separate `control_conn` and joins the reader thread cleanly.
pub struct RecordSession {
    client_id: u32,
    context: Context,
    control_conn: Option<RustConnection<TimedStream>>,
    stop_flag: Arc<AtomicBool>,
    running_flag: Arc<AtomicBool>,
    error_slot: Arc<Mutex<Option<String>>>,
    state: Arc<Mutex<XidTraceState>>,
    reader_thread: Option<JoinHandle<()>>,
}

impl RecordSession {
    /// Starts a non-blocking dual-connection `RECORD` trace for `client_id`.
    ///
    /// Returns an explicit [`InspectorError`] when the `RECORD` extension is unavailable or
    /// rejected by server security policy (XACE / PARSEC / `Xvnc`).
    pub fn start(target: &ConnectionTarget, client_id: u32) -> Result<Self, InspectorError> {
        let display_label = target.display_label();

        let control_target = ConnectionTarget {
            io_timeout: target.io_timeout.min(Duration::from_secs(2)),
            ..target.clone()
        };
        let (control_conn, _, _) = connect_timed_x11(&control_target)?;

        // Verify RECORD extension availability on the server.
        let rec_ext = control_conn
            .query_extension(b"RECORD")
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| r.present);
        if rec_ext.is_none() {
            return Err(InspectorError::UnexpectedProtocolState {
                target: display_label.clone(),
                context: "X11 RECORD extension".to_owned(),
                detail: "RECORD extension is disabled or unavailable on this display server (e.g. Xvnc or XACE/PARSEC policy)".to_owned(),
            });
        }

        let opcodes = query_extension_opcodes(&control_conn);

        // Negotiate RECORD version.
        let _ver = control_conn
            .record_query_version(1, 13)
            .map_err(|e| InspectorError::UnexpectedProtocolState {
                target: display_label.clone(),
                context: "record_query_version".to_owned(),
                detail: e.to_string(),
            })?
            .reply()
            .map_err(|e| InspectorError::UnexpectedProtocolState {
                target: display_label.clone(),
                context: "record_query_version reply".to_owned(),
                detail: e.to_string(),
            })?;

        let context =
            control_conn
                .generate_id()
                .map_err(|e| InspectorError::UnexpectedProtocolState {
                    target: display_label.clone(),
                    context: "record generate_id".to_owned(),
                    detail: e.to_string(),
                })?;

        let ranges = build_record_ranges(opcodes);
        let client_specs = [client_id];
        control_conn
            .record_create_context(context, ElementHeader::default(), &client_specs, &ranges)
            .map_err(|e| InspectorError::UnexpectedProtocolState {
                target: display_label.clone(),
                context: "record_create_context".to_owned(),
                detail: e.to_string(),
            })?
            .check()
            .map_err(|e| InspectorError::UnexpectedProtocolState {
                target: display_label.clone(),
                context: "record_create_context check".to_owned(),
                detail: e.to_string(),
            })?;
        control_conn
            .flush()
            .map_err(|e| InspectorError::UnexpectedProtocolState {
                target: display_label.clone(),
                context: "record flush".to_owned(),
                detail: e.to_string(),
            })?;

        // Open independent DataConnection with a short poll timeout for snappy shutdown.
        let data_target = ConnectionTarget {
            io_timeout: DEFAULT_RECORD_DATA_IO_TIMEOUT,
            ..target.clone()
        };
        let (data_conn, _, _) = match connect_timed_x11(&data_target) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = control_conn.record_free_context(context);
                let _ = control_conn.flush();
                return Err(err);
            }
        };

        let now_unix = current_unix_secs();
        let mut init_state = XidTraceState::new(
            client_id,
            now_unix,
            DEFAULT_MAX_ACTIVE_XIDS,
            DEFAULT_MAX_TRACE_EVENTS,
        );
        init_state
            .set_tracked_since_display(crate::time::current_local_timestamp().local_formatted);

        let state = Arc::new(Mutex::new(init_state));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let running_flag = Arc::new(AtomicBool::new(true));
        let error_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop_flag);
        let thread_running = Arc::clone(&running_flag);
        let thread_error = Arc::clone(&error_slot);

        let reader_thread = thread::Builder::new()
            .name(format!("record-{client_id:08x}"))
            .spawn(move || {
                let cookie = match data_conn.record_enable_context(context) {
                    Ok(c) => c,
                    Err(err) => {
                        if let Ok(mut guard) = thread_error.lock() {
                            *guard = Some(format!("RecordEnableContext failed: {err}"));
                        }
                        thread_running.store(false, Ordering::Release);
                        return;
                    }
                };
                if let Err(err) = data_conn.flush() {
                    if let Ok(mut guard) = thread_error.lock() {
                        *guard = Some(format!("DataConnection flush failed: {err}"));
                    }
                    thread_running.store(false, Ordering::Release);
                    return;
                }

                for reply_res in cookie {
                    if thread_stop.load(Ordering::Acquire) {
                        break;
                    }
                    match reply_res {
                        Ok(reply) => match reply.category {
                            RECORD_CATEGORY_FROM_CLIENT => {
                                let lsb_first = !reply.client_swapped;
                                let (ops, malformed) =
                                    decode_x11_request_stream(&reply.data, opcodes, lsb_first);
                                if !ops.is_empty() || malformed > 0 {
                                    let now_u = current_unix_secs();
                                    let now_d =
                                        crate::time::current_local_timestamp().local_formatted;
                                    if let Ok(mut st) = thread_state.lock() {
                                        if malformed > 0 {
                                            st.add_malformed(malformed);
                                        }
                                        for op in ops {
                                            st.apply_op(op, now_u, &now_d);
                                        }
                                    }
                                }
                            }
                            RECORD_CATEGORY_CLIENT_DIED => {
                                if let Ok(mut st) = thread_state.lock() {
                                    st.mark_client_exited();
                                }
                            }
                            RECORD_CATEGORY_END_OF_DATA => {
                                break;
                            }
                            _ => {}
                        },
                        Err(err) => {
                            if thread_stop.load(Ordering::Acquire) {
                                break;
                            }
                            let msg = err.to_string();
                            // Short poll timeouts on an idle X11 server are expected; keep running.
                            if msg.contains("TimedOut") || msg.contains("timed out") {
                                continue;
                            }
                            if let Ok(mut guard) = thread_error.lock() {
                                *guard = Some(format!("RECORD stream closed: {msg}"));
                            }
                            break;
                        }
                    }
                }
                thread_running.store(false, Ordering::Release);
            })
            .map_err(|err| {
                let _ = control_conn.record_free_context(context);
                let _ = control_conn.flush();
                InspectorError::UnexpectedProtocolState {
                    target: display_label,
                    context: "spawn record reader thread".to_owned(),
                    detail: err.to_string(),
                }
            })?;

        Ok(Self {
            client_id,
            context,
            control_conn: Some(control_conn),
            stop_flag,
            running_flag,
            error_slot,
            state,
            reader_thread: Some(reader_thread),
        })
    }

    /// Returns the client XID base being traced.
    #[must_use]
    pub const fn client_id(&self) -> u32 {
        self.client_id
    }

    /// Returns `true` while the background reader thread is active.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running_flag.load(Ordering::Acquire)
    }

    /// Takes a thread-safe point-in-time snapshot of tracked unfreed XIDs and recent events.
    #[must_use]
    pub fn snapshot(&self) -> RecordTraceSnapshot {
        let now_unix = current_unix_secs();
        let running = self.is_running();
        let err = self.error_slot.lock().ok().and_then(|g| g.clone());
        match self.state.lock() {
            Ok(st) => st.snapshot(now_unix, running, err),
            Err(_) => RecordTraceSnapshot {
                client_id: self.client_id,
                running,
                tracked_since_unix: now_unix,
                tracked_since: crate::time::current_local_timestamp().local_formatted,
                total_events: 0,
                created_count: 0,
                freed_count: 0,
                freed_pre_existing_count: 0,
                overflow_dropped_count: 0,
                malformed_packets_count: 0,
                active_xids: Vec::new(),
                events: Vec::new(),
                error: Some("RECORD trace state mutex poisoned".to_owned()),
            },
        }
    }

    /// Stops tracing via `ControlConnection` (`RecordDisableContext` + `RecordFreeContext`)
    /// and returns the elapsed shutdown duration.
    pub fn stop(&mut self) -> Duration {
        let start = Instant::now();
        self.stop_flag.store(true, Ordering::Release);

        if let Some(control) = self.control_conn.take() {
            let _ = control.record_disable_context(self.context);
            let _ = control.record_free_context(self.context);
            let _ = control.flush();
            drop(control);
        }

        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        self.running_flag.store(false, Ordering::Release);
        start.elapsed()
    }
}

impl std::fmt::Debug for RecordSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordSession")
            .field("client_id", &format_client_id(self.client_id))
            .field("running", &self.is_running())
            .finish()
    }
}

impl Drop for RecordSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_std_req(major: u8, minor: u8, xid: u32, extra_words: usize, lsb: bool) -> Vec<u8> {
        let words = 2 + extra_words;
        let mut buf = vec![0u8; words * 4];
        buf[0] = major;
        buf[1] = minor;
        let len_bytes = if lsb {
            (words as u16).to_le_bytes()
        } else {
            (words as u16).to_be_bytes()
        };
        buf[2..4].copy_from_slice(&len_bytes);
        let xid_bytes = if lsb {
            xid.to_le_bytes()
        } else {
            xid.to_be_bytes()
        };
        buf[4..8].copy_from_slice(&xid_bytes);
        buf
    }

    fn build_big_req(major: u8, minor: u8, xid: u32, extra_words: usize, lsb: bool) -> Vec<u8> {
        let words = 3 + extra_words;
        let mut buf = vec![0u8; words * 4];
        buf[0] = major;
        buf[1] = minor;
        buf[2..4].copy_from_slice(&0u16.to_ne_bytes());
        let len_bytes = if lsb {
            (words as u32).to_le_bytes()
        } else {
            (words as u32).to_be_bytes()
        };
        buf[4..8].copy_from_slice(&len_bytes);
        let xid_bytes = if lsb {
            xid.to_le_bytes()
        } else {
            xid.to_be_bytes()
        };
        buf[8..12].copy_from_slice(&xid_bytes);
        buf
    }

    #[test]
    fn decodes_core_create_and_free_requests() {
        let ops = ExtensionOpcodes::default();
        let pkt = build_std_req(OPCODE_CREATE_CURSOR, 0, 0x0380_001a, 6, true);
        assert_eq!(
            decode_x11_request_packet(&pkt, ops),
            Some(XidRequestOp::Create {
                resource_kind: ResourceKind::Cursor,
                request_name: "CreateCursor",
                xid: 0x0380_001a,
            })
        );

        let free_pkt = build_std_req(OPCODE_FREE_CURSOR, 0, 0x0380_001a, 0, true);
        assert_eq!(
            decode_x11_request_packet(&free_pkt, ops),
            Some(XidRequestOp::Free {
                resource_kind: ResourceKind::Cursor,
                request_name: "FreeCursor",
                xid: 0x0380_001a,
            })
        );

        let pix_pkt = build_std_req(OPCODE_CREATE_PIXMAP, 24, 0x0380_0020, 2, true);
        assert_eq!(
            decode_x11_request_packet(&pix_pkt, ops)
                .as_ref()
                .map(XidRequestOp::request_name),
            Some("CreatePixmap")
        );
    }

    #[test]
    fn decodes_big_requests_and_big_endian() {
        let ops = ExtensionOpcodes::default();
        let big = build_big_req(OPCODE_CREATE_WINDOW, 24, 0x0400_0001, 5, true);
        assert_eq!(
            decode_x11_request_packet(&big, ops),
            Some(XidRequestOp::Create {
                resource_kind: ResourceKind::Window,
                request_name: "CreateWindow",
                xid: 0x0400_0001,
            })
        );

        let be_pkt = build_std_req(OPCODE_CREATE_GC, 0, 0x0400_0002, 2, false);
        assert_eq!(
            decode_x11_request_packet_with_endian(&be_pkt, ops, false),
            Some(XidRequestOp::Create {
                resource_kind: ResourceKind::Gc,
                request_name: "CreateGC",
                xid: 0x0400_0002,
            })
        );
    }

    #[test]
    fn decodes_dynamic_render_and_shm_opcodes() {
        let opcodes = ExtensionOpcodes {
            render_major: Some(139),
            shm_major: Some(130),
        };
        let rc = build_std_req(139, RENDER_MINOR_CREATE_CURSOR, 0x0380_001b, 2, true);
        assert_eq!(
            decode_x11_request_packet(&rc, opcodes)
                .as_ref()
                .map(XidRequestOp::request_name),
            Some("RenderCreateCursor")
        );
        let rp = build_std_req(139, RENDER_MINOR_CREATE_PICTURE, 0x0380_001c, 3, true);
        assert_eq!(
            decode_x11_request_packet(&rp, opcodes)
                .as_ref()
                .map(XidRequestOp::request_name),
            Some("RenderCreatePicture")
        );
        let sa = build_std_req(130, SHM_MINOR_ATTACH, 0x0380_001d, 2, true);
        assert_eq!(
            decode_x11_request_packet(&sa, opcodes)
                .as_ref()
                .map(XidRequestOp::request_name),
            Some("ShmAttach")
        );
        let sp = build_std_req(130, SHM_MINOR_CREATE_PIXMAP, 0x0380_001e, 4, true);
        assert_eq!(
            decode_x11_request_packet(&sp, opcodes)
                .as_ref()
                .map(XidRequestOp::request_name),
            Some("ShmCreatePixmap")
        );
    }

    #[test]
    fn rejects_truncated_and_malformed_packets() {
        let ops = ExtensionOpcodes::default();
        assert_eq!(decode_x11_request_packet(&[], ops), None);
        assert_eq!(decode_x11_request_packet(&[1, 0], ops), None);
        // Declares 4 words (16 bytes) but provides only 8 bytes.
        let truncated = [OPCODE_CREATE_CURSOR, 0, 4, 0, 0x1a, 0x00, 0x80, 0x03];
        assert_eq!(decode_x11_request_packet(&truncated, ops), None);

        let mut stream = build_std_req(OPCODE_CREATE_GC, 0, 0x0100_0001, 0, true);
        stream.extend_from_slice(&truncated);
        let (decoded, malformed) = decode_x11_request_stream(&stream, ops, true);
        assert_eq!(decoded.len(), 1);
        assert_eq!(malformed, 1);
    }

    #[test]
    fn tracker_handles_pre_existing_and_caps_and_ordering() {
        let mut st = XidTraceState::new(0x0380_0000, 1000, 2, 3);
        st.apply_op(
            XidRequestOp::Free {
                resource_kind: ResourceKind::Cursor,
                request_name: "FreeCursor",
                xid: 0x0380_0001,
            },
            1001,
            "2026-01-01 00:00:01",
        );
        st.apply_op(
            XidRequestOp::Create {
                resource_kind: ResourceKind::Cursor,
                request_name: "CreateCursor",
                xid: 0x0380_0010,
            },
            1002,
            "2026-01-01 00:00:02",
        );
        st.apply_op(
            XidRequestOp::Create {
                resource_kind: ResourceKind::Pixmap,
                request_name: "CreatePixmap",
                xid: 0x0380_0011,
            },
            1005,
            "2026-01-01 00:00:05",
        );
        // Exceeds max_active_xids = 2
        st.apply_op(
            XidRequestOp::Create {
                resource_kind: ResourceKind::Gc,
                request_name: "CreateGC",
                xid: 0x0380_0012,
            },
            1006,
            "2026-01-01 00:00:06",
        );

        let snap = st.snapshot(1012, true, None);
        assert_eq!(snap.freed_pre_existing_count, 1);
        assert_eq!(snap.overflow_dropped_count, 1);
        assert_eq!(snap.active_xids.len(), 2);
        // Sorted oldest-first by age_secs desc
        assert_eq!(snap.active_xids[0].xid, 0x0380_0010);
        assert_eq!(snap.active_xids[0].age_secs, 10);
        assert_eq!(snap.active_xids[1].xid, 0x0380_0011);
        assert_eq!(snap.active_xids[1].age_secs, 7);
        // Events ring capped at 3 and newest-first
        assert_eq!(snap.events.len(), 3);
        assert_eq!(snap.events[0].kind, TraceEventKind::OverflowDropped);
        assert_eq!(snap.events[1].xid, 0x0380_0011);
        assert_eq!(snap.events[2].xid, 0x0380_0010);
    }
}
