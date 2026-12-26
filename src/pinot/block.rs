//! Section 4 Quad-Stream Beat Frame opcodes (`0x01..=0x04`, `0x10..=0x14`) and
//! 15-second (`240`-beat) `PNK2` block container with fixed 60-byte bitmap footer.

pub use super::beat_op::{opcode, BeatOp, SubBeatEntry};
use super::glyphs::GlyphSnapshot;
use super::{
    bitmap_get, bitmap_popcount, bitmap_popcount_before, bitmap_set, get_varint, put_varint,
    BITMAP_BYTES, BLOCK_BEATS, MAGIC_BLOCK,
};
use crate::{Error, Result};

pub mod flags {
    // A live viewer has the immediately preceding picture, which can be
    // different from the recording base after a late join.
    pub const LIVE_STEP: u8 = 1 << 7;
    pub const CLOSED_LINE: u8 = 0x42;
    pub const KEYFRAME: u8 = 1 << 0;
    pub const DIFFERENTIAL: u8 = 1 << 1;
    pub const HAS_GLYPHS: u8 = 1 << 2;
    pub const HAS_MOUSE_MODE: u8 = 1 << 3;
    pub const IS_RESIZE_BARRIER: u8 = 1 << 4;
    pub const IS_ALT_BARRIER: u8 = 1 << 5;
    /// Marks a Spare Keyframe (`key M.m`, `m > 0`) emitted at the end of a
    /// closing chunk that contained no other keyframe, without freeing glyphs.
    pub const SPARE_KEYFRAME: u8 = 1 << 6;
}

/// Full or Spare Keyframe checkpoint header (`key kf_major.kf_minor`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyframeHeader {
    pub kf_major: u32,
    pub kf_minor: u16,
    pub logical_line_head: u64,
    pub logical_tail_bytes: u32,
    pub undo_arena_offset: u64,
    pub active_thalt: u32,
    pub term_rows: u16,
    pub term_cols: u16,
    pub spatial_h: u16,
    pub spatial_flags: u8,
    pub mouse_mode: u8,
    pub spatial_snapshot: Vec<u8>,
}

/// Direct differential metadata for one changed beat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Differential {
    pub base_kf_major: u32,
    pub logical_line_head: u64,
    pub logical_tail_bytes: u32,
    pub undo_arena_offset: u64,
    pub spatial_w: u16,
    pub spatial_h: u16,
    pub spatial_flags: u8,
    pub diff_from_kf: Vec<u8>,
}

/// One direct differential or full frame record inside `PNK2`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BeatRecord {
    pub beat_in_block: u16,
    pub cursor: super::layers::CursorState,
    pub flags: u8,
    pub mouse_mode: Option<u8>,
    pub keyframe: Option<KeyframeHeader>,
    pub differential: Option<Differential>,
    pub glyphs: Option<GlyphSnapshot>,
    pub glyph_adds: Vec<(u32, String)>,
    pub ops: Vec<BeatOp>,
}

fn dimensions(k: &Option<KeyframeHeader>, d: &Option<Differential>) -> (u16,u16) {
    if let Some(k) = k {(k.spatial_h,k.term_cols)}
    else {d.as_ref().map_or((0,0),|d| (d.spatial_h,d.spatial_w))}
}

impl BeatRecord {
    #[inline]
    pub fn is_keyframe(&self) -> bool {
        (self.flags & flags::KEYFRAME) != 0
    }

    #[inline]
    pub fn is_spare_keyframe(&self) -> bool {
        self.is_keyframe() && (self.flags & flags::SPARE_KEYFRAME) != 0
    }

    #[inline]
    pub fn is_differential(&self) -> bool {
        (self.flags & flags::DIFFERENTIAL) != 0
    }

    #[inline]
    pub fn is_barrier(&self) -> bool {
        (self.flags & (flags::IS_RESIZE_BARRIER | flags::IS_ALT_BARRIER)) != 0
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        self.write_record(out, self.flags & flags::LIVE_STEP != 0, &self.ops);
    }

    /// Chunks retain the exact transport vs. anchor encoding decided by the
    /// two-step §4.1 cascade (`LIVE_STEP` keeps `SpatialXor`/`SpatialRotate`).
    #[cfg(unix)]
    pub(super) fn encode_chunk(&self, out: &mut Vec<u8>, ops: &[BeatOp], _stream: usize) {
        self.write_record(out, self.flags & flags::LIVE_STEP != 0, ops);
    }
    pub(super) fn holds_picture(&self) -> bool {
        self.flags & flags::LIVE_STEP != 0
            && self.glyphs.is_none()
            && self.glyph_adds.is_empty()
            && self
                .differential
                .as_ref()
                .is_some_and(|d| d.spatial_h != 0 && d.diff_from_kf.is_empty())
            && !self.ops.iter().any(|op| {
                matches!(
                    op,
                    BeatOp::SpatialXor(_)
                        | BeatOp::SpatialRotate { .. }
                        | BeatOp::SpatialResize { .. }
                )
            })
    }

    fn write_record(&self, out: &mut Vec<u8>, live: bool, ops: &[BeatOp]) {
        let mut f = self.flags & (flags::KEYFRAME | flags::DIFFERENTIAL | flags::IS_RESIZE_BARRIER | flags::IS_ALT_BARRIER | flags::SPARE_KEYFRAME);
        if live && self.differential.is_some() { f |= flags::LIVE_STEP; }
        if self.glyphs.is_some() || !self.glyph_adds.is_empty() { f |= flags::HAS_GLYPHS; }
        if self.mouse_mode.is_some() { f |= flags::HAS_MOUSE_MODE; }
        // One closed PNLG line with the cursor at the start of the next.
        // This tag implies no spatial grid or prior undo. Head and tail
        // remain directly addressable even after skipping the entire run.
        if f == flags::DIFFERENTIAL && self.cursor==Default::default()
            && matches!(ops,[BeatOp::LogicalAdvance{count:1,open_tail_bytes:None}]) {
            if let Some(d)=&self.differential {
                if d.spatial_h==0 && d.spatial_flags==0 && d.undo_arena_offset==1 && d.diff_from_kf.is_empty() && d.base_kf_major <= 1 {
                    out.push(flags::CLOSED_LINE);
                    put_varint(out,d.logical_line_head);
                    put_varint(out,u64::from(d.logical_tail_bytes));
                    return;
                }
            }
        }
        out.push(f);
        if let Some(m) = self.mouse_mode {
            out.push(m);
        }
        if let Some(kf) = &self.keyframe {
            put_varint(out, u64::from(kf.kf_major));
            put_varint(out, u64::from(kf.kf_minor));
            put_varint(out, kf.logical_line_head);
            put_varint(out, u64::from(kf.logical_tail_bytes));
            put_varint(out, kf.undo_arena_offset);
            put_varint(out, u64::from(kf.active_thalt));
            out.extend_from_slice(&kf.term_rows.to_le_bytes());
            out.extend_from_slice(&kf.term_cols.to_le_bytes());
            out.extend_from_slice(&kf.spatial_h.to_le_bytes());
            out.push(kf.spatial_flags);
            out.push(kf.mouse_mode);
            put_varint(out, kf.spatial_snapshot.len() as u64);
            out.extend_from_slice(&kf.spatial_snapshot);
        } else if let Some(an) = &self.differential {
            put_varint(out, u64::from(an.base_kf_major));
            put_varint(out, an.logical_line_head);
            put_varint(out, u64::from(an.logical_tail_bytes));
            put_varint(out, an.undo_arena_offset);
            out.extend_from_slice(&an.spatial_w.to_le_bytes());
            out.extend_from_slice(&an.spatial_h.to_le_bytes());
            out.push(an.spatial_flags);
            let payload: &[u8] = if live { &[] } else { &an.diff_from_kf };
            put_varint(out, payload.len() as u64);
            out.extend_from_slice(payload);
        }
        self.cursor.write(out, dimensions(&self.keyframe, &self.differential));
        if (f & flags::HAS_GLYPHS) != 0 {
            if let Some(g) = &self.glyphs {
                out.push(1);
                g.encode(out);
            } else {
                out.push(0);
                put_varint(out, self.glyph_adds.len() as u64);
                for (id, text) in &self.glyph_adds {
                    put_varint(out, u64::from(*id));
                    put_varint(out, text.len() as u64);
                    out.extend_from_slice(text.as_bytes());
                }
            }
        }
        put_varint(out, ops.len() as u64);
        for op in ops {
            op.encode(out);
        }
    }

    /// Retain reversible transport ops (`SpatialXor`/`SpatialRotate`/`SubBeat`)
    /// across Diff and Keyframe beats so bidirectional seek/stepping works from
    /// either `KF_k.0 ^ Diff` or `KF_(k+1).0` / `key k.m`. Only collapse
    /// `LogicalAppend`/`LogicalExtend` into `PNLG` references.
    pub fn archived_copy(&self) -> Self {
        let has_spatial_step = self.ops.iter().any(|o| {
            matches!(o, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. } | BeatOp::SpatialResize { .. })
        }) || self.holds_picture();
        let keep_live_flag = (self.flags & flags::LIVE_STEP) != 0 && self.keyframe.is_none() && has_spatial_step;
        let checkpoint = self.keyframe.is_some()
            && !self.ops.iter().any(|op| {
                matches!(op, BeatOp::SpatialResize { .. } | BeatOp::ThaltSwitch { .. })
            });
        let mut ops = Vec::with_capacity(self.ops.len());
        for op in &self.ops {
            match op {
                BeatOp::LogicalAppend(_) | BeatOp::LogicalExtend { .. } if checkpoint => continue,
                BeatOp::LogicalAppend(lines) => {
                    let count = lines.len() as u64;
                    let tail = lines.last().filter(|l| !l.hard_newline).map(|l| l.text.len() as u32);
                    if let Some(BeatOp::LogicalAdvance { count: n, open_tail_bytes }) = ops.last_mut() {
                        *n += count;
                        *open_tail_bytes = tail;
                    } else {
                        ops.push(BeatOp::LogicalAdvance { count, open_tail_bytes: tail });
                    }
                }
                BeatOp::LogicalExtend { utf8, hard_newline, .. } => {
                    ops.push(BeatOp::LogicalTailAdvance {
                        delta_bytes: utf8.len() as u32, hard_newline: *hard_newline,
                    });
                }
                _ => ops.push(op.clone()),
            }
        }
        Self {
            beat_in_block: self.beat_in_block,
            cursor: self.cursor,
            flags: if keep_live_flag || self.holds_picture() { self.flags } else { self.flags & !flags::LIVE_STEP },
            mouse_mode: self.mouse_mode.filter(|m| self.keyframe.as_ref().is_none_or(|k| k.mouse_mode != *m)),
            keyframe: self.keyframe.clone(),
            differential: self.differential.clone(),
            glyphs: self.glyphs.clone(),
            glyph_adds: self.glyph_adds.clone(),
            ops,
        }
    }

    pub fn encode_archived(&self, out: &mut Vec<u8>) {
        if self.ops.iter().any(|o| matches!(o, BeatOp::LogicalAppend(_) | BeatOp::LogicalExtend { .. })) {
            self.archived_copy().encode(out);
        } else {
            self.encode(out);
        }
    }

    pub fn decode(src: &[u8], beat_in_block: u16) -> Result<(Self, usize)> {
        let f = *src.first().ok_or(Error::Corrupt)?;
        if f==flags::CLOSED_LINE {
            let (head,n)=get_varint(&src[1..]).ok_or(Error::Corrupt)?;
            let (tail,m)=get_varint(&src[1+n..]).ok_or(Error::Corrupt)?;
            let d=Differential {logical_line_head:head,logical_tail_bytes:tail.try_into().map_err(|_|Error::Corrupt)?,
                undo_arena_offset:1,..Default::default()};
            return Ok((Self {beat_in_block,flags:flags::DIFFERENTIAL,differential:Some(d),
                ops:vec![BeatOp::LogicalAdvance{count:1,open_tail_bytes:None}],..Default::default()},1+n+m));
        }
        let mut off = 1usize;
        let mouse_mode = if (f & flags::HAS_MOUSE_MODE) != 0 {
            let m = *src.get(off).ok_or(Error::Corrupt)?;
            off += 1;
            Some(m)
        } else {
            None
        };
        let mut keyframe = None;
        let mut differential = None;
        if (f & flags::KEYFRAME) != 0 {
            let (km, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let (kmin, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let kf_major = u32::try_from(km).map_err(|_| Error::Corrupt)?;
            let kf_minor = u16::try_from(kmin).map_err(|_| Error::Corrupt)?;
            let (lh, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let (tb, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let (uo, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let (at, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let active_thalt = u32::try_from(at).map_err(|_| Error::Corrupt)?;
            if off + 8 > src.len() { return Err(Error::Corrupt); }
            let term_rows = u16::from_le_bytes([src[off], src[off + 1]]);
            let term_cols = u16::from_le_bytes([src[off + 2], src[off + 3]]);
            let spatial_h = u16::from_le_bytes([src[off + 4], src[off + 5]]);
            let spatial_flags = src[off + 6];
            let mm = src[off + 7];
            off += 8;
            let (slen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let slen = usize::try_from(slen).map_err(|_| Error::Corrupt)?;
            if off + slen > src.len() { return Err(Error::Corrupt); }
            let spatial_snapshot = src[off..off + slen].to_vec();
            off += slen;
            keyframe = Some(KeyframeHeader {
                kf_major,
                kf_minor,
                logical_line_head: lh,
                logical_tail_bytes: tb as u32,
                undo_arena_offset: uo,
                active_thalt,
                term_rows,
                term_cols,
                spatial_h,
                spatial_flags,
                mouse_mode: mm,
                spatial_snapshot,
            });
        } else if (f & flags::DIFFERENTIAL) != 0 {
            let (bm, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let base_kf_major = u32::try_from(bm).map_err(|_| Error::Corrupt)?;
            let (lh, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let (tb, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let (uo, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            if off + 5 > src.len() { return Err(Error::Corrupt); }
            let spatial_w = u16::from_le_bytes([src[off], src[off + 1]]);
            let spatial_h = u16::from_le_bytes([src[off + 2], src[off + 3]]);
            let spatial_flags = src[off + 4];
            off += 5;
            let (dlen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
            let dlen = usize::try_from(dlen).map_err(|_| Error::Corrupt)?;
            if off + dlen > src.len() { return Err(Error::Corrupt); }
            let diff_from_kf = src[off..off + dlen].to_vec();
            off += dlen;
            differential = Some(Differential {
                base_kf_major,
                logical_line_head: lh,
                logical_tail_bytes: tb as u32,
                undo_arena_offset: uo,
                spatial_w,
                spatial_h,
                spatial_flags,
                diff_from_kf,
            });
        }
        let (cursor,n)=super::layers::CursorState::read(&src[off..],dimensions(&keyframe,&differential))?;
        off += n;
        let mut glyphs = None;
        let mut glyph_adds = Vec::new();
        if (f & flags::HAS_GLYPHS) != 0 {
            let kind = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
            if kind == 1 {
                let (snap, n) = GlyphSnapshot::decode(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                glyphs = Some(snap);
            } else {
                let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                for _ in 0..usize::try_from(cnt).map_err(|_| Error::Corrupt)? {
                    let (id, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                    let (len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
                    let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
                    if off + len > src.len() { return Err(Error::Corrupt); }
                    let s = std::str::from_utf8(&src[off..off + len]).map_err(|_| Error::Corrupt)?.to_owned();
                    off += len;
                    glyph_adds.push((id as u32, s));
                }
            }
        }
        let (op_cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let op_cnt = usize::try_from(op_cnt).map_err(|_| Error::Corrupt)?;
        let mut ops = Vec::with_capacity(op_cnt);
        for _ in 0..op_cnt {
            let (op, m) = BeatOp::decode(&src[off..])?;
            off += m;
            ops.push(op);
        }
        Ok((
            Self { beat_in_block, cursor, flags: f, mouse_mode, keyframe, differential, glyphs, glyph_adds, ops },
            off,
        ))
    }
}

/// 15-second (240-beat) sparse block container (`PNK2`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinotBlock {
    pub block_index: u32,
    pub logical_head: u64,
    pub initial_w: u16,
    pub initial_h_spatial: u16,
    pub records: Vec<BeatRecord>,
    pub active_bitmap: [u8; BITMAP_BYTES],
    pub keyframe_bitmap: [u8; BITMAP_BYTES],
}

impl PinotBlock {
    pub fn new(block_index: u32, initial_w: u16, initial_h_spatial: u16, logical_head: u64) -> Self {
        Self {
            block_index,
            logical_head,
            initial_w,
            initial_h_spatial,
            records: Vec::new(),
            active_bitmap: [0u8; BITMAP_BYTES],
            keyframe_bitmap: [0u8; BITMAP_BYTES],
        }
    }

    pub fn push(&mut self, rec: BeatRecord) {
        let b = rec.beat_in_block;
        debug_assert!(b < BLOCK_BEATS);
        bitmap_set(&mut self.active_bitmap, b);
        if rec.is_keyframe() {
            bitmap_set(&mut self.keyframe_bitmap, b);
        }
        self.records.push(rec);
    }

    pub fn get_beat(&self, beat: u16) -> Option<&BeatRecord> {
        if !bitmap_get(&self.active_bitmap, beat) {
            return None;
        }
        let slot = bitmap_popcount_before(&self.active_bitmap, beat);
        self.records.get(slot)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_BLOCK);
        out.extend_from_slice(&self.block_index.to_le_bytes());
        out.extend_from_slice(&self.logical_head.to_le_bytes());
        out.extend_from_slice(&self.initial_w.to_le_bytes());
        out.extend_from_slice(&self.initial_h_spatial.to_le_bytes());

        let mut offsets = Vec::with_capacity(self.records.len());
        for rec in &self.records {
            offsets.push(out.len());
            rec.encode_archived(&mut out);
        }
        let wide = out.len() >= u16::MAX as usize;
        out.push(u8::from(wide));
        for off in offsets {
            if wide {
                out.extend_from_slice(&(off as u32).to_le_bytes());
            } else {
                out.extend_from_slice(&(off as u16).to_le_bytes());
            }
        }
        out.extend_from_slice(&self.active_bitmap);
        out.extend_from_slice(&self.keyframe_bitmap);
        out
    }

    pub fn decode(src: &[u8]) -> Result<Self> {
        if src.len() < 81 || &src[..4] != MAGIC_BLOCK {
            return Err(Error::Corrupt);
        }
        let block_index = u32::from_le_bytes([src[4], src[5], src[6], src[7]]);
        let logical_head = u64::from_le_bytes(src[8..16].try_into().unwrap());
        let initial_w = u16::from_le_bytes([src[16], src[17]]);
        let initial_h_spatial = u16::from_le_bytes([src[18], src[19]]);

        let footer_start = src.len() - (BITMAP_BYTES * 2);
        let active_bitmap: [u8; BITMAP_BYTES] = src[footer_start..footer_start + BITMAP_BYTES].try_into().unwrap();
        let keyframe_bitmap: [u8; BITMAP_BYTES] = src[footer_start + BITMAP_BYTES..].try_into().unwrap();
        let m = bitmap_popcount(&active_bitmap);
        let mut records = Vec::with_capacity(m);
        let mut pos = 20usize;
        for beat in 0..BLOCK_BEATS {
            if !bitmap_get(&active_bitmap, beat) {
                continue;
            }
            let (rec, n) = BeatRecord::decode(&src[pos..footer_start], beat)?;
            pos += n;
            records.push(rec);
        }
        Ok(Self { block_index, logical_head, initial_w, initial_h_spatial, records, active_bitmap, keyframe_bitmap })
    }
}
