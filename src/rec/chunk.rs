//! A chunk covers up to four minutes.
//!
//! Each chunk begins with one checkpoint, either a full screen or a
//! difference from an earlier full screen. All subsequent states, including
//! displaced rows, are derived from the same ordered operations.
//!
//! While nothing changes, nothing is written: no slice, no chunk.

pub(super) mod overwrites;
mod widths;
use super::frame::Frame;
use super::moves::{Glyphs, FIRST_DEFINED, OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOUSE, OP_XOR, OP_MOVE, OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SCROLL_ROWS, OP_SLICE};
use super::play::{moves_in_beat, Note, Player};
#[cfg(not(target_arch = "wasm32"))]
use super::scroll_index::{ScrollIndex, ScrollRef};
#[cfg(not(target_arch = "wasm32"))]
use super::scrollback::scan_chunk_scrolls;
use super::{put_var, Rd, CHUNK_SLICES, SLICE_BEATS};
#[cfg(not(target_arch = "wasm32"))]
use crate::zstd_native::compress;
#[cfg(not(target_arch = "wasm32"))]
pub(super) use crate::zstd_native::decompress;
#[cfg(target_arch = "wasm32")]
pub(super) use crate::zstd_web::decompress;
use crate::{Error, Result, BEAT_NS};

pub(super) const MAGIC_V6: &[u8; 4] = b"THK6";
/// Magic, time, the base's time and slice, the map, the length
/// uncompressed, the codec, the length stored.
pub(crate) const LEAD_IN: usize = 4 + 8 + 8 + 1 + 2 + 4 + 1 + 4;
const NO_BASE: u8 = 0xff;
const STORED: u8 = 0;
const ZSTD: u8 = 1;
/// The largest chunk a reader accepts, uncompressed.
pub(super) const MAX_RAW: usize = 64 << 20;

/// Makes the record of a finished Format 6 (`THK6`) chunk: the lead-in,
/// then the body and its trailer (glyphs and checkpoint offset),
/// not compressed.
pub(crate) fn seal(start_ns: u64, base: Option<(u64, u8)>, body: Vec<u8>, offsets: &[u32], map: u16, glyphs: &Glyphs) -> Result<Vec<u8>> {
    if body.len() > MAX_RAW { return Err(Error::BudgetExceeded); }
    #[cfg(not(target_arch = "wasm32"))]
    let (mut raw, flag) = {
        let mut runs = overwrites::Overwrites::default();
        scan_chunk_scrolls(start_ns, &body, offsets, Some(&mut runs));
        runs.finish(body)
    };
    #[cfg(target_arch = "wasm32")]
    let (mut raw, flag) = (body, 0);
    let body_len = raw.len();
    put_var(&mut raw, u64::from(glyphs.len() - FIRST_DEFINED));
    for id in FIRST_DEFINED..glyphs.len() {
        let t = glyphs.text(id).expect("defined");
        if t.len() > MAX_RAW.saturating_sub(raw.len()) { return Err(Error::BudgetExceeded); }
        put_var(&mut raw, t.len() as u64);
        raw.extend_from_slice(t);
    }
    raw.push(offsets.len() as u8 | flag);
    for off in offsets {
        raw.extend_from_slice(&off.to_le_bytes());
    }
    raw.extend_from_slice(&u32::try_from(raw.len() - body_len).map_err(|_| Error::BudgetExceeded)?.to_le_bytes());
    if raw.len() > MAX_RAW { return Err(Error::BudgetExceeded); }
    let raw_len = u32::try_from(raw.len()).map_err(|_| Error::BudgetExceeded)?;
    let mut rec = Vec::with_capacity(LEAD_IN + raw.len());
    rec.extend_from_slice(MAGIC_V6);
    rec.extend_from_slice(&start_ns.to_le_bytes());
    rec.extend_from_slice(&base.map_or(0, |(ns, _)| ns).to_le_bytes());
    rec.push(base.map_or(NO_BASE, |(_, slice)| slice));
    rec.extend_from_slice(&map.to_le_bytes());
    rec.extend_from_slice(&raw_len.to_le_bytes());
    rec.push(STORED);
    rec.extend_from_slice(&raw_len.to_le_bytes());
    rec.extend_from_slice(&raw);
    Ok(rec)
}

/// Compresses a chunk record as one piece. It is done once for a chunk,
/// after the chunk closes, and need not be done on the thread that
/// records. A record that is already compressed, or that would be no
/// smaller, comes back as it is.
#[cfg(not(target_arch = "wasm32"))]
pub fn pack(record: &[u8], level: i32) -> Result<Vec<u8>> {
    let lead = LeadIn::parse(record)?;
    let data = record.get(LEAD_IN..lead.len()).ok_or(Error::Corrupt)?;
    if lead.codec != STORED || data.len() != lead.raw_len {
        return Ok(record[..lead.len()].to_vec());
    }
    let Some(z) = compress(data, level)? else { return Ok(record[..lead.len()].to_vec()) };
    let mut rec = Vec::with_capacity(LEAD_IN + z.len());
    rec.extend_from_slice(&record[..LEAD_IN - 5]);
    rec.push(ZSTD);
    rec.extend_from_slice(&(z.len() as u32).to_le_bytes());
    rec.extend_from_slice(&z);
    Ok(rec)
}

/// What a chunk's lead-in says, without reading the chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeadIn {
    pub version: u8,
    pub start_ns: u64,
    pub base: Option<(u64, u8)>,
    /// Bit i is set when the keyframe of slice i is full.
    pub map: u16,
    pub raw_len: usize,
    pub codec: u8,
    pub data_len: usize,
}

impl LeadIn {
    /// The whole record's length.
    #[allow(clippy::len_without_is_empty)] // a record is never empty
    pub fn len(&self) -> usize {
        LEAD_IN + self.data_len
    }

    /// True when the chunk payload is stored compressed (not `STORED`).
    pub fn is_compressed(&self) -> bool {
        self.codec != STORED
    }

    pub fn parse(bytes: &[u8]) -> Result<LeadIn> {
        let mut rd = Rd::new(bytes);
        let magic = rd.take(4)?;
        if magic != MAGIC_V6 {
            return Err(if magic.starts_with(b"THK") { Error::Unsupported } else { Error::Corrupt });
        }
        let version = 6;
        let start_ns = u64::from_le_bytes(rd.take(8)?.try_into().expect("8 bytes"));
        let base_ns = u64::from_le_bytes(rd.take(8)?.try_into().expect("8 bytes"));
        let base = match rd.byte()? {
            NO_BASE => None,
            slice if usize::from(slice) < CHUNK_SLICES && base_ns < start_ns => Some((base_ns, slice)),
            _ => return Err(Error::Corrupt),
        };
        let map = u16::from_le_bytes(rd.take(2)?.try_into().expect("2 bytes"));
        let raw_len = u32::from_le_bytes(rd.take(4)?.try_into().expect("4 bytes")) as usize;
        let codec = rd.byte()?;
        let data_len = u32::from_le_bytes(rd.take(4)?.try_into().expect("4 bytes")) as usize;
        // The first keyframe is full, or the chunk leans on another.
        if raw_len > MAX_RAW || data_len > MAX_RAW {
            return Err(Error::BudgetExceeded);
        }
        if raw_len < 10 || data_len == 0 || data_len > raw_len || codec > super::seed::SEEDED
            || codec == STORED && data_len != raw_len || map != u16::from(base.is_none()) {
            return Err(Error::Corrupt);
        }
        Ok(LeadIn { version, start_ns, base, map, raw_len, codec, data_len })
    }
}

/// A closed chunk, read back.
pub struct Chunk {
    pub version: u8,
    /// The time of the chunk's first beat.
    pub start_ns: u64,
    base: Option<(u64, u8)>,
    raw: Vec<u8>,
    body_len: usize,
    offsets: Vec<u32>,
    map: u16,
    glyphs: Glyphs,
    #[cfg(not(target_arch = "wasm32"))]
    scrolls: std::sync::OnceLock<ScrollIndex>,
    activity: std::sync::OnceLock<Vec<u16>>,
}

impl Chunk {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn body(&self) -> &[u8] {
        &self.raw[..self.body_len]
    }

    /// Format version of this chunk.
    pub fn version(&self) -> u8 {
        self.version
    }

    /// Spatially derived scroll index for this chunk.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn scrolls(&self) -> &[ScrollRef] {
        &self.scrolls.get_or_init(|| scan_chunk_scrolls(self.start_ns, self.body(), &self.offsets, None)).entries
    }

    /// Reads one chunk record from the front of `bytes`. Also gives the
    /// record's length, so the next record can be found.
    pub fn parse(bytes: &[u8]) -> Result<(Chunk, usize)> {
        let lead = LeadIn::parse(bytes)?;
        let LeadIn { version, start_ns, base, map, raw_len, codec, .. } = lead;
        let data = bytes.get(LEAD_IN..lead.len()).ok_or(Error::Corrupt)?;
        let raw = match codec {
            STORED if data.len() == raw_len => data.to_vec(),
            ZSTD => decompress(data, raw_len)?,
            _ => return Err(Error::Corrupt),
        };
        let tl = raw.len().checked_sub(4).ok_or(Error::Corrupt)?;
        let trailer = u32::from_le_bytes(raw[tl..].try_into().expect("4 bytes")) as usize;
        let body_len = tl.checked_sub(trailer).ok_or(Error::Corrupt)?;
        let mut t = Rd::new(&raw[body_len..tl]);
        let mut glyphs = Glyphs::default();
        for _ in 0..t.var32()? {
            let n = usize::try_from(t.var()?).map_err(|_| Error::Corrupt)?;
            glyphs.define(t.take(n)?)?;
        }
        let slices = t.byte()?;
        let expanded = if slices & overwrites::FLAG != 0 {
            Some(overwrites::expand(&raw[..body_len])?)
        } else { None };
        let body_len = expanded.as_ref().map_or(body_len, Vec::len);
        let n = usize::from(slices & !overwrites::FLAG);
        if n == 0 || n > CHUNK_SLICES {
            return Err(Error::Corrupt);
        }
        let mut offsets = Vec::with_capacity(n);
        for _ in 0..n {
            let off = u32::from_le_bytes(t.take(4)?.try_into().expect("4 bytes"));
            if off as usize > body_len || offsets.last().is_some_and(|&p| p > off) {
                return Err(Error::Corrupt);
            }
            offsets.push(off);
        }
        if !t.end() || u32::from(map) >> n != 0 {
            return Err(Error::Corrupt);
        }
        Ok((
            Chunk {
                version,
                start_ns,
                base,
                raw: expanded.unwrap_or(raw),
                body_len,
                offsets,
                map,
                glyphs,
                #[cfg(not(target_arch = "wasm32"))]
                scrolls: Default::default(),
                activity: Default::default(),
            },
            lead.len(),
        ))
    }

    /// Reads a chunk that was never closed, from its bytes as they were
    /// written: the chunk still being recorded, or the one a crash left.
    /// A move or keyframe cut short at the end is dropped. `base`: the
    /// chunk it leans on, if `leans` names one.
    pub fn from_tail(start_ns: u64, leans: Option<(u64, u8)>, mut body: Vec<u8>, base: Option<&Chunk>) -> Result<Chunk> {
        if body.len() > MAX_RAW { return Err(Error::BudgetExceeded); }
        let base = match leans {
            Some((ns, _)) => Some(base.filter(|b| b.start_ns == ns).ok_or(Error::NotFound)?),
            None => None,
        };
        let mut glyphs = base.map_or_else(Glyphs::default, |b| b.glyphs.clone());
        let full = match (leans, base) {
            (Some((ns, 0)), Some(b)) if ns < start_ns => Some(b.full_at(0)?),
            (None, None) => None,
            _ => return Err(Error::Corrupt),
        };
        let mut rd = Rd::new(&body);
        let mut scratch = Frame::new(1, 1);
        let defined = Player::default().run_defining(&mut rd, &mut scratch, &mut glyphs, 0, None)?;
        if !defined || rd.i == 0 || body[rd.i - 1] != OP_SLICE {
            return Err(Error::Corrupt);
        }
        let offsets = vec![rd.i as u32];
        let map = u16::from(full.is_none());
        if rd.b.get(rd.i).map(|byte| u16::from(byte & 1)) != Some(map) {
            return Err(Error::Corrupt);
        }
        let mut frame = Frame::decode(&mut rd, full.as_ref())?;
        let mut player = Player::default();
        // A torn final move is excluded from the recoverable prefix.
        let _ = player.run_defining(&mut rd, &mut frame, &mut glyphs, u32::MAX, None);
        let cut = player.good;
        body.truncate(cut);
        let body_len = body.len();
        Ok(Chunk {
            version: 6,
            start_ns,
            base: leans,
            raw: body,
            body_len,
            offsets,
            map,
            glyphs,
            #[cfg(not(target_arch = "wasm32"))]
            scrolls: Default::default(),
            activity: Default::default(),
        })
    }

    /// This chunk as a closed record, not compressed.
    pub fn record(&self) -> Result<Vec<u8>> {
        seal(self.start_ns, self.base, self.raw[..self.body_len].to_vec(), &self.offsets, self.map, &self.glyphs)
    }

    /// How many beats this chunk covers: one past the last beat in which
    /// something changed.
    pub fn beats(&self) -> Result<u32> {
        // A delta checkpoint can only be interpreted against its exact
        // base. Reading timing information never needs to apply a write.
        self.scan_timing(|_, _| {})
    }

    /// Number of checkpoints in this chunk.
    pub fn slices(&self) -> usize {
        self.offsets.len()
    }

    /// Bit i is set when the keyframe of slice i is full.
    pub fn map(&self) -> u16 {
        self.map
    }

    /// The code page: the text of each character number.
    pub fn glyphs(&self) -> &Glyphs {
        &self.glyphs
    }

    /// The chunk this one leans on, by its time, and the slice there that
    /// holds the full keyframe. None when this chunk stands alone.
    pub fn base(&self) -> Option<(u64, usize)> {
        self.base.map(|(ns, slice)| (ns, usize::from(slice)))
    }

    pub(crate) fn full_at_with_pos(&self, slice: usize) -> Result<(Frame, usize)> {
        if slice >= self.slices() || self.map >> slice & 1 == 0 {
            return Err(Error::Corrupt);
        }
        let mut rd = Rd::new(&self.raw[..self.body_len]);
        rd.i = self.offsets[slice] as usize;
        let f = Frame::decode(&mut rd, None)?;
        Ok((f, rd.i))
    }

    fn full_at(&self, slice: usize) -> Result<Frame> {
        Ok(self.full_at_with_pos(slice)?.0)
    }

    pub(crate) fn diff_at_with_pos(&self, slice: usize, base_full: &Frame) -> Result<(Frame, usize)> {
        if slice >= self.slices() {
            return Err(Error::Corrupt);
        }
        let mut rd = Rd::new(&self.raw[..self.body_len]);
        rd.i = self.offsets[slice] as usize;
        let f = Frame::decode(&mut rd, Some(base_full))?;
        Ok((f, rd.i))
    }

    pub(super) fn slice_record(&self, slice: usize) -> &[u8] {
        &self.slice_bytes(slice)[self.offsets[slice] as usize..]
    }

    pub(crate) fn slice_bytes(&self, slice: usize) -> &[u8] {
        let end = self.offsets.get(slice + 1).map_or(self.body_len, |&o| o as usize);
        &self.raw[..end]
    }

    /// The keyframe of a slice, and where its moves begin. `base`: the
    /// chunk `base()` names, needed while no keyframe of this chunk up to
    /// the slice is full.
    fn keyframe(&self, slice: usize, base: Option<&Chunk>) -> Result<(Frame, usize)> {
        let mut rd = Rd::new(&self.raw[..self.body_len]);
        let base = match (0..=slice).rev().find(|&i| self.map >> i & 1 == 1) {
            Some(full) => {
                rd.i = self.offsets[full] as usize;
                let f = Frame::decode(&mut rd, None)?;
                if full == slice {
                    return Ok((f, rd.i));
                }
                f
            }
            None => {
                let (ns, at) = self.base.ok_or(Error::Corrupt)?;
                base.filter(|b| b.start_ns == ns).ok_or(Error::NotFound)?.full_at(usize::from(at))?
            }
        };
        rd.i = self.offsets[slice] as usize;
        let f = Frame::decode(&mut rd, Some(&base))?;
        Ok((f, rd.i))
    }

    /// The screen as a slice begins: its keyframe, before any move.
    pub fn slice_start(&self, slice: usize, base: Option<&Chunk>) -> Result<Frame> {
        if slice >= self.slices() {
            return Err(Error::InvalidArg);
        }
        Ok(self.keyframe(slice, base)?.0)
    }

    /// The screen at the end of a beat of this chunk (0..3840): one full
    /// checkpoint, at most one difference, and the moves of this chunk. With `notes`, also what those moves replaced, so the
    /// caller can step backward from there. `base`: the chunk `base()`
    /// names, if any.
    pub fn seek(&self, beat: u32, base: Option<&Chunk>, notes: Option<&mut Vec<Note>>) -> Result<Frame> {
        self.seek_part(beat, 1.0, base, notes)
    }

    /// `seek` with only the first `part` (0 to 1) of the beat's own moves,
    /// so that a player can spread a beat's moves across the beat, in the
    /// order they were made, as web/reader.js `to` does.
    pub fn seek_part(&self, beat: u32, part: f64, base: Option<&Chunk>, mut notes: Option<&mut Vec<Note>>) -> Result<Frame> {
        let slice = ((beat / SLICE_BEATS) as usize).min(self.slices() - 1);
        let past = (beat / SLICE_BEATS) as usize > slice;
        let until = if past { SLICE_BEATS } else { beat % SLICE_BEATS };
        let (mut f, start) = self.keyframe(slice, base)?;
        let mut rd = Rd::new(self.slice_bytes(slice));
        rd.i = start;
        let mut p = Player::default();
        if !past && part < 1.0 {
            // To the beat's first move, then as many of its moves as the
            // part reaches.
            p.limit = Some(0);
            p.run(&mut rd, &mut f, &self.glyphs, until, notes.as_deref_mut())?;
            if p.beat != until {
                return Ok(f); // the beat has no moves
            }
            let total = moves_in_beat(rd.b, rd.i)?;
            p.limit = Some((part.max(0.0) * total as f64) as usize);
        }
        p.run(&mut rd, &mut f, &self.glyphs, until, notes)?;
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rec::frame::Frame;
    use crate::rec::moves::{Glyphs, MoveWriter};
    use crate::rec::{Cell, L_GLYPH};

    /// An invalid XOR result must never silently replace a cell.
    #[test]
    fn a_number_past_the_code_page_is_corrupt() {
        let glyphs = Glyphs::default();
        let (mut frame, mut w, mut body) = (Frame::new(1, 4), MoveWriter::default(), Vec::new());
        MoveWriter::slice_end(&mut body); // the definitions end
        let offsets = [body.len() as u32];
        frame.encode_full(&mut body);
        let cell = |g: u32| -> Cell {
            let mut c = Cell::default();
            c[L_GLYPH] = g;
            c
        };
        let a = glyphs.find(b"a").unwrap();
        w.write(&mut body, &mut frame, 0, 0, &[cell(glyphs.len() + 17), cell(a)]).unwrap();
        let bytes = seal(0, None, body, &offsets, 1, &glyphs).unwrap();
        let (c, _) = Chunk::parse(&bytes).unwrap();
        assert_eq!(c.seek(0, None, None).unwrap_err(), Error::Corrupt);
    }
}
