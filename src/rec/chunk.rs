//! Chunks: four minutes of recording.
//!
//! A chunk is written uncompressed as it happens, and compressed once, as
//! one piece, when it closes. Its lead-in holds its time. Its body is 16
//! slices of 15 seconds; each slice is a keyframe, then the moves of its
//! 240 beats. A two-byte map says which keyframes are full. A keyframe that
//! is not full is the difference from the most recent full one before it,
//! which may be in an earlier chunk: a terminal that changes a few cells
//! now and then does not pay for a whole screen in every chunk. Such a
//! chunk names, in its lead-in, the chunk and slice it leans on, and keeps
//! that chunk's code page.
//!
//! While nothing changes, nothing is written: no slice, no chunk.

use super::frame::Frame;
use super::moves::{Glyphs, FIRST_DEFINED, OP_BEAT, OP_BEATS, OP_BELL, OP_BLANK, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOVE, OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SLICE};
use super::play::{moves_in_beat, Note, Player};
#[cfg(not(target_arch = "wasm32"))]
use super::scroll_index::{ScrollIndex, ScrollRef};
#[cfg(not(target_arch = "wasm32"))]
use super::scrollback::scan_chunk_scrolls;
use super::{put_var, Rd, CHUNK_SLICES, SLICE_BEATS};
#[cfg(not(target_arch = "wasm32"))]
use crate::zstd_native::{compress, decompress};
#[cfg(target_arch = "wasm32")]
use crate::zstd_web::decompress;
use crate::{Error, Result, BEAT_NS};

const MAGIC_V5: &[u8; 4] = b"THK5";
const MAGIC_V6: &[u8; 4] = b"THK6";
/// Magic, time, the base's time and slice, the map, the length
/// uncompressed, the codec, the length stored.
pub(crate) const LEAD_IN: usize = 4 + 8 + 8 + 1 + 2 + 4 + 1 + 4;
const NO_BASE: u8 = 0xff;
const STORED: u8 = 0;
const ZSTD: u8 = 1;
/// The largest chunk a reader accepts, uncompressed.
const MAX_RAW: usize = 1 << 30;

/// Makes the record of a finished Format 6 (`THK6`) chunk: the lead-in,
/// then the body and its trailer (glyphs, slice offsets, and scroll index),
/// not compressed.
pub(crate) fn seal(start_ns: u64, base: Option<(u64, u8)>, body: Vec<u8>, offsets: &[u32], map: u16, glyphs: &Glyphs) -> Result<Vec<u8>> {
    #[cfg(not(target_arch = "wasm32"))]
    let scroll_bytes = scan_chunk_scrolls(start_ns, &body, offsets).encode();
    #[cfg(target_arch = "wasm32")]
    let scroll_bytes: Vec<u8> = vec![0];
    let mut raw = body;
    let body_len = raw.len();
    put_var(&mut raw, u64::from(glyphs.len() - FIRST_DEFINED));
    for id in FIRST_DEFINED..glyphs.len() {
        let t = glyphs.text(id).expect("defined");
        put_var(&mut raw, t.len() as u64);
        raw.extend_from_slice(t);
    }
    raw.push(offsets.len() as u8);
    for off in offsets {
        raw.extend_from_slice(&off.to_le_bytes());
    }
    raw.extend_from_slice(&u32::try_from(scroll_bytes.len()).map_err(|_| Error::BudgetExceeded)?.to_le_bytes());
    raw.extend_from_slice(&scroll_bytes);
    raw.extend_from_slice(&u32::try_from(raw.len() - body_len).map_err(|_| Error::BudgetExceeded)?.to_le_bytes());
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
        let version = if magic == MAGIC_V5 {
            5
        } else if magic == MAGIC_V6 {
            6
        } else {
            return Err(Error::Corrupt);
        };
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
        if raw_len > MAX_RAW || (map & 1 == 1) != base.is_none() {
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
    scrolls: ScrollIndex,
}

impl Chunk {
    /// Format version of this chunk (`5` for `THK5`, `6` for `THK6`).
    pub fn version(&self) -> u8 {
        self.version
    }

    /// Spatially derived scroll index for this chunk.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn scrolls(&self) -> &[ScrollRef] {
        &self.scrolls.entries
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
        let n = usize::from(t.byte()?);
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
        #[cfg(not(target_arch = "wasm32"))]
        let scrolls = if version >= 6 {
            let slen = u32::from_le_bytes(t.take(4)?.try_into().expect("4 bytes")) as usize;
            ScrollIndex::decode(t.take(slen)?)?
        } else {
            scan_chunk_scrolls(start_ns, &raw[..body_len], &offsets)
        };
        #[cfg(target_arch = "wasm32")]
        if version >= 6 {
            let slen = u32::from_le_bytes(t.take(4)?.try_into().expect("4 bytes")) as usize;
            let _ = t.take(slen)?;
        }
        if !t.end() || u32::from(map) >> n != 0 {
            return Err(Error::Corrupt);
        }
        Ok((
            Chunk {
                version,
                start_ns,
                base,
                raw,
                body_len,
                offsets,
                map,
                glyphs,
                #[cfg(not(target_arch = "wasm32"))]
                scrolls,
            },
            lead.len(),
        ))
    }

    /// Reads a chunk that was never closed, from its bytes as they were
    /// written: the chunk still being recorded, or the one a crash left.
    /// A move or keyframe cut short at the end is dropped. `base`: the
    /// chunk it leans on, if `leans` names one.
    pub fn from_tail(start_ns: u64, leans: Option<(u64, u8)>, mut body: Vec<u8>, base: Option<&Chunk>) -> Result<Chunk> {
        let base = match leans {
            Some((ns, _)) => Some(base.filter(|b| b.start_ns == ns).ok_or(Error::NotFound)?),
            None => None,
        };
        let mut glyphs = base.map_or_else(Glyphs::default, |b| b.glyphs.clone());
        let mut full = match (leans, base) {
            (Some((_, slice)), Some(b)) => Some(b.full_at(usize::from(slice))?),
            _ => None,
        };
        let (mut offsets, mut map, mut cut) = (Vec::new(), 0u16, 0usize);
        {
            let mut rd = Rd::new(&body);
            let mut scratch = Frame::new(1, 1);
            let mut p = Player::default();
            let defined = p.run_defining(&mut rd, &mut scratch, &mut glyphs, 0, None).unwrap_or(false);
            if defined && rd.i > 0 && rd.b[rd.i - 1] == 243 {
                cut = rd.i;
                while !rd.end() && offsets.len() < CHUNK_SLICES {
                    let at = rd.i;
                    let Ok(mut f) = Frame::decode(&mut rd, full.as_ref()) else { break };
                    if rd.b[at] & 1 == 1 {
                        map |= 1 << offsets.len();
                        full = Some(f.clone());
                    }
                    offsets.push(at as u32);
                    let mut p = Player::default();
                    let whole = p.run_defining(&mut rd, &mut f, &mut glyphs, u32::MAX, None).is_ok();
                    cut = p.good;
                    if !whole {
                        break;
                    }
                }
            }
        }
        if offsets.is_empty() {
            return Err(Error::Corrupt);
        }
        body.truncate(cut);
        let body_len = body.len();
        #[cfg(not(target_arch = "wasm32"))]
        let scrolls = scan_chunk_scrolls(start_ns, &body, &offsets);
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
            scrolls,
        })
    }

    /// This chunk as a closed record, not compressed.
    pub fn record(&self) -> Result<Vec<u8>> {
        seal(self.start_ns, self.base, self.raw[..self.body_len].to_vec(), &self.offsets, self.map, &self.glyphs)
    }

    /// How many beats this chunk covers: one past the last beat in which
    /// something changed.
    pub fn beats(&self) -> Result<u32> {
        let last = self.slices() - 1;
        let mut rd = Rd::new(&self.raw[..self.body_len]);
        rd.i = self.offsets[last] as usize;
        // Only the beat marks matter, so a blank screen of the right
        // size stands in for the keyframe a difference was made from.
        let mut head = Rd::new(&self.raw[..self.body_len]);
        head.i = rd.i + 1;
        let rows = u16::try_from(head.var()?).map_err(|_| Error::Corrupt)?;
        let cols = u16::try_from(head.var()?).map_err(|_| Error::Corrupt)?;
        if usize::from(rows) * usize::from(cols) > super::frame::MAX_CELLS {
            return Err(Error::Corrupt);
        }
        let mut f = Frame::decode(&mut rd, Some(&Frame::new(rows, cols)))?;
        let mut p = Player::default();
        p.run(&mut rd, &mut f, &self.glyphs, u32::MAX, None)?;
        Ok(last as u32 * SLICE_BEATS + p.beat + 1)
    }

    /// Terminal widths across this chunk as `(time_ns, cols)` pairs, from
    /// each slice's keyframe and every resize move, without decoding frames.
    pub(crate) fn widths(&self) -> Result<Vec<(u64, u16)>> {
        let mut out: Vec<(u64, u16)> = Vec::new();
        let push = |out: &mut Vec<(u64, u16)>, t: u64, cols: u16| {
            if out.last().is_some_and(|&(pt, _)| pt == t) {
                out.pop();
            }
            if out.last().is_none_or(|&(_, w)| w != cols) {
                out.push((t, cols));
            }
        };
        for slice in 0..self.slices() {
            let end = self.offsets.get(slice + 1).map_or(self.body_len, |&o| o as usize);
            let mut rd = Rd::new(&self.raw[..end]);
            rd.i = self.offsets[slice] as usize;
            let cols = Frame::skip(&mut rd)?;
            let slice_ns = self.start_ns + slice as u64 * u64::from(SLICE_BEATS) * BEAT_NS;
            push(&mut out, slice_ns, cols);
            let mut beat = 0u32;
            while !rd.end() {
                match rd.byte()? {
                    0..=223 | OP_NEXT_ROW | OP_BELL | OP_ONE | OP_BLANK => {}
                    OP_BEAT => beat = beat.checked_add(1).ok_or(Error::Corrupt)?,
                    OP_BEATS => beat = beat.checked_add(rd.var32()?).ok_or(Error::Corrupt)?,
                    OP_MOVE => {
                        rd.var()?;
                        rd.var()?;
                    }
                    228..=232 | OP_REPEAT | OP_PAGE | OP_GLYPH => {
                        rd.var()?;
                    }
                    OP_SCROLL => {
                        for _ in 0..3 {
                            rd.var()?;
                        }
                    }
                    OP_DEFINE | OP_EXTRA => {
                        let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        rd.take(n)?;
                    }
                    OP_RESIZE => {
                        let _rows = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        let cols = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        push(&mut out, slice_ns + u64::from(beat) * BEAT_NS, cols);
                    }
                    OP_CURSOR | OP_SCREEN => {
                        rd.byte()?;
                    }
                    OP_SLICE => break,
                    _ => return Err(Error::Corrupt),
                }
            }
        }
        Ok(out)
    }

    /// The slices this chunk holds: 1 to 16.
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
    /// keyframe, at most one difference, and the moves of at most 15
    /// seconds. With `notes`, also what those moves replaced, so the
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

    /// A chunk written before the recorder fix of 4d98304 could hold, in
    /// its first write, a character number past its own code page. The
    /// reader draws that cell empty and plays the rest of the chunk.
    #[test]
    fn a_number_past_the_code_page_plays_as_an_empty_cell() {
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
        let f = c.seek(0, None, None).expect("the chunk reads");
        let row: Vec<u32> = (0..4).map(|col| f.screens[0].cell(f.index(0, col))[L_GLYPH]).collect();
        assert_eq!(row, vec![0, a, 0, 0]);
    }
}
