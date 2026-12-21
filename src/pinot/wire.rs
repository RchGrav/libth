//! Section 8 `PNSTRM01` bidirectional PTY wire protocol & frame codec.
//!
//! - 9-byte handshake: `"PNSTRM01"` (8 B) + `caps: u8`.
//! - Envelope: `tag: u8 | len: varint (LEB128) | payload[len]` (bounded to `1 MiB`).

use super::mouse::MouseEvent;
use super::{get_varint, put_varint, MAGIC_STREAM, MAX_WIRE_PAYLOAD};
use crate::{Error, Result};

/// Handshake capability bits (`caps: u8`).
pub mod caps {
    pub const ROLE_CONTROL: u8 = 1 << 0;
    pub const WANT_MOUSE_OVERLAY: u8 = 1 << 1;
    pub const WANT_SUBBEAT: u8 = 1 << 2;
}

/// Wire frame tags.
pub mod tag {
    pub const DN_WELCOME: u8 = 0x01;
    pub const DN_FRAME: u8 = 0x02;
    pub const DN_DICT: u8 = 0x03;
    pub const DN_HISTORY: u8 = 0x04;
    pub const DN_EVENT: u8 = 0x05;
    pub const DN_SPOOL_CHUNK: u8 = 0x06;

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

/// Key event kinds for `UP_KEY`.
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

/// Logical key codes for `UP_KEY` (ASCII chars `0x20..=0x7e` use their scalar value).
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

/// Key modifier bits for `UP_KEY`.
pub mod key_mod {
    pub const SHIFT: u8 = 1 << 0;
    pub const ALT: u8 = 1 << 1;
    pub const CTRL: u8 = 1 << 2;
    pub const SUPER: u8 = 1 << 3;
}

/// `DN_WELCOME` initial session snapshot metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Welcome {
    pub rows: u16,
    pub cols: u16,
    pub term_modes: u16,
    pub footer_rows: u16,
    pub scrollback_rows: u32,
    pub keyframe_epoch: u32,
}

impl Welcome {
    pub fn encode(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..2].copy_from_slice(&self.rows.to_le_bytes());
        out[2..4].copy_from_slice(&self.cols.to_le_bytes());
        out[4..6].copy_from_slice(&self.term_modes.to_le_bytes());
        out[6..8].copy_from_slice(&self.footer_rows.to_le_bytes());
        out[8..12].copy_from_slice(&self.scrollback_rows.to_le_bytes());
        out[12..16].copy_from_slice(&self.keyframe_epoch.to_le_bytes());
        out
    }

    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 16 {
            return Err(Error::Corrupt);
        }
        Ok(Self {
            rows: u16::from_le_bytes([b[0], b[1]]),
            cols: u16::from_le_bytes([b[2], b[3]]),
            term_modes: u16::from_le_bytes([b[4], b[5]]),
            footer_rows: u16::from_le_bytes([b[6], b[7]]),
            scrollback_rows: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            keyframe_epoch: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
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
}

impl DnEvent {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Bell => out.push(0),
            Self::Title(s) => {
                out.push(1);
                out.extend_from_slice(s.as_bytes());
            }
            Self::Osc52Clipboard(b) => {
                out.push(2);
                out.extend_from_slice(b);
            }
            Self::ChildExit(code) => {
                out.push(3);
                out.extend_from_slice(&code.to_le_bytes());
            }
            Self::InputBackpressure(queued) => {
                out.push(4);
                out.extend_from_slice(&queued.to_le_bytes());
            }
            Self::ExportReady(path) => {
                out.push(5);
                out.extend_from_slice(path.as_bytes());
            }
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
            _ => Err(Error::Corrupt),
        }
    }
}

/// Export format selector for `CTRL_EXPORT`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Html = 0,
    Raw = 1,
    Log = 2,
}

/// Typed `PNSTRM01` frame in either direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireFrame {
    Welcome(Welcome),
    Frame(Vec<u8>),
    Dict(Vec<u8>),
    History(Vec<u8>),
    Event(DnEvent),
    UpText(Vec<u8>),
    UpKey { code: u16, mods: u8, kind: KeyKind },
    UpPaste(Vec<u8>),
    UpMouse(MouseEvent),
    CtrlResize { rows: u16, cols: u16, xpx: u16, ypx: u16 },
    CtrlFocus(bool),
    CtrlSignal(u8),
    CtrlSeek(u64),
    CtrlHistory { before_row: u32, count: u16 },
    CtrlLive,
    CtrlExport(ExportFormat),
    SpoolChunk { offset: u64, kind: u8, data: Vec<u8> },
    CtrlSpoolAck(u64),
    CtrlTombstoneReap(u8),
}

impl WireFrame {
    /// True if this frame requires `caps::ROLE_CONTROL`.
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

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Welcome(w) => push_env(&mut out, tag::DN_WELCOME, &w.encode()),
            Self::Frame(b) => push_env(&mut out, tag::DN_FRAME, b),
            Self::Dict(b) => push_env(&mut out, tag::DN_DICT, b),
            Self::History(b) => push_env(&mut out, tag::DN_HISTORY, b),
            Self::Event(e) => push_env(&mut out, tag::DN_EVENT, &e.encode()),
            Self::UpText(b) => push_env(&mut out, tag::UP_TEXT, b),
            Self::UpKey { code, mods, kind } => {
                let c = code.to_le_bytes();
                push_env(&mut out, tag::UP_KEY, &[c[0], c[1], *mods, *kind as u8]);
            }
            Self::UpPaste(b) => push_env(&mut out, tag::UP_PASTE, b),
            Self::UpMouse(m) => push_env(&mut out, tag::UP_MOUSE, &m.encode()),
            Self::CtrlResize { rows, cols, xpx, ypx } => {
                let mut p = [0u8; 8];
                p[0..2].copy_from_slice(&rows.to_le_bytes());
                p[2..4].copy_from_slice(&cols.to_le_bytes());
                p[4..6].copy_from_slice(&xpx.to_le_bytes());
                p[6..8].copy_from_slice(&ypx.to_le_bytes());
                push_env(&mut out, tag::CTRL_RESIZE, &p);
            }
            Self::CtrlFocus(on) => push_env(&mut out, tag::CTRL_FOCUS, &[u8::from(*on)]),
            Self::CtrlSignal(sig) => push_env(&mut out, tag::CTRL_SIGNAL, &[*sig]),
            Self::CtrlSeek(tick) => push_env(&mut out, tag::CTRL_SEEK, &tick.to_le_bytes()),
            Self::CtrlHistory { before_row, count } => {
                let mut p = [0u8; 6];
                p[0..4].copy_from_slice(&before_row.to_le_bytes());
                p[4..6].copy_from_slice(&count.to_le_bytes());
                push_env(&mut out, tag::CTRL_HISTORY, &p);
            }
            Self::CtrlLive => push_env(&mut out, tag::CTRL_LIVE, &[]),
            Self::CtrlExport(fmt) => push_env(&mut out, tag::CTRL_EXPORT, &[*fmt as u8]),
            Self::SpoolChunk { offset, kind, data } => {
                let mut p = Vec::with_capacity(9 + data.len());
                p.extend_from_slice(&offset.to_le_bytes());
                p.push(*kind);
                p.extend_from_slice(data);
                push_env(&mut out, tag::DN_SPOOL_CHUNK, &p);
            }
            Self::CtrlSpoolAck(off) => push_env(&mut out, tag::CTRL_SPOOL_ACK, &off.to_le_bytes()),
            Self::CtrlTombstoneReap(r) => push_env(&mut out, tag::CTRL_TOMBSTONE_REAP, &[*r]),
        }
        out
    }

    /// Decode one envelope from `src`, returning `Ok(None)` if incomplete.
    pub fn decode(src: &[u8]) -> Result<Option<(Self, usize)>> {
        if src.len() < 2 {
            return Ok(None);
        }
        let t = src[0];
        let Some((len, n)) = get_varint(&src[1..]) else {
            if src.len() > 12 {
                return Err(Error::Corrupt);
            }
            return Ok(None);
        };
        let len = usize::try_from(len).map_err(|_| Error::BudgetExceeded)?;
        if len > MAX_WIRE_PAYLOAD {
            return Err(Error::BudgetExceeded);
        }
        let start = 1 + n;
        let end = start.checked_add(len).ok_or(Error::BudgetExceeded)?;
        if end > src.len() {
            return Ok(None);
        }
        let p = &src[start..end];
        let frame = match t {
            tag::DN_WELCOME => Self::Welcome(Welcome::decode(p)?),
            tag::DN_FRAME => Self::Frame(p.to_vec()),
            tag::DN_DICT => Self::Dict(p.to_vec()),
            tag::DN_HISTORY => Self::History(p.to_vec()),
            tag::DN_EVENT => Self::Event(DnEvent::decode(p)?),
            tag::UP_TEXT => Self::UpText(p.to_vec()),
            tag::UP_KEY if p.len() == 4 => Self::UpKey {
                code: u16::from_le_bytes([p[0], p[1]]),
                mods: p[2],
                kind: KeyKind::from_u8(p[3]).ok_or(Error::Corrupt)?,
            },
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
            tag::CTRL_HISTORY if p.len() == 6 => Self::CtrlHistory {
                before_row: u32::from_le_bytes(p[0..4].try_into().unwrap()),
                count: u16::from_le_bytes([p[4], p[5]]),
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
            tag::CTRL_SPOOL_ACK if p.len() == 8 => {
                Self::CtrlSpoolAck(u64::from_le_bytes(p.try_into().unwrap()))
            }
            tag::CTRL_TOMBSTONE_REAP if p.len() == 1 => Self::CtrlTombstoneReap(p[0]),
            _ => return Err(Error::Corrupt),
        };
        Ok(Some((frame, end)))
    }
}

fn push_env(out: &mut Vec<u8>, t: u8, payload: &[u8]) {
    out.push(t);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

/// Encode the 9-byte client handshake (`"PNSTRM01"` + `caps`).
pub fn encode_handshake(cap_bits: u8) -> [u8; 9] {
    let mut out = [0u8; 9];
    out[..8].copy_from_slice(MAGIC_STREAM);
    out[8] = cap_bits;
    out
}

/// Decode the 9-byte handshake, returning `Ok(None)` if incomplete.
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

/// Encode a `DN_HISTORY` slice response (`start_row: u32`, `keyframe_epoch: u32`, rows).
pub fn encode_history_slice(
    start_row: u32,
    keyframe_epoch: u32,
    rows: &[(u32, super::layers::RowData)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&start_row.to_le_bytes());
    out.extend_from_slice(&keyframe_epoch.to_le_bytes());
    put_varint(&mut out, rows.len() as u64);
    for (ep, row) in rows {
        put_varint(&mut out, u64::from(*ep));
        super::scrollback::encode_row_data(row, &mut out);
    }
    out
}

/// Decoded `DN_HISTORY` slice payload: `(start_row, keyframe_epoch, rows)`.
pub type HistorySlice = (u32, u32, Vec<(u32, super::layers::RowData)>);

/// Decode a `DN_HISTORY` slice response produced by `encode_history_slice`.
pub fn decode_history_slice(src: &[u8]) -> Result<HistorySlice> {
    if src.len() < 9 {
        return Err(Error::Corrupt);
    }
    let start_row = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
    let epoch = u32::from_le_bytes([src[4], src[5], src[6], src[7]]);
    let (cnt, mut off) = get_varint(&src[8..]).ok_or(Error::Corrupt)?;
    off += 8;
    let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
    let mut rows = Vec::with_capacity(cnt);
    for _ in 0..cnt {
        let (ep, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
        off += n;
        let (row, n) = super::scrollback::decode_row_data(&src[off..])?;
        off += n;
        rows.push((ep as u32, row));
    }
    Ok((start_row, epoch, rows))
}
