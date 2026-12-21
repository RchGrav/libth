//! Section 5.2 15-second (`240`-beat) `PNK1` block container with sparse
//! offset directory and fixed 60-byte `ActiveBeatBitmap` + `KeyframeBitmap` footer.

use super::glyphs::GlyphSnapshot;
use super::mouse::MouseEvent;
use super::scrollback::ScrollSlice;
use super::{
    bitmap_get, bitmap_popcount, bitmap_popcount_before, bitmap_set, get_varint, put_varint,
    BITMAP_BYTES, BLOCK_BEATS, MAGIC_BLOCK,
};
use crate::{Error, Result};

pub mod flags {
    pub const KEYFRAME: u8 = 1 << 0;
    pub const ANCHOR: u8 = 1 << 1;
    /// bit 2..=3 hold RecordMode (0=Fixed, 1=ScrollbackSplit, 2=HybridComposer).
    pub const MODE_SHIFT: u8 = 2;
    pub const MODE_MASK: u8 = 0b11 << 2;
    pub const HAS_SCROLL: u8 = 1 << 4;
    pub const HAS_CURSOR: u8 = 1 << 5;
    pub const HAS_MOUSE: u8 = 1 << 6;
    pub const HAS_SUBBEAT: u8 = 1 << 7;
}

pub mod flags2 {
    pub const HAS_EXTRA: u8 = 1 << 0;
    pub const HAS_GLYPHS: u8 = 1 << 1;
    pub const IS_RESIZE_BARRIER: u8 = 1 << 2;
    pub const IS_ALT_BARRIER: u8 = 1 << 3;
    /// Optional beat-to-beat delta `B_{A-1} ^ B_A` on Tier-1 Anchor records so
    /// backward seeking from `A_next` lands bit-exactly on `A_next - 1`.
    pub const HAS_ANCHOR_PREV: u8 = 1 << 4;
}

/// Optional `HasExtra` metadata for mode/geometry transitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtraMeta {
    pub mouse_mode: Option<u8>,
    pub footer_rows: Option<u16>,
    pub inherited_rows: Option<u16>,
    pub rows: Option<u16>,
    pub cols: Option<u16>,
    pub active_screen: Option<u8>,
}

impl ExtraMeta {
    pub fn encode(&self, out: &mut Vec<u8>) {
        let mut mask = 0u8;
        if self.mouse_mode.is_some() { mask |= 1 << 0; }
        if self.footer_rows.is_some() { mask |= 1 << 1; }
        if self.inherited_rows.is_some() { mask |= 1 << 2; }
        if self.rows.is_some() && self.cols.is_some() { mask |= 1 << 3; }
        if self.active_screen.is_some() { mask |= 1 << 4; }
        out.push(mask);
        if let Some(m) = self.mouse_mode { out.push(m); }
        if let Some(f) = self.footer_rows { out.extend_from_slice(&f.to_le_bytes()); }
        if let Some(i) = self.inherited_rows { out.extend_from_slice(&i.to_le_bytes()); }
        if let (Some(r), Some(c)) = (self.rows, self.cols) {
            out.extend_from_slice(&r.to_le_bytes());
            out.extend_from_slice(&c.to_le_bytes());
        }
        if let Some(a) = self.active_screen { out.push(a); }
    }

    pub fn decode(src: &[u8]) -> Option<(Self, usize)> {
        let mask = *src.first()?;
        let mut off = 1usize;
        let mut meta = Self::default();
        if mask & (1 << 0) != 0 {
            meta.mouse_mode = Some(*src.get(off)?);
            off += 1;
        }
        if mask & (1 << 1) != 0 {
            meta.footer_rows = Some(u16::from_le_bytes([*src.get(off)?, *src.get(off + 1)?]));
            off += 2;
        }
        if mask & (1 << 2) != 0 {
            meta.inherited_rows = Some(u16::from_le_bytes([*src.get(off)?, *src.get(off + 1)?]));
            off += 2;
        }
        if mask & (1 << 3) != 0 {
            meta.rows = Some(u16::from_le_bytes([*src.get(off)?, *src.get(off + 1)?]));
            meta.cols = Some(u16::from_le_bytes([*src.get(off + 2)?, *src.get(off + 3)?]));
            off += 4;
        }
        if mask & (1 << 4) != 0 {
            meta.active_screen = Some(*src.get(off)?);
            off += 1;
        }
        Some((meta, off))
    }
}

/// One sub-beat delta entry reusing Section 4.3 planar XOR encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubBeatEntry {
    pub subtick: u8,
    pub payload: Vec<u8>,
}

/// One active beat, Tier-1 anchor, or Tier-0 full keyframe record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BeatRecord {
    pub beat_in_block: u16,
    pub flags: u8,
    pub flags2: u8,
    pub cursor: Option<(u16, u16, u8)>,
    pub scrolls: Vec<ScrollSlice>,
    pub extra: Option<ExtraMeta>,
    pub glyphs: Option<GlyphSnapshot>,
    /// Intra-epoch glyph additions for non-keyframe beats.
    pub glyph_adds: Vec<(u32, String)>,
    pub payload: Vec<u8>,
    /// On Tier-1 Anchors: `B_{A-1} ^ B_A` enabling exact backward seek from `A_next`.
    pub anchor_prev_payload: Vec<u8>,
    pub subbeats: Vec<SubBeatEntry>,
    pub mouse: Vec<MouseEvent>,
}

impl BeatRecord {
    #[inline]
    pub fn is_keyframe(&self) -> bool {
        (self.flags & flags::KEYFRAME) != 0
    }

    #[inline]
    pub fn is_anchor(&self) -> bool {
        (self.flags & flags::ANCHOR) != 0
    }

    #[inline]
    pub fn is_barrier(&self) -> bool {
        (self.flags2 & (flags2::IS_RESIZE_BARRIER | flags2::IS_ALT_BARRIER)) != 0
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        let mut f = self.flags & 0x0f;
        if !self.scrolls.is_empty() { f |= flags::HAS_SCROLL; }
        if self.cursor.is_some() { f |= flags::HAS_CURSOR; }
        if !self.mouse.is_empty() { f |= flags::HAS_MOUSE; }
        if !self.subbeats.is_empty() { f |= flags::HAS_SUBBEAT; }
        let mut f2 = self.flags2 & (flags2::IS_RESIZE_BARRIER | flags2::IS_ALT_BARRIER);
        if self.extra.is_some() { f2 |= flags2::HAS_EXTRA; }
        if self.glyphs.is_some() || !self.glyph_adds.is_empty() { f2 |= flags2::HAS_GLYPHS; }
        if !self.anchor_prev_payload.is_empty() { f2 |= flags2::HAS_ANCHOR_PREV; }

        out.push(f);
        out.push(f2);
        if let Some((r, c, cf)) = self.cursor {
            out.extend_from_slice(&r.to_le_bytes());
            out.extend_from_slice(&c.to_le_bytes());
            out.push(cf);
        }
        if !self.scrolls.is_empty() {
            put_varint(out, self.scrolls.len() as u64);
            for s in &self.scrolls {
                s.encode(out);
            }
        }
        if let Some(e) = &self.extra {
            e.encode(out);
        }
        if f2 & flags2::HAS_GLYPHS != 0 {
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
        put_varint(out, self.payload.len() as u64);
        out.extend_from_slice(&self.payload);
        if !self.anchor_prev_payload.is_empty() {
            put_varint(out, self.anchor_prev_payload.len() as u64);
            out.extend_from_slice(&self.anchor_prev_payload);
        }
        if !self.subbeats.is_empty() {
            put_varint(out, self.subbeats.len() as u64);
            for sb in &self.subbeats {
                out.push(sb.subtick & 63);
                put_varint(out, sb.payload.len() as u64);
                out.extend_from_slice(&sb.payload);
            }
        }
        if !self.mouse.is_empty() {
            put_varint(out, self.mouse.len() as u64);
            for m in &self.mouse {
                out.extend_from_slice(&m.encode());
            }
        }
    }

    pub fn decode(src: &[u8], beat_in_block: u16) -> Result<(Self, usize)> {
        if src.len() < 2 {
            return Err(Error::Corrupt);
        }
        let f = src[0];
        let f2 = src[1];
        let mut off = 2usize;
        let cursor = if f & flags::HAS_CURSOR != 0 {
            if off + 5 > src.len() { return Err(Error::Corrupt); }
            let r = u16::from_le_bytes([src[off], src[off + 1]]);
            let c = u16::from_le_bytes([src[off + 2], src[off + 3]]);
            let cf = src[off + 4];
            off += 5;
            Some((r, c, cf))
        } else {
            None
        };
        let mut scrolls = Vec::new();
        if f & flags::HAS_SCROLL != 0 {
            let (scnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            for _ in 0..usize::try_from(scnt).map_err(|_| Error::Corrupt)? {
                let (s, n) = ScrollSlice::decode(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                scrolls.push(s);
            }
        }
        let extra = if f2 & flags2::HAS_EXTRA != 0 {
            let (e, n) = ExtraMeta::decode(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            Some(e)
        } else {
            None
        };
        let mut glyphs = None;
        let mut glyph_adds = Vec::new();
        if f2 & flags2::HAS_GLYPHS != 0 {
            let kind = *src.get(off).ok_or(Error::Corrupt)?;
            off += 1;
            if kind == 1 {
                let (snap, n) = GlyphSnapshot::decode(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                glyphs = Some(snap);
            } else {
                let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                for _ in 0..usize::try_from(cnt).map_err(|_| Error::Corrupt)? {
                    let (id, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                    off += n;
                    let (len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                    off += n;
                    let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
                    if off + len > src.len() { return Err(Error::Corrupt); }
                    let s = std::str::from_utf8(&src[off..off + len])
                        .map_err(|_| Error::Corrupt)?
                        .to_owned();
                    off += len;
                    glyph_adds.push((id as u32, s));
                }
            }
        }
        let (plen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
        off += n;
        let plen = usize::try_from(plen).map_err(|_| Error::Corrupt)?;
        if off + plen > src.len() { return Err(Error::Corrupt); }
        let payload = src[off..off + plen].to_vec();
        off += plen;

        let anchor_prev_payload = if f2 & flags2::HAS_ANCHOR_PREV != 0 {
            let (aplen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let aplen = usize::try_from(aplen).map_err(|_| Error::Corrupt)?;
            if off + aplen > src.len() { return Err(Error::Corrupt); }
            let v = src[off..off + aplen].to_vec();
            off += aplen;
            v
        } else {
            Vec::new()
        };

        let mut subbeats = Vec::new();
        if f & flags::HAS_SUBBEAT != 0 {
            let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            for _ in 0..usize::try_from(cnt).map_err(|_| Error::Corrupt)? {
                let subtick = *src.get(off).ok_or(Error::Corrupt)?;
                off += 1;
                let (slen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let slen = usize::try_from(slen).map_err(|_| Error::Corrupt)?;
                if off + slen > src.len() { return Err(Error::Corrupt); }
                subbeats.push(SubBeatEntry {
                    subtick,
                    payload: src[off..off + slen].to_vec(),
                });
                off += slen;
            }
        }

        let mut mouse = Vec::new();
        if f & flags::HAS_MOUSE != 0 {
            let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            for _ in 0..usize::try_from(cnt).map_err(|_| Error::Corrupt)? {
                if off + 8 > src.len() { return Err(Error::Corrupt); }
                mouse.push(MouseEvent::decode(&src[off..off + 8]).ok_or(Error::Corrupt)?);
                off += 8;
            }
        }

        Ok((
            Self {
                beat_in_block,
                flags: f,
                flags2: f2,
                cursor,
                scrolls,
                extra,
                glyphs,
                glyph_adds,
                payload,
                anchor_prev_payload,
                subbeats,
                mouse,
            },
            off,
        ))
    }
}

/// 15-second (240-beat) sparse block container (`PNK1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinotBlock {
    pub block_index: u32,
    pub scrollback_stream_offset: u64,
    pub initial_rows: u16,
    pub initial_cols: u16,
    pub records: Vec<BeatRecord>,
    pub active_bitmap: [u8; BITMAP_BYTES],
    pub keyframe_bitmap: [u8; BITMAP_BYTES],
}

impl PinotBlock {
    pub fn new(block_index: u32, rows: u16, cols: u16, scrollback_offset: u64) -> Self {
        Self {
            block_index,
            scrollback_stream_offset: scrollback_offset,
            initial_rows: rows,
            initial_cols: cols,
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

    pub fn is_idle_after_zero(&self) -> bool {
        let total = bitmap_popcount(&self.active_bitmap);
        total == 0 || (total == 1 && bitmap_get(&self.active_bitmap, 0))
    }

    pub fn get_beat(&self, beat: u16) -> Option<&BeatRecord> {
        if !bitmap_get(&self.active_bitmap, beat) {
            return None;
        }
        let slot = bitmap_popcount_before(&self.active_bitmap, beat);
        self.records.get(slot)
    }

    /// Encode with 16B header + records + compact u16/u32 offset directory + 60B footer.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_BLOCK);
        out.extend_from_slice(&self.block_index.to_le_bytes());
        out.extend_from_slice(&self.scrollback_stream_offset.to_le_bytes());
        out.extend_from_slice(&self.initial_rows.to_le_bytes());
        out.extend_from_slice(&self.initial_cols.to_le_bytes());

        let mut offsets = Vec::with_capacity(self.records.len());
        for rec in &self.records {
            offsets.push(out.len());
            rec.encode(&mut out);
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
        // 4 magic + 16 header + 1 dir-width + 60 bitmap footer = 81 min bytes.
        if src.len() < 81 || &src[..4] != MAGIC_BLOCK {
            return Err(Error::Corrupt);
        }
        let block_index = u32::from_le_bytes([src[4], src[5], src[6], src[7]]);
        let scrollback_stream_offset = u64::from_le_bytes(src[8..16].try_into().unwrap());
        let initial_rows = u16::from_le_bytes([src[16], src[17]]);
        let initial_cols = u16::from_le_bytes([src[18], src[19]]);

        let footer_start = src.len() - (BITMAP_BYTES * 2);
        let active_bitmap: [u8; BITMAP_BYTES] = src[footer_start..footer_start + BITMAP_BYTES]
            .try_into()
            .unwrap();
        let keyframe_bitmap: [u8; BITMAP_BYTES] = src[footer_start + BITMAP_BYTES..]
            .try_into()
            .unwrap();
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
        Ok(Self {
            block_index,
            scrollback_stream_offset,
            initial_rows,
            initial_cols,
            records,
            active_bitmap,
            keyframe_bitmap,
        })
    }
}
