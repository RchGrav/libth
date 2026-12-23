//! Section 6 `PNSTRM01` bidirectional PTY wire protocol & frame codec (v2.0).
//!
//! - 9-byte handshake: `"PNSTRM01"` (8 B) + `caps: u8`.
//! - Envelope: `tag: u8 | len: varint (LEB128) | payload[len]` (bounded to `1 MiB`).

use super::logical::{LineRecord, Osc8Table};
use super::mouse::MouseEvent;
use super::{get_varint, put_varint, MAGIC_STREAM, MAX_WIRE_PAYLOAD};
use crate::{Error, Result};

/// Handshake capability bits (`caps: u8`).
pub mod caps {
    pub const ROLE_CONTROL: u8 = 1 << 0;
    pub const WANT_MOUSE_OVERLAY: u8 = 1 << 1;
    pub const WANT_SUBBEAT: u8 = 1 << 2;
    pub const WANT_TIMED_FRAMES: u8 = 1 << 3;
    pub const WANT_CATCHUP: u8 = 1 << 4;
}

/// Wire frame tags.
pub mod tag {
    pub const DN_WELCOME: u8 = 0x01;
    pub const DN_FRAME: u8 = 0x02;
    pub const DN_DICT: u8 = 0x03;
    pub const DN_HISTORY: u8 = 0x04;
    pub const DN_EVENT: u8 = 0x05;
    pub const DN_SPOOL_CHUNK: u8 = 0x06;
    pub const DN_FRAG: u8 = 0x07;
    pub const DN_TIMED_FRAME: u8 = 0x08;

    pub const UP_TEXT: u8 = 0x20;
    pub const UP_KEY: u8 = 0x21;
    pub const UP_PASTE: u8 = 0x22;
    pub const UP_MOUSE: u8 = 0x30;

    pub const CTRL_RESIZE: u8 = 0x40;
    pub const CTRL_FOCUS: u8 = 0x41;
    pub const CTRL_SIGNAL: u8 = 0x42;
    pub const CTRL_SEEK: u8 = 0x43;
    pub const CTRL_HISTORY: u8 = 0x44;
    pub const CTRL_LIVE: u8 = 0x45;
    pub const CTRL_EXPORT: u8 = 0x46;
    pub const CTRL_SPOOL_ACK: u8 = 0x47;
    pub const CTRL_TOMBSTONE_REAP: u8 = 0x48;
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Press = 0,
    Repeat = 1,
    Release = 2,
}

impl KeyKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Press),
            1 => Some(Self::Repeat),
            2 => Some(Self::Release),
            _ => None,
        }
    }
}

pub mod key_code {
    pub const ENTER: u16 = 0x000d;
    pub const TAB: u16 = 0x0009;
    pub const BACKSPACE: u16 = 0x007f;
    pub const ESC: u16 = 0x001b;
    pub const UP: u16 = 0x0101;
    pub const DOWN: u16 = 0x0102;
    pub const RIGHT: u16 = 0x0103;
    pub const LEFT: u16 = 0x0104;
    pub const HOME: u16 = 0x0105;
    pub const END: u16 = 0x0106;
    pub const PAGE_UP: u16 = 0x0107;
    pub const PAGE_DOWN: u16 = 0x0108;
    pub const INSERT: u16 = 0x0109;
    pub const DELETE: u16 = 0x010a;
    pub const F1: u16 = 0x0201;
    pub const F12: u16 = 0x020c;
}

pub mod key_mod {
    pub const SHIFT: u8 = 1 << 0;
    pub const ALT: u8 = 1 << 1;
    pub const CTRL: u8 = 1 << 2;
    pub const SUPER: u8 = 1 << 3;
}

/// `DN_WELCOME` initial session snapshot metadata (20 bytes, v2.0 Split-Plane).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Welcome {
    pub rows: u16,
    pub cols: u16,
    pub term_modes: u16,
    pub h_spatial: u16,
    pub logical_lines: u64,
    pub epoch: u32,
}

impl Welcome {
    pub fn encode(&self) -> [u8; 20] {
        let mut out = [0u8; 20];
        out[0..2].copy_from_slice(&self.rows.to_le_bytes());
        out[2..4].copy_from_slice(&self.cols.to_le_bytes());
        out[4..6].copy_from_slice(&self.term_modes.to_le_bytes());
        out[6..8].copy_from_slice(&self.h_spatial.to_le_bytes());
        out[8..16].copy_from_slice(&self.logical_lines.to_le_bytes());
        out[16..20].copy_from_slice(&self.epoch.to_le_bytes());
        out
    }

    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 20 {
            return Err(Error::Corrupt);
        }
        Ok(Self {
            rows: u16::from_le_bytes([b[0], b[1]]),
            cols: u16::from_le_bytes([b[2], b[3]]),
            term_modes: u16::from_le_bytes([b[4], b[5]]),
            h_spatial: u16::from_le_bytes([b[6], b[7]]),
            logical_lines: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            epoch: u32::from_le_bytes(b[16..20].try_into().unwrap()),
        })
    }
}

/// Out-of-grid notifications on `DN_EVENT` (`0x05`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DnEvent {
    Bell,
    Title(String),
    Osc52Clipboard(Vec<u8>),
    ChildExit(i32),
    InputBackpressure(u16),
    ExportReady(String),
    ResizeOwner(bool),
}

impl DnEvent {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Bell => out.push(0),
            Self::Title(s) => { out.push(1); out.extend_from_slice(s.as_bytes()); }
            Self::Osc52Clipboard(b) => { out.push(2); out.extend_from_slice(b); }
            Self::ChildExit(code) => { out.push(3); out.extend_from_slice(&code.to_le_bytes()); }
            Self::InputBackpressure(queued) => { out.push(4); out.extend_from_slice(&queued.to_le_bytes()); }
            Self::ExportReady(path) => { out.push(5); out.extend_from_slice(path.as_bytes()); }
            Self::ResizeOwner(on) => { out.push(6); out.push(u8::from(*on)); }
        }
        out
    }

    pub fn decode(b: &[u8]) -> Result<Self> {
        let kind = *b.first().ok_or(Error::Corrupt)?;
        let rest = &b[1..];
        match kind {
            0 => Ok(Self::Bell),
            1 => Ok(Self::Title(std::str::from_utf8(rest).map_err(|_| Error::Corrupt)?.to_owned())),
            2 => Ok(Self::Osc52Clipboard(rest.to_vec())),
            3 if rest.len() == 4 => Ok(Self::ChildExit(i32::from_le_bytes(rest.try_into().unwrap()))),
            4 if rest.len() == 2 => Ok(Self::InputBackpressure(u16::from_le_bytes(rest.try_into().unwrap()))),
            5 => Ok(Self::ExportReady(std::str::from_utf8(rest).map_err(|_| Error::Corrupt)?.to_owned())),
            6 if rest.len() == 1 => Ok(Self::ResizeOwner(rest[0] != 0)),
            _ => Err(Error::Corrupt),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Html = 0,
    Raw = 1,
    Log = 2,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimedFrameKind {
    Live = 0,
    SeekPreview = 1,
    LiveResync = 2,
}

impl TimedFrameKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Live),
            1 => Some(Self::SeekPreview),
            2 => Some(Self::LiveResync),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireFrame {
    Welcome(Welcome),
    Frame(Vec<u8>),
    Dict(Vec<u8>),
    History(Vec<u8>),
    Event(DnEvent),
    TimedFrame {
        kind: TimedFrameKind,
        abs_tick: u64,
        snapshot_gen: u64,
        dict_bytes: Vec<u8>,
        frame_bytes: Vec<u8>,
    },
    UpText(Vec<u8>),
    UpKey { code: u16, mods: u8, kind: KeyKind },
    UpPaste(Vec<u8>),
    UpMouse(MouseEvent),
    CtrlResize { rows: u16, cols: u16, xpx: u16, ypx: u16 },
    CtrlFocus(bool),
    CtrlSignal(u8),
    CtrlSeek(u64),
    CtrlHistory { before_line: u64, count: u16 },
    CtrlLive,
    CtrlExport(ExportFormat),
    SpoolChunk { offset: u64, kind: u8, data: Vec<u8> },
    Frag { orig_tag: u8, transfer_id: u32, total_len: u32, offset: u32, data: Vec<u8> },
    CtrlSpoolAck(u64),
    CtrlTombstoneReap(u8),
}

impl WireFrame {
    pub const fn requires_control(&self) -> bool {
        matches!(
            self,
            Self::UpText(_)
                | Self::UpKey { .. }
                | Self::UpPaste(_)
                | Self::UpMouse(_)
                | Self::CtrlResize { .. }
                | Self::CtrlFocus(_)
                | Self::CtrlSignal(_)
                | Self::CtrlSpoolAck(_)
                | Self::CtrlTombstoneReap(_)
        )
    }

    pub(crate) fn encode_tag_payload(&self) -> (u8, Vec<u8>) {
        match self {
            Self::Welcome(w) => (tag::DN_WELCOME, w.encode().to_vec()),
            Self::Frame(b) => (tag::DN_FRAME, b.clone()),
            Self::Dict(b) => (tag::DN_DICT, b.clone()),
            Self::History(b) => (tag::DN_HISTORY, b.clone()),
            Self::Event(e) => (tag::DN_EVENT, e.encode()),
            Self::TimedFrame { kind, abs_tick, snapshot_gen, dict_bytes, frame_bytes } => {
                let mut p = Vec::with_capacity(22 + dict_bytes.len() + frame_bytes.len());
                p.push(*kind as u8);
                p.extend_from_slice(&abs_tick.to_le_bytes());
                p.extend_from_slice(&snapshot_gen.to_le_bytes());
                put_varint(&mut p, dict_bytes.len() as u64);
                p.extend_from_slice(dict_bytes);
                p.extend_from_slice(frame_bytes);
                (tag::DN_TIMED_FRAME, p)
            }
            Self::UpText(b) => (tag::UP_TEXT, b.clone()),
            Self::UpKey { code, mods, kind } => {
                let c = code.to_le_bytes();
                (tag::UP_KEY, vec![c[0], c[1], *mods, *kind as u8])
            }
            Self::UpPaste(b) => (tag::UP_PASTE, b.clone()),
            Self::UpMouse(m) => (tag::UP_MOUSE, m.encode().to_vec()),
            Self::CtrlResize { rows, cols, xpx, ypx } => {
                let mut p = [0u8; 8];
                p[0..2].copy_from_slice(&rows.to_le_bytes());
                p[2..4].copy_from_slice(&cols.to_le_bytes());
                p[4..6].copy_from_slice(&xpx.to_le_bytes());
                p[6..8].copy_from_slice(&ypx.to_le_bytes());
                (tag::CTRL_RESIZE, p.to_vec())
            }
            Self::CtrlFocus(on) => (tag::CTRL_FOCUS, vec![u8::from(*on)]),
            Self::CtrlSignal(sig) => (tag::CTRL_SIGNAL, vec![*sig]),
            Self::CtrlSeek(tick) => (tag::CTRL_SEEK, tick.to_le_bytes().to_vec()),
            Self::CtrlHistory { before_line, count } => {
                let mut p = [0u8; 10];
                p[0..8].copy_from_slice(&before_line.to_le_bytes());
                p[8..10].copy_from_slice(&count.to_le_bytes());
                (tag::CTRL_HISTORY, p.to_vec())
            }
            Self::CtrlLive => (tag::CTRL_LIVE, Vec::new()),
            Self::CtrlExport(fmt) => (tag::CTRL_EXPORT, vec![*fmt as u8]),
            Self::SpoolChunk { offset, kind, data } => {
                let mut p = Vec::with_capacity(9 + data.len());
                p.extend_from_slice(&offset.to_le_bytes());
                p.push(*kind);
                p.extend_from_slice(data);
                (tag::DN_SPOOL_CHUNK, p)
            }
            Self::Frag { orig_tag, transfer_id, total_len, offset, data } => {
                let mut p = Vec::with_capacity(13 + data.len());
                p.push(*orig_tag);
                p.extend_from_slice(&transfer_id.to_le_bytes());
                p.extend_from_slice(&total_len.to_le_bytes());
                p.extend_from_slice(&offset.to_le_bytes());
                p.extend_from_slice(data);
                (tag::DN_FRAG, p)
            }
            Self::CtrlSpoolAck(off) => (tag::CTRL_SPOOL_ACK, off.to_le_bytes().to_vec()),
            Self::CtrlTombstoneReap(r) => (tag::CTRL_TOMBSTONE_REAP, vec![*r]),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let (t, p) = self.encode_tag_payload();
        push_env(&mut out, t, &p);
        out
    }

    /// Encode as a single standard `PNSTRM01` packet when payload `<= MAX_WIRE_PAYLOAD`,
    /// or split into `DN_FRAG` packets each strictly `<= MAX_WIRE_PAYLOAD`.
    pub fn encode_packets(&self, next_transfer_id: &mut u32) -> Vec<Vec<u8>> {
        let (t, p) = self.encode_tag_payload();
        super::wire_frag::encode_tag_packets(t, &p, next_transfer_id)
    }

    /// Peek `(tag, total_packet_len)` if a complete `PNSTRM01` packet is buffered at `src[0..]`.
    pub fn peek_packet_header(src: &[u8]) -> Result<Option<(u8, usize)>> {
        if src.len() < 2 {
            return Ok(None);
        }
        let Some((len, n)) = get_varint(&src[1..]) else {
            return if src.len() > 12 { Err(Error::Corrupt) } else { Ok(None) };
        };
        let len = usize::try_from(len).map_err(|_| Error::BudgetExceeded)?;
        if len > MAX_WIRE_PAYLOAD {
            return Err(Error::BudgetExceeded);
        }
        let total = (1 + n).checked_add(len).ok_or(Error::BudgetExceeded)?;
        if src.len() < total {
            Ok(None)
        } else {
            Ok(Some((src[0], total)))
        }
    }

    pub fn decode(src: &[u8]) -> Result<Option<(Self, usize)>> {
        let Some((t, end)) = Self::peek_packet_header(src)? else {
            return Ok(None);
        };
        let (_, n) = get_varint(&src[1..]).ok_or(Error::Corrupt)?;
        let frame = Self::decode_payload(t, &src[1 + n..end])?;
        Ok(Some((frame, end)))
    }

    pub(crate) fn decode_payload(t: u8, p: &[u8]) -> Result<Self> {
        let frame = match t {
            tag::DN_WELCOME => Self::Welcome(Welcome::decode(p)?),
            tag::DN_FRAME => Self::Frame(p.to_vec()),
            tag::DN_DICT => Self::Dict(p.to_vec()),
            tag::DN_HISTORY => Self::History(p.to_vec()),
            tag::DN_EVENT => Self::Event(DnEvent::decode(p)?),
            tag::DN_TIMED_FRAME if p.len() >= 18 => {
                let kind = TimedFrameKind::from_u8(p[0]).ok_or(Error::Corrupt)?;
                let abs_tick = u64::from_le_bytes(p[1..9].try_into().unwrap());
                let snapshot_gen = u64::from_le_bytes(p[9..17].try_into().unwrap());
                let (dlen, n) = get_varint(&p[17..]).ok_or(Error::Corrupt)?;
                let dlen = usize::try_from(dlen).map_err(|_| Error::Corrupt)?;
                let dstart = 17 + n;
                let dend = dstart.checked_add(dlen).ok_or(Error::Corrupt)?;
                if dend > p.len() {
                    return Err(Error::Corrupt);
                }
                Self::TimedFrame {
                    kind,
                    abs_tick,
                    snapshot_gen,
                    dict_bytes: p[dstart..dend].to_vec(),
                    frame_bytes: p[dend..].to_vec(),
                }
            }
            tag::UP_TEXT => Self::UpText(p.to_vec()),
            tag::UP_KEY if p.len() == 4 => Self::UpKey {
                code: u16::from_le_bytes([p[0], p[1]]),
                mods: p[2],
                kind: KeyKind::from_u8(p[3]).ok_or(Error::Corrupt)?,
            },
            tag::UP_PASTE if p.len() > super::wire_frag::MAX_PASTE_BYTES => {
                return Err(Error::BudgetExceeded);
            }
            tag::UP_PASTE => Self::UpPaste(p.to_vec()),
            tag::UP_MOUSE => Self::UpMouse(MouseEvent::decode(p).ok_or(Error::Corrupt)?),
            tag::CTRL_RESIZE if p.len() == 8 => Self::CtrlResize {
                rows: u16::from_le_bytes([p[0], p[1]]),
                cols: u16::from_le_bytes([p[2], p[3]]),
                xpx: u16::from_le_bytes([p[4], p[5]]),
                ypx: u16::from_le_bytes([p[6], p[7]]),
            },
            tag::CTRL_FOCUS if p.len() == 1 => Self::CtrlFocus(p[0] != 0),
            tag::CTRL_SIGNAL if p.len() == 1 => Self::CtrlSignal(p[0]),
            tag::CTRL_SEEK if p.len() == 8 => Self::CtrlSeek(u64::from_le_bytes(p.try_into().unwrap())),
            tag::CTRL_HISTORY if p.len() == 10 => Self::CtrlHistory {
                before_line: u64::from_le_bytes(p[0..8].try_into().unwrap()),
                count: u16::from_le_bytes([p[8], p[9]]),
            },
            tag::CTRL_LIVE if p.is_empty() => Self::CtrlLive,
            tag::CTRL_EXPORT if p.len() == 1 => {
                let fmt = match p[0] {
                    0 => ExportFormat::Html,
                    1 => ExportFormat::Raw,
                    2 => ExportFormat::Log,
                    _ => return Err(Error::Corrupt),
                };
                Self::CtrlExport(fmt)
            }
            tag::DN_SPOOL_CHUNK if p.len() >= 9 => Self::SpoolChunk {
                offset: u64::from_le_bytes(p[0..8].try_into().unwrap()),
                kind: p[8],
                data: p[9..].to_vec(),
            },
            tag::DN_FRAG if p.len() > 13 => Self::Frag {
                orig_tag: p[0],
                transfer_id: u32::from_le_bytes(p[1..5].try_into().unwrap()),
                total_len: u32::from_le_bytes(p[5..9].try_into().unwrap()),
                offset: u32::from_le_bytes(p[9..13].try_into().unwrap()),
                data: p[13..].to_vec(),
            },
            tag::CTRL_SPOOL_ACK if p.len() == 8 => Self::CtrlSpoolAck(u64::from_le_bytes(p.try_into().unwrap())),
            tag::CTRL_TOMBSTONE_REAP if p.len() == 1 => Self::CtrlTombstoneReap(p[0]),
            _ => return Err(Error::Corrupt),
        };
        Ok(frame)
    }
}

fn push_env(out: &mut Vec<u8>, t: u8, payload: &[u8]) {
    out.push(t);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

pub fn encode_handshake(cap_bits: u8) -> [u8; 9] {
    let mut out = [0u8; 9];
    out[..8].copy_from_slice(MAGIC_STREAM);
    out[8] = cap_bits;
    out
}

pub fn decode_handshake(src: &[u8]) -> Result<Option<u8>> {
    if src.len() < 9 {
        if !src.is_empty() && src[..src.len().min(8)] != MAGIC_STREAM[..src.len().min(8)] {
            return Err(Error::Corrupt);
        }
        return Ok(None);
    }
    if &src[..8] != MAGIC_STREAM {
        return Err(Error::Corrupt);
    }
    Ok(Some(src[8]))
}

/// Encode a `DN_HISTORY` unwrapped `LOGICAL_ARENA` slice response.
pub fn encode_history_slice(start_line: u64, osc8: &Osc8Table, lines: &[LineRecord]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&start_line.to_le_bytes());
    osc8.encode(&mut out);
    put_varint(&mut out, lines.len() as u64);
    for l in lines {
        l.encode_compact(&mut out);
    }
    out
}

pub type HistorySlice = (u64, Osc8Table, Vec<LineRecord>);

pub fn decode_history_slice(src: &[u8]) -> Result<HistorySlice> {
    if src.len() < 10 {
        return Err(Error::Corrupt);
    }
    let start_line = u64::from_le_bytes(src[0..8].try_into().unwrap());
    let (osc8, mut off) = Osc8Table::decode(&src[8..])?;
    off += 8;
    let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
    off += n;
    let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
    let mut lines = Vec::with_capacity(cnt);
    for _ in 0..cnt {
        let (l, m) = LineRecord::decode_compact(&src[off..])?;
        off += m;
        lines.push(l);
    }
    Ok((start_line, osc8, lines))
}
