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
use super::moves::{Glyphs, MoveWriter, Note, Player, FIRST_DEFINED};
use super::{put_var, Cell, Rd, CHUNK_BEATS, CHUNK_SLICES, L_GLYPH, SLICE_BEATS};
#[cfg(not(target_arch = "wasm32"))]
use crate::zstd_native::{compress, decompress};
#[cfg(target_arch = "wasm32")]
use crate::zstd_web::decompress;
use crate::{Error, Result, BEAT_NS};

const MAGIC: &[u8; 4] = b"THK5";
/// Magic, time, the base's time and slice, the map, the length
/// uncompressed, the codec, the length stored.
pub(crate) const LEAD_IN: usize = 4 + 8 + 8 + 1 + 2 + 4 + 1 + 4;
const NO_BASE: u8 = 0xff;
const STORED: u8 = 0;
const ZSTD: u8 = 1;
/// The largest chunk a reader accepts, uncompressed.
const MAX_RAW: usize = 1 << 30;

/// One cell as a host hands it over.
#[derive(Clone, Copy, Default)]
pub struct CellIn<'a> {
    /// UTF-8 of the character with its combining marks; empty for an empty cell.
    pub text: &'a [u8],
    pub fg: u32,
    pub bg: u32,
    pub attr: u32,
    pub underline_color: u32,
    pub link: u32,
}

struct Open {
    index: u64,
    body: Vec<u8>,
    offsets: Vec<u32>,
    map: u16,
    /// The chunk and slice of the full keyframe this chunk leans on.
    base: Option<(u64, u8)>,
    beat: u32,
}

/// The chunk being written: its time, the chunk and slice it leans on, and
/// its bytes so far.
pub struct Tail<'a> {
    pub start_ns: u64,
    pub base: Option<(u64, u8)>,
    pub body: &'a [u8],
}

/// Records one terminal. The host reports each change as it happens.
#[cfg(not(target_arch = "wasm32"))]
pub struct Recorder {
    frame: Frame,
    glyphs: Glyphs,
    w: MoveWriter,
    origin_ns: u64,
    open: Option<Open>,
    /// The most recent full keyframe, and the chunk and slice it is in.
    full: Option<(Frame, u64, u8)>,
    /// How many characters the code page held when the chunk of that
    /// keyframe closed: a chunk that leans on it defines the ones since.
    base_glyphs: u32,
    closed: Vec<Vec<u8>>,
    cells: Vec<Cell>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Recorder {
    /// `origin_ns`: when the recording starts. Chunks sit on a four-minute
    /// grid from there.
    pub fn new(rows: u16, cols: u16, origin_ns: u64) -> Recorder {
        Recorder { frame: Frame::new(rows, cols), glyphs: Glyphs::default(), w: MoveWriter::default(), origin_ns, open: None, full: None, base_glyphs: FIRST_DEFINED, closed: Vec::new(), cells: Vec::new() }
    }

    /// The screen as recorded so far. It is the only copy the recorder keeps.
    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    /// The chunk being written, uncompressed, for a host that saves it as
    /// it grows so that a crash loses nothing.
    pub fn tail(&self) -> Option<Tail<'_>> {
        let time = |index: u64| self.origin_ns + index * CHUNK_BEATS * BEAT_NS;
        self.open.as_ref().map(|o| Tail { start_ns: time(o.index), base: o.base.map(|(chunk, slice)| (time(chunk), slice)), body: &o.body })
    }

    /// The chunks closed since the last call, each a whole record, not
    /// yet compressed: closing costs the recording thread no more than a
    /// copy. `pack` compresses a record, on any thread, at any later time.
    pub fn take_chunks(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.closed)
    }

    /// Closes the open chunk.
    pub fn finish(&mut self) -> Result<()> {
        self.close()
    }

    pub fn write(&mut self, now_ns: u64, row: u16, col: u16, cells: &[CellIn]) -> Result<bool> {
        if row >= self.frame.rows || usize::from(col) + cells.len() > usize::from(self.frame.cols) {
            return Err(Error::InvalidArg);
        }
        // A write that changes nothing must not open a chunk.
        let s = usize::from(self.frame.active);
        let base = self.frame.index(row, col);
        let same = cells.iter().enumerate().all(|(i, c)| {
            let was = self.frame.screens[s].cell(base + i);
            self.glyphs.find(c.text) == Some(was[L_GLYPH]) && [c.fg, c.bg, c.attr, c.underline_color, c.link] == was[1..]
        });
        if same {
            return Ok(false);
        }
        self.at(now_ns)?;
        let o = self.open.as_mut().expect("at() opens a chunk");
        self.cells.clear();
        for c in cells {
            let g = match self.glyphs.find(c.text) {
                Some(g) => g,
                None => {
                    MoveWriter::define(&mut o.body, c.text);
                    self.glyphs.define(c.text).map_err(|_| Error::InvalidArg)?
                }
            };
            self.cells.push([g, c.fg, c.bg, c.attr, c.underline_color, c.link]);
        }
        self.w.write(&mut o.body, &mut self.frame, row, col, &self.cells)
    }

    /// Where the cursor rests.
    pub fn cursor(&mut self, now_ns: u64, row: u16, col: u16) -> Result<()> {
        if row >= self.frame.rows || col > self.frame.cols {
            return Err(Error::InvalidArg);
        }
        if self.frame.cursor != (row, col) {
            self.at(now_ns)?;
            self.w.go(&mut self.open.as_mut().expect("open").body, &mut self.frame, row, col);
        }
        Ok(())
    }

    pub fn scroll(&mut self, now_ns: u64, top: u16, bottom: u16, k: i32) -> Result<()> {
        if top > bottom || bottom >= self.frame.rows || k == 0 || i64::from(k).abs() > i64::from(bottom - top) + 1 {
            return Err(Error::InvalidArg);
        }
        self.at(now_ns)?;
        self.w.scroll(&mut self.open.as_mut().expect("open").body, &mut self.frame, top, bottom, k)
    }

    pub fn resize(&mut self, now_ns: u64, rows: u16, cols: u16) -> Result<()> {
        if rows == 0 || cols == 0 {
            return Err(Error::InvalidArg);
        }
        if (rows, cols) != (self.frame.rows, self.frame.cols) {
            self.at(now_ns)?;
            self.w.resize(&mut self.open.as_mut().expect("open").body, &mut self.frame, rows, cols);
        }
        Ok(())
    }

    pub fn cursor_flags(&mut self, now_ns: u64, flags: u8) -> Result<()> {
        if self.frame.cursor_flags != flags & 15 {
            self.at(now_ns)?;
            self.w.cursor_flags(&mut self.open.as_mut().expect("open").body, &mut self.frame, flags);
        }
        Ok(())
    }

    pub fn screen(&mut self, now_ns: u64, alternate: bool) -> Result<()> {
        if self.frame.active != u8::from(alternate) {
            self.at(now_ns)?;
            self.w.screen(&mut self.open.as_mut().expect("open").body, &mut self.frame, alternate);
        }
        Ok(())
    }

    pub fn extra(&mut self, now_ns: u64, bytes: &[u8]) -> Result<()> {
        if self.frame.extra != bytes {
            self.at(now_ns)?;
            self.w.extra(&mut self.open.as_mut().expect("open").body, &mut self.frame, bytes);
        }
        Ok(())
    }

    pub fn bell(&mut self, now_ns: u64) -> Result<()> {
        self.at(now_ns)?;
        self.w.bell(&mut self.open.as_mut().expect("open").body);
        Ok(())
    }

    /// Brings the stream to `now`: the right chunk, slice and beat.
    fn at(&mut self, now_ns: u64) -> Result<()> {
        let beats = now_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS;
        let (index, within) = (beats / CHUNK_BEATS, (beats % CHUNK_BEATS) as u32);
        let (slice, beat) = ((within / SLICE_BEATS) as usize, within % SLICE_BEATS);
        if self.open.as_ref().is_some_and(|o| o.index < index) {
            self.close()?;
        }
        if self.open.is_none() {
            let mut o = Open { index, body: Vec::new(), offsets: Vec::new(), map: 0, base: None, beat: 0 };
            if self.small_diff() {
                o.base = self.full.as_ref().map(|(_, chunk, slice)| (*chunk, *slice));
                // The chunk leaned on has the code page as it was when it
                // closed. A reader of this chunk before it closes needs
                // the characters defined since.
                for id in self.base_glyphs..self.glyphs.len() {
                    MoveWriter::define(&mut o.body, self.glyphs.text(id).expect("defined"));
                }
            } else {
                // This chunk will start with a full keyframe, and so with
                // its own code page.
                self.full = None;
                self.renumber(&mut o.body);
            }
            MoveWriter::slice_end(&mut o.body); // the definitions end
            self.open = Some(o);
        }
        let o = self.open.as_mut().expect("just opened");
        if o.index > index {
            return Ok(()); // a clock that stepped back: stay where the stream is
        }
        while o.offsets.len() <= slice {
            if !o.offsets.is_empty() {
                MoveWriter::slice_end(&mut o.body);
            }
            o.offsets.push(u32::try_from(o.body.len()).map_err(|_| Error::BudgetExceeded)?);
            let (mut whole, mut diff) = (Vec::new(), Vec::new());
            self.frame.encode_full(&mut whole);
            // Full when there is none to refer to, or when the difference
            // is half a full one: a fresh one keeps the later ones small.
            let small = self.full.as_ref().is_some_and(|(b, _, _)| self.frame.encode_diff(b, &mut diff) && diff.len() * 2 < whole.len());
            if small {
                o.body.extend_from_slice(&diff);
            } else {
                o.body.extend_from_slice(&whole);
                let slice = o.offsets.len() - 1;
                o.map |= 1 << slice;
                self.full = Some((self.frame.clone(), o.index, slice as u8));
            }
            self.w.reset();
            o.beat = 0;
        }
        if o.offsets.len() == slice + 1 && beat > o.beat {
            self.w.beats(&mut o.body, beat - o.beat);
            o.beat = beat;
        }
        Ok(())
    }

    /// Whether the screen is a small difference from the last full keyframe.
    fn small_diff(&self) -> bool {
        self.full.as_ref().is_some_and(|(b, _, _)| {
            let (mut whole, mut diff) = (Vec::new(), Vec::new());
            self.frame.encode_full(&mut whole);
            self.frame.encode_diff(b, &mut diff) && diff.len() * 2 < whole.len()
        })
    }

    /// A chunk that starts with a full keyframe has its own code page: the characters on screen get new
    /// numbers, in the order they appear, and are defined at its start.
    fn renumber(&mut self, body: &mut Vec<u8>) {
        let mut next = Glyphs::default();
        for s in &mut self.frame.screens {
            for g in &mut s.layers[L_GLYPH] {
                if *g >= FIRST_DEFINED {
                    let text = self.glyphs.text(*g).expect("a glyph on screen is defined").to_vec();
                    *g = match next.find(&text) {
                        Some(id) => id,
                        None => {
                            MoveWriter::define(body, &text);
                            next.define(&text).expect("a new, valid text")
                        }
                    };
                }
            }
        }
        self.glyphs = next;
    }

    fn close(&mut self) -> Result<()> {
        let Some(o) = self.open.take() else { return Ok(()) };
        let time = |index: u64| self.origin_ns + index * CHUNK_BEATS * BEAT_NS;
        let base = o.base.map(|(chunk, slice)| (time(chunk), slice));
        if self.full.as_ref().is_some_and(|f| f.1 == o.index) {
            self.base_glyphs = self.glyphs.len();
        }
        self.closed.push(seal(time(o.index), base, o.body, &o.offsets, o.map, &self.glyphs)?);
        Ok(())
    }
}

/// Makes the record of a finished chunk: the lead-in, then the body and
/// its trailer, not compressed.
fn seal(start_ns: u64, base: Option<(u64, u8)>, body: Vec<u8>, offsets: &[u32], map: u16, glyphs: &Glyphs) -> Result<Vec<u8>> {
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
    raw.extend_from_slice(&u32::try_from(raw.len() - body_len).map_err(|_| Error::BudgetExceeded)?.to_le_bytes());
    let raw_len = u32::try_from(raw.len()).map_err(|_| Error::BudgetExceeded)?;
    let mut rec = Vec::with_capacity(LEAD_IN + raw.len());
    rec.extend_from_slice(MAGIC);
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
    pub fn len(&self) -> usize {
        LEAD_IN + self.data_len
    }

    pub fn parse(bytes: &[u8]) -> Result<LeadIn> {
        let mut rd = Rd::new(bytes);
        if rd.take(4)? != MAGIC {
            return Err(Error::Corrupt);
        }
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
        Ok(LeadIn { start_ns, base, map, raw_len, codec, data_len })
    }
}

/// A closed chunk, read back.
pub struct Chunk {
    /// The time of the chunk's first beat.
    pub start_ns: u64,
    base: Option<(u64, u8)>,
    raw: Vec<u8>,
    body_len: usize,
    offsets: Vec<u32>,
    map: u16,
    glyphs: Glyphs,
}

impl Chunk {
    /// Reads one chunk record from the front of `bytes`. Also gives the
    /// record's length, so the next record can be found.
    pub fn parse(bytes: &[u8]) -> Result<(Chunk, usize)> {
        let lead = LeadIn::parse(bytes)?;
        let LeadIn { start_ns, base, map, raw_len, codec, .. } = lead;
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
        if !t.end() || u32::from(map) >> n != 0 {
            return Err(Error::Corrupt);
        }
        Ok((Chunk { start_ns, base, raw, body_len, offsets, map, glyphs }, lead.len()))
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
            let defined = p.run(&mut rd, &mut scratch, &mut glyphs, false, 0, None).unwrap_or(false);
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
                    let whole = p.run(&mut rd, &mut f, &mut glyphs, false, u32::MAX, None).is_ok();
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
        Ok(Chunk { start_ns, base: leans, raw: body, body_len, offsets, map, glyphs })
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
        let mut glyphs = self.glyphs.clone();
        p.run(&mut rd, &mut f, &mut glyphs, true, u32::MAX, None)?;
        Ok(last as u32 * SLICE_BEATS + p.beat + 1)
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

    fn full_at(&self, slice: usize) -> Result<Frame> {
        if slice >= self.slices() || self.map >> slice & 1 == 0 {
            return Err(Error::Corrupt);
        }
        let mut rd = Rd::new(&self.raw[..self.body_len]);
        rd.i = self.offsets[slice] as usize;
        Frame::decode(&mut rd, None)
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
        let slice = ((beat / SLICE_BEATS) as usize).min(self.slices() - 1);
        let until = if (beat / SLICE_BEATS) as usize > slice { SLICE_BEATS } else { beat % SLICE_BEATS };
        let (mut f, start) = self.keyframe(slice, base)?;
        let end = self.offsets.get(slice + 1).map_or(self.body_len, |&o| o as usize);
        let mut rd = Rd::new(&self.raw[..end]);
        rd.i = start;
        let mut glyphs = self.glyphs.clone();
        Player::default().run(&mut rd, &mut f, &mut glyphs, true, until, notes)?;
        Ok(f)
    }
}
