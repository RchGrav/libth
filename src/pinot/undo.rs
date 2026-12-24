//! `UNDO_ARENA`: append-only Copy-on-Write version & geometry history enabling
//! `O(1)` reverse stepping for `LOGICAL_PATCH`, `LOGICAL_TRUNCATE`, and `SPATIAL_RESIZE`.

use super::logical::LineRecord;
use super::{get_varint, put_varint};
use crate::{Error, Result};

const TAG_LOGICAL_PATCH: u8 = 0x01;
const TAG_LOGICAL_TRUNCATE: u8 = 0x02;
const TAG_SPATIAL_RESIZE: u8 = 0x03;
const TAG_LOGICAL_SPLICE: u8 = 0x04;
const TAG_LOGICAL_REFLOW: u8 = 0x05;
const TAG_THALT_SWITCH: u8 = 0x06;

/// One immutable record stored inside `UNDO_ARENA`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoEntry {
    LogicalPatch {
        target_line_id: u64,
        old_version: u32,
        prev_undo_off: u64,
        old_line: LineRecord,
    },
    LogicalTruncate {
        old_head: u64,
        new_head: u64,
    },
    SpatialResize {
        old_w: u16,
        old_h_spatial: u16,
        old_term_rows: u16,
        old_flags: u8,
        old_planes: Vec<u8>,
    },
    LogicalSplice {
        target_line_id: u64,
        prefix: u32,
        old_bytes: String,
        new_len: u32,
    },
    LogicalReflow(super::logical_reflow::LogicalReflowOp),
    ThaltSwitch { delta: u32 },
}

impl UndoEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::LogicalPatch {
                target_line_id,
                old_version,
                prev_undo_off,
                old_line,
            } => {
                out.push(TAG_LOGICAL_PATCH);
                put_varint(out, *target_line_id);
                put_varint(out, u64::from(*old_version));
                put_varint(out, *prev_undo_off);
                old_line.encode_compact(out);
            }
            Self::LogicalTruncate { old_head, new_head } => {
                out.push(TAG_LOGICAL_TRUNCATE);
                put_varint(out, *old_head);
                put_varint(out, *new_head);
            }
            Self::SpatialResize {
                old_w,
                old_h_spatial,
                old_term_rows,
                old_flags,
                old_planes,
            } => {
                out.push(TAG_SPATIAL_RESIZE);
                out.extend_from_slice(&old_w.to_le_bytes());
                out.extend_from_slice(&old_h_spatial.to_le_bytes());
                out.extend_from_slice(&old_term_rows.to_le_bytes());
                out.push(*old_flags);
                put_varint(out, old_planes.len() as u64);
                out.extend_from_slice(old_planes);
            }
            Self::LogicalSplice {
                target_line_id,
                prefix,
                old_bytes,
                new_len,
            } => {
                out.push(TAG_LOGICAL_SPLICE);
                put_varint(out, *target_line_id);
                put_varint(out, u64::from(*prefix));
                put_varint(out, old_bytes.len() as u64);
                out.extend_from_slice(old_bytes.as_bytes());
                put_varint(out, u64::from(*new_len));
            }
            Self::LogicalReflow(op) => {
                out.push(TAG_LOGICAL_REFLOW);
                op.encode(out);
            }
            Self::ThaltSwitch { delta } => {
                out.push(TAG_THALT_SWITCH);
                put_varint(out, u64::from(*delta));
            }
        }
    }

    pub fn decode(src: &[u8]) -> Result<(Self, usize)> {
        let tag = *src.first().ok_or(Error::Corrupt)?;
        let mut off = 1usize;
        match tag {
            TAG_LOGICAL_PATCH => {
                let (target_line_id, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let (old_version, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let (prev_undo_off, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let (mut old_line, n) = LineRecord::decode_compact(&src[off..])?;
                off += n;
                old_line.version = old_version as u32;
                old_line.prev_undo_off = prev_undo_off;
                Ok((
                    Self::LogicalPatch {
                        target_line_id,
                        old_version: old_version as u32,
                        prev_undo_off,
                        old_line,
                    },
                    off,
                ))
            }
            TAG_LOGICAL_TRUNCATE => {
                let (old_head, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let (new_head, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                Ok((Self::LogicalTruncate { old_head, new_head }, off))
            }
            TAG_SPATIAL_RESIZE => {
                if off + 7 > src.len() {
                    return Err(Error::Corrupt);
                }
                let old_w = u16::from_le_bytes([src[off], src[off + 1]]);
                let old_h_spatial = u16::from_le_bytes([src[off + 2], src[off + 3]]);
                let old_term_rows = u16::from_le_bytes([src[off + 4], src[off + 5]]);
                let old_flags = src[off + 6];
                off += 7;
                let (plen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let plen = usize::try_from(plen).map_err(|_| Error::Corrupt)?;
                if off + plen > src.len() {
                    return Err(Error::Corrupt);
                }
                let old_planes = src[off..off + plen].to_vec();
                off += plen;
                Ok((
                    Self::SpatialResize {
                        old_w,
                        old_h_spatial,
                        old_term_rows,
                        old_flags,
                        old_planes,
                    },
                    off,
                ))
            }
            TAG_LOGICAL_SPLICE => {
                let (target_line_id, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let (prefix, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let (olen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let olen = usize::try_from(olen).map_err(|_| Error::Corrupt)?;
                if off + olen > src.len() {
                    return Err(Error::Corrupt);
                }
                let old_bytes = std::str::from_utf8(&src[off..off + olen])
                    .map_err(|_| Error::Corrupt)?
                    .to_owned();
                off += olen;
                let (new_len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                Ok((
                    Self::LogicalSplice {
                        target_line_id,
                        prefix: prefix as u32,
                        old_bytes,
                        new_len: new_len as u32,
                    },
                    off,
                ))
            }
            TAG_LOGICAL_REFLOW => {
                let (op, n) = super::logical_reflow::LogicalReflowOp::decode(&src[off..])?;
                off += n;
                Ok((Self::LogicalReflow(op), off))
            }
            TAG_THALT_SWITCH => {
                let (delta, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let delta = u32::try_from(delta).map_err(|_| Error::Corrupt)?;
                Ok((Self::ThaltSwitch { delta }, off))
            }
            _ => Err(Error::Corrupt),
        }
    }
}

/// Append-only byte arena storing encoded `UndoEntry` records with 1-based offsets
/// (offset `0` is reserved as the null sentinel).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoArena {
    buf: Vec<u8>,
}

impl Default for UndoArena {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoArena {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Number of encoded bytes in the arena (next push gets offset `len() + 1`).
    #[inline]
    pub fn byte_len(&self) -> u64 {
        self.buf.len() as u64
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Append `entry` and return its stable 1-based offset (`>= 1`).
    pub fn push(&mut self, entry: &UndoEntry) -> u64 {
        let off = self.buf.len() as u64 + 1;
        entry.encode(&mut self.buf);
        off
    }

    /// Decode the `UndoEntry` at 1-based `offset`.
    pub fn get(&self, offset: u64) -> Result<UndoEntry> {
        if offset == 0 {
            return Err(Error::Corrupt);
        }
        let idx = usize::try_from(offset - 1).map_err(|_| Error::Corrupt)?;
        if idx >= self.buf.len() {
            return Err(Error::Corrupt);
        }
        let (entry, _) = UndoEntry::decode(&self.buf[idx..])?;
        Ok(entry)
    }

    /// Decode every `UndoEntry` starting at or after 1-based `min_offset`.
    /// Passing `min_offset = 0` returns all entries.
    pub fn iter_from(&self, min_offset: u64) -> Result<Vec<(u64, UndoEntry)>> {
        let mut out = Vec::new();
        let mut pos = if min_offset == 0 {
            0usize
        } else {
            (min_offset - 1) as usize
        };
        if pos > self.buf.len() {
            return Err(Error::Corrupt);
        }
        while pos < self.buf.len() {
            let (entry, used) = UndoEntry::decode(&self.buf[pos..])?;
            out.push((pos as u64 + 1, entry));
            pos += used;
        }
        Ok(out)
    }

    #[cfg(unix)]
    pub(super) fn append_bytes(&mut self,bytes:&[u8]){ self.buf.extend_from_slice(bytes); }
    #[cfg(unix)]
    pub(super) fn bytes(&self) -> &[u8] { &self.buf }
    pub fn encode(&self) -> Vec<u8> {
        self.buf.clone()
    }

    pub fn decode(src: &[u8]) -> Result<Self> {
        Ok(Self { buf: src.to_vec() })
    }
}

/// Only the first patch at or after a seek watermark is needed per line.
/// Later patches to that line are superseded by its stored old value.
/// Splices still have to be undone up to the first such replacement.
#[derive(Default)]
pub(super) struct LogicalIndex {
    bytes: u64,
    patches: std::collections::BTreeMap<u64, Vec<u64>>,
    edits: Vec<(u64, Option<u64>)>,
    reflows: Vec<u64>,
}

impl LogicalIndex {
    pub fn offsets(&mut self, arena: &UndoArena, from: u64) -> Result<Vec<u64>> {
        if from.saturating_sub(1) > arena.byte_len() {
            return Err(Error::Corrupt);
        }
        if self.bytes != arena.byte_len() {
            if self.bytes>arena.byte_len(){*self=Self::default()}
            let index= &mut *self;
            for (off, e) in arena.iter_from(index.bytes+1)? {
                match e {
                    UndoEntry::LogicalPatch { target_line_id: id, .. } => {
                        index.patches.entry(id).or_default().push(off)
                    }
                    UndoEntry::LogicalTruncate { .. } => index.edits.push((off, None)),
                    UndoEntry::LogicalSplice { target_line_id: id, .. } => index.edits.push((off, Some(id))),
                    UndoEntry::LogicalReflow(_) | UndoEntry::ThaltSwitch { .. } => {
                        index.edits.push((off, None));
                        index.reflows.push(off);
                    }
                    UndoEntry::SpatialResize { .. } => {}
                }
            }
            index.bytes = arena.byte_len();
        }
        let has_reflow = self.reflows.partition_point(|&o| o < from) < self.reflows.len();
        let mut result = Vec::new();
        for versions in self.patches.values() {
            let start = versions.partition_point(|&o| o < from);
            if has_reflow {
                result.extend_from_slice(&versions[start..]);
            } else if let Some(&off) = versions.get(start) {
                result.push(off);
            }
        }
        for &(off, id) in &self.edits[self.edits.partition_point(|e| e.0 < from)..] {
            if !has_reflow {
                if let Some(v) = id.and_then(|i| self.patches.get(&i)) {
                    if v.get(v.partition_point(|&o| o < from)).is_some_and(|&o| o < off) {
                        continue;
                    }
                }
            }
            result.push(off);
        }
        result.sort_unstable();
        Ok(result)
    }
}
