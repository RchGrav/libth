//! Quad-Stream Beat Frame opcode codec (`0x01..=0x04`, `0x10..=0x14`) for `PNK2`.

use super::layers::CursorState;
use super::logical::{LineRecord, StyleSpan};
use super::mouse::MouseEvent;
use super::{get_varint, put_varint};
use crate::{Error, Result};

pub mod opcode {
    pub const LOGICAL_APPEND: u8 = 0x01;
    pub const LOGICAL_EXTEND: u8 = 0x02;
    pub const LOGICAL_PATCH: u8 = 0x03;
    pub const LOGICAL_TRUNCATE: u8 = 0x04;
    pub const LOGICAL_ADVANCE: u8 = 0x05;
    pub const LOGICAL_TAIL_ADVANCE: u8 = 0x06;
    pub const LOGICAL_SPLICE: u8 = 0x07;
    pub const LOGICAL_REFLOW: u8 = 0x08;
    pub const THALT_SWITCH: u8 = 0x09;
    pub const SPATIAL_RESIZE: u8 = 0x10;
    pub const SPATIAL_XOR: u8 = 0x11;
    pub const CURSOR: u8 = 0x12;
    pub const SUBBEAT: u8 = 0x13;
    pub const MOUSE: u8 = 0x14;
    pub const SPATIAL_ROTATE: u8 = 0xf4;
}

/// Optional intra-beat sub-tick spatial XOR delta (`3.90625 ms` = `256 Hz` resolution).
/// Bit 7 (`SUBBEAT_RUN_FLAG`) marks a single contiguous progressive cell run.
pub const SUBBEAT_RUN_FLAG: u8 = 0x80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubBeatEntry {
    pub subtick: u8,
    pub payload: Vec<u8>,
}

/// One typed Beat Frame opcode mutation (Section 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeatOp {
    LogicalAppend(Vec<LineRecord>),
    LogicalExtend { utf8: String, spans: Vec<StyleSpan>, hard_newline: bool },
    LogicalPatch { target_line_id: u64, prev_undo_off: u64, version: u32, line: LineRecord },
    LogicalTruncate { old_count: u64, new_count: u64, undo_off: u64 },
    /// Archive-only compact reference to lines already persisted in `PNLG`.
    LogicalAdvance { count: u64, open_tail_bytes: Option<u32> },
    /// Archive-only compact extension of an already-persisted open tail line.
    LogicalTailAdvance { delta_bytes: u32, hard_newline: bool },
    /// Self-inverse UTF-8 prefix/suffix splice for `LOGICAL_PATCH`.
    LogicalSplice {
        target_line_id: u64,
        undo_off: u64,
        prefix: u32,
        old_bytes: String,
        new_bytes: String,
    },
    /// Self-inverse line reflow hunk (`0x08`) for non-destructive `ED 3` walks.
    LogicalReflow {
        undo_off: u64,
        op: super::logical_reflow::LogicalReflowOp,
    },
    /// Self-inverse resident `thalt` buffer switch (`[0x09][varint(prev ^ next)]`).
    ThaltSwitch {
        delta: u32,
    },
    SpatialResize {
        new_w: u16,
        new_h_spatial: u16,
        new_term_rows: u16,
        flags: u8,
        prev_spatial_undo_off: u64,
        kf_planes: Vec<u8>,
    },
    SpatialXor(Vec<u8>),
    /// Bijective circular row rotation `[top..=bot]` by `k` + residual planar XOR.
    SpatialRotate { top: u16, bot: u16, k: i16, xor_payload: Vec<u8> },
    Cursor(CursorState),
    SubBeat(Vec<SubBeatEntry>),
    Mouse(Vec<MouseEvent>),
}

impl BeatOp {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::LogicalAppend(lines) => {
                out.push(opcode::LOGICAL_APPEND);
                put_varint(out, lines.len() as u64);
                for l in lines { l.encode_compact(out); }
            }
            Self::LogicalExtend { utf8, spans, hard_newline } => {
                out.push(opcode::LOGICAL_EXTEND);
                out.push(u8::from(*hard_newline) | (u8::from(!spans.is_empty()) << 1));
                put_varint(out, utf8.len() as u64);
                out.extend_from_slice(utf8.as_bytes());
                if !spans.is_empty() { LineRecord::encode_spans(spans, out); }
            }
            Self::LogicalPatch { target_line_id, prev_undo_off, version, line } => {
                out.push(opcode::LOGICAL_PATCH);
                put_varint(out, *target_line_id);
                put_varint(out, *prev_undo_off);
                put_varint(out, u64::from(*version));
                line.encode_compact(out);
            }
            Self::LogicalTruncate { old_count, new_count, undo_off } => {
                out.push(opcode::LOGICAL_TRUNCATE);
                put_varint(out, *old_count);
                put_varint(out, *new_count);
                put_varint(out, *undo_off);
            }
            Self::LogicalAdvance { count, open_tail_bytes } => {
                out.push(opcode::LOGICAL_ADVANCE);
                put_varint(out, (count << 1) | u64::from(open_tail_bytes.is_some()));
                if let Some(tb) = open_tail_bytes { put_varint(out, u64::from(*tb)); }
            }
            Self::LogicalTailAdvance { delta_bytes, hard_newline } => {
                out.push(opcode::LOGICAL_TAIL_ADVANCE);
                put_varint(out, (u64::from(*delta_bytes) << 1) | u64::from(*hard_newline));
            }
            Self::LogicalSplice { target_line_id, undo_off, prefix, old_bytes, new_bytes } => {
                out.push(opcode::LOGICAL_SPLICE);
                put_varint(out, *target_line_id);
                put_varint(out, *undo_off);
                put_varint(out, u64::from(*prefix));
                put_varint(out, old_bytes.len() as u64);
                out.extend_from_slice(old_bytes.as_bytes());
                put_varint(out, new_bytes.len() as u64);
                out.extend_from_slice(new_bytes.as_bytes());
            }
            Self::LogicalReflow { undo_off, op } => {
                out.push(opcode::LOGICAL_REFLOW);
                put_varint(out, *undo_off);
                op.encode(out);
            }
            Self::ThaltSwitch { delta } => {
                out.push(opcode::THALT_SWITCH);
                put_varint(out, u64::from(*delta));
            }
            Self::SpatialResize { new_w, new_h_spatial, new_term_rows, flags, prev_spatial_undo_off, kf_planes } => {
                out.push(opcode::SPATIAL_RESIZE);
                out.extend_from_slice(&new_w.to_le_bytes());
                out.extend_from_slice(&new_h_spatial.to_le_bytes());
                out.extend_from_slice(&new_term_rows.to_le_bytes());
                out.push(*flags);
                put_varint(out, *prev_spatial_undo_off);
                put_varint(out, kf_planes.len() as u64);
                out.extend_from_slice(kf_planes);
            }
            Self::SpatialXor(payload) => {
                out.push(opcode::SPATIAL_XOR);
                put_varint(out, payload.len() as u64);
                out.extend_from_slice(payload);
            }
            Self::SpatialRotate { top, bot, k, xor_payload } => {
                out.push(opcode::SPATIAL_ROTATE);
                put_varint(out, u64::from(*top));
                put_varint(out, u64::from(*bot));
                let zz = ((i64::from(*k) << 1) ^ (i64::from(*k) >> 63)) as u64;
                put_varint(out, zz);
                put_varint(out, xor_payload.len() as u64);
                out.extend_from_slice(xor_payload);
            }
            Self::Cursor(c) => {
                out.push(opcode::CURSOR);
                match *c {
                    CursorState::Logical { byte_offset, flags } => {
                        out.push(flags & 0x7f);
                        put_varint(out, u64::from(byte_offset));
                    }
                    CursorState::Spatial { row, col, flags } => {
                        out.push(0x80 | (flags & 0x7f));
                        put_varint(out, u64::from(row));
                        put_varint(out, u64::from(col));
                    }
                }
            }
            Self::SubBeat(entries) => {
                out.push(opcode::SUBBEAT);
                put_varint(out, entries.len() as u64);
                for sb in entries {
                    out.push((sb.subtick & 15) | (sb.subtick & SUBBEAT_RUN_FLAG));
                    put_varint(out, sb.payload.len() as u64);
                    out.extend_from_slice(&sb.payload);
                }
            }
            Self::Mouse(events) => {
                out.push(opcode::MOUSE);
                put_varint(out, events.len() as u64);
                for m in events { out.extend_from_slice(&m.encode()); }
            }
        }
    }

    pub fn decode(src: &[u8]) -> Result<(Self, usize)> {
        let op = *src.first().ok_or(Error::Corrupt)?;
        let mut off = 1usize;
        match op {
            opcode::LOGICAL_APPEND => {
                let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let mut lines = Vec::with_capacity(usize::try_from(cnt).map_err(|_| Error::Corrupt)?);
                for _ in 0..cnt {
                    let (l, m) = LineRecord::decode_compact(&src[off..])?; off += m;
                    lines.push(l);
                }
                Ok((Self::LogicalAppend(lines), off))
            }
            opcode::LOGICAL_EXTEND => {
                let ef = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
                let (len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
                if off + len > src.len() { return Err(Error::Corrupt); }
                let utf8 = std::str::from_utf8(&src[off..off + len]).map_err(|_| Error::Corrupt)?.to_owned();
                off += len;
                let spans = if (ef & 2) != 0 {
                    let (sp, m) = LineRecord::decode_spans(&src[off..])?; off += m;
                    sp
                } else { Vec::new() };
                Ok((Self::LogicalExtend { utf8, spans, hard_newline: (ef & 1) != 0 }, off))
            }
            opcode::LOGICAL_PATCH => {
                let (target_line_id, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (prev_undo_off, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (version, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (mut line, n) = LineRecord::decode_compact(&src[off..])?; off += n;
                line.version = version as u32;
                line.prev_undo_off = prev_undo_off;
                Ok((Self::LogicalPatch { target_line_id, prev_undo_off, version: version as u32, line }, off))
            }
            opcode::LOGICAL_TRUNCATE => {
                let (old_count, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (new_count, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (undo_off, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                Ok((Self::LogicalTruncate { old_count, new_count, undo_off }, off))
            }
            opcode::LOGICAL_ADVANCE => {
                let (tag, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let open_tail_bytes = if (tag & 1) != 0 {
                    let (tb, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
                    Some(tb as u32)
                } else { None };
                Ok((Self::LogicalAdvance { count: tag >> 1, open_tail_bytes }, off))
            }
            opcode::LOGICAL_TAIL_ADVANCE => {
                let (tag, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                Ok((Self::LogicalTailAdvance { delta_bytes: (tag >> 1) as u32, hard_newline: (tag & 1) != 0 }, off))
            }
            opcode::LOGICAL_SPLICE => {
                let (target_line_id, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (undo_off, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (prefix, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (olen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let olen = usize::try_from(olen).map_err(|_| Error::Corrupt)?;
                if off + olen > src.len() { return Err(Error::Corrupt); }
                let old_bytes = std::str::from_utf8(&src[off..off + olen]).map_err(|_| Error::Corrupt)?.to_owned();
                off += olen;
                let (nlen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let nlen = usize::try_from(nlen).map_err(|_| Error::Corrupt)?;
                if off + nlen > src.len() { return Err(Error::Corrupt); }
                let new_bytes = std::str::from_utf8(&src[off..off + nlen]).map_err(|_| Error::Corrupt)?.to_owned();
                off += nlen;
                Ok((Self::LogicalSplice { target_line_id, undo_off, prefix: prefix as u32, old_bytes, new_bytes }, off))
            }
            opcode::LOGICAL_REFLOW => {
                let (undo_off, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (op, m) = super::logical_reflow::LogicalReflowOp::decode(&src[off..])?; off += m;
                Ok((Self::LogicalReflow { undo_off, op }, off))
            }
            opcode::THALT_SWITCH => {
                let (delta, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let delta = u32::try_from(delta).map_err(|_| Error::Corrupt)?;
                Ok((Self::ThaltSwitch { delta }, off))
            }
            opcode::SPATIAL_RESIZE => {
                if off + 7 > src.len() { return Err(Error::Corrupt); }
                let new_w = u16::from_le_bytes([src[off], src[off + 1]]);
                let new_h_spatial = u16::from_le_bytes([src[off + 2], src[off + 3]]);
                let new_term_rows = u16::from_le_bytes([src[off + 4], src[off + 5]]);
                let flags = src[off + 6]; off += 7;
                let (prev_spatial_undo_off, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (klen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let klen = usize::try_from(klen).map_err(|_| Error::Corrupt)?;
                if off + klen > src.len() { return Err(Error::Corrupt); }
                let kf_planes = src[off..off + klen].to_vec(); off += klen;
                Ok((Self::SpatialResize { new_w, new_h_spatial, new_term_rows, flags, prev_spatial_undo_off, kf_planes }, off))
            }
            opcode::SPATIAL_XOR => {
                let (len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
                if off + len > src.len() { return Err(Error::Corrupt); }
                let payload = src[off..off + len].to_vec(); off += len;
                Ok((Self::SpatialXor(payload), off))
            }
            opcode::SPATIAL_ROTATE => {
                let (top, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (bot, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let (zz, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let k = ((zz >> 1) as i64) ^ -((zz & 1) as i64);
                let top = u16::try_from(top).map_err(|_| Error::Corrupt)?;
                let bot = u16::try_from(bot).map_err(|_| Error::Corrupt)?;
                let k = i16::try_from(k).map_err(|_| Error::Corrupt)?;
                let (len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
                if len > src.len() - off { return Err(Error::Corrupt); }
                let xor_payload = src[off..off + len].to_vec(); off += len;
                Ok((Self::SpatialRotate { top, bot, k, xor_payload }, off))
            }
            opcode::CURSOR => {
                let df = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
                if (df & 0x80) == 0 {
                    let (bo, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                    Ok((Self::Cursor(CursorState::Logical { byte_offset: bo as u32, flags: df & 0x7f }), off))
                } else {
                    let (r, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                    let (c, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                    Ok((Self::Cursor(CursorState::Spatial { row: r as u16, col: c as u16, flags: df & 0x7f }), off))
                }
            }
            opcode::SUBBEAT => {
                let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let mut entries = Vec::with_capacity(usize::try_from(cnt).map_err(|_| Error::Corrupt)?);
                for _ in 0..cnt {
                    let subtick = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
                    let (slen, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
                    let slen = usize::try_from(slen).map_err(|_| Error::Corrupt)?;
                    if off + slen > src.len() { return Err(Error::Corrupt); }
                    entries.push(SubBeatEntry { subtick, payload: src[off..off + slen].to_vec() });
                    off += slen;
                }
                Ok((Self::SubBeat(entries), off))
            }
            opcode::MOUSE => {
                let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                let mut events = Vec::with_capacity(usize::try_from(cnt).map_err(|_| Error::Corrupt)?);
                for _ in 0..cnt {
                    if off + 8 > src.len() { return Err(Error::Corrupt); }
                    events.push(MouseEvent::decode(&src[off..off + 8]).ok_or(Error::Corrupt)?);
                    off += 8;
                }
                Ok((Self::Mouse(events), off))
            }
            _ => Err(Error::Corrupt),
        }
    }
}
