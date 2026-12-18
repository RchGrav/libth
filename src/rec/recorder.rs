//! The recorder: a host reports each change to the terminal as it
//! happens, and the recorder writes the chunk that is open.
//!
//! A change stages incoming rows against the committed screen.
//! Unchanged cells require no writes.

use super::chunk::seal;
use super::frame::Frame;
use super::motion::MotionStats;
use super::motion_stage::{InferredScroll, MotionStage};
use super::mouse::rec::MouseStage;
use super::moves::{Glyphs, MoveWriter, FIRST_DEFINED};
use super::{Cell, CHUNK_BEATS, L_GLYPH, SLICE_BEATS};
use crate::{Error, Result, BEAT_NS};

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

pub(super) struct Open {
    pub(super) index: u64,
    pub(super) body: Vec<u8>,
    pub(super) offsets: Vec<u32>,
    pub(super) map: u16,
    /// The chunk and slice of the full keyframe this chunk leans on.
    pub(super) base: Option<(u64, u8)>,
    pub(super) beat: u32,
}

/// Whether the changes reported now are one change (`begin_change`): not
/// asked for, asked for and not yet begun in the stream, or begun.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum One {
    No,
    Asked,
    Begun,
}

/// The chunk being written: its time, the chunk and slice it leans on, and
/// its bytes so far.
pub struct Tail<'a> {
    pub start_ns: u64,
    pub base: Option<(u64, u8)>,
    pub body: &'a [u8],
}

/// Records one terminal. The host reports each change as it happens.
pub struct Recorder {
    pub(super) frame: Frame,
    glyphs: Glyphs,
    w: MoveWriter,
    pub(super) origin_ns: u64,
    pub(super) open: Option<Open>,
    /// The most recent full keyframe, and the chunk and slice it is in.
    full: Option<(Frame, u64, u8)>,
    /// How many characters the code page held when the chunk of that
    /// keyframe closed: a chunk that leans on it defines the ones since.
    base_glyphs: u32,
    closed: Vec<Vec<u8>>,
    cells: Vec<Cell>,
    pub(super) one: One,
    pub(super) motion: MotionStage,
    pub(super) mouse_stage: MouseStage,
}

impl Recorder {
    /// `origin_ns`: when the recording starts. Chunks sit on a four-minute
    /// grid from there.
    pub fn new(rows: u16, cols: u16, origin_ns: u64) -> Recorder {
        let frame = Frame::new(rows, cols);
        let mut motion = MotionStage::new(rows, cols);
        motion.enabled = true;
        motion.hashes.recompute_from_frame(&frame);
        Recorder {
            frame,
            glyphs: Glyphs::default(),
            w: MoveWriter::default(),
            origin_ns,
            open: None,
            full: None,
            base_glyphs: FIRST_DEFINED,
            closed: Vec::new(),
            cells: Vec::new(),
            one: One::No,
            motion,
            mouse_stage: MouseStage::default(),
        }
    }

    pub fn set_motion_compensation(&mut self, enabled: bool) {
        self.motion.enabled = enabled;
        if enabled { self.motion.hashes.recompute_from_frame(&self.frame); } else { self.motion.clear_stage(); }
    }

    pub fn motion_stats(&self) -> MotionStats { self.motion.stats }
    pub fn motion_inferred_scrolls(&self) -> &[InferredScroll] { &self.motion.inferred }
    pub fn motion_memory_bytes(&self) -> usize { self.motion.memory_bytes() }
    pub fn frame(&self) -> &Frame { &self.frame }
    pub fn glyphs(&self) -> &Glyphs { &self.glyphs }
    pub fn origin_ns(&self) -> u64 { self.origin_ns }
    #[allow(clippy::type_complexity)]
    pub(super) fn live_snapshot(&self) -> (&Frame, Option<&Frame>, &Glyphs, u32, &super::moves::Pen, Option<(u64, u8, u32, usize)>, bool) {
        let time = |index: u64| self.origin_ns + index * BEAT_NS;
        let open_meta = self.open.as_ref().map(|o| (time(o.index), o.offsets.len() as u8, o.beat, o.body.len()));
        (&self.frame, self.full.as_ref().map(|(f, _, _)| f), &self.glyphs, self.base_glyphs, self.w.pen(), open_meta, self.one == One::Begun)
    }

    /// The chunk being written, uncompressed, for a host that saves it as
    /// it grows so that a crash loses nothing.
    pub fn tail(&self) -> Option<Tail<'_>> {
        let time = |index: u64| self.origin_ns + index * BEAT_NS;
        self.open.as_ref().map(|o| Tail { start_ns: time(o.index), base: o.base.map(|(chunk, slice)| (time(chunk), slice)), body: &o.body })
    }

    /// Closed, indexed chunks ready for asynchronous compression.
    pub fn take_chunks(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.closed)
    }

    /// Closes the open chunk.
    pub fn finish(&mut self) -> Result<()> {
        self.try_end_change()?;
        self.flush_mouse()?;
        self.close()
    }

    /// Compare rows across writes while retaining each mutation for playback.
    pub fn begin_ordered(&mut self) {
        if self.one == One::No { self.one = One::Asked; self.motion.ordered = true; }
    }

    /// The changes reported until `end_change` are one change: a player
    /// shows a synchronized update at once.
    /// A change still going on as its beat ends goes on as one change of
    /// the next beat. Without a change reported, nothing is written.
    pub fn begin_change(&mut self) {
        if self.one == One::No { self.one = One::Asked; }
    }

    pub fn end_change(&mut self) { let _ = self.try_end_change(); }
    pub(super) fn changing(&self) -> bool { self.one != One::No }
    pub(super) fn skip_inferred_motion_in_change(&mut self) { self.motion.skip_search_once = true; }

    pub fn try_end_change(&mut self) -> Result<()> {
        self.flush_motion(true)?;
        self.motion.skip_search_once = false;
        if self.one == One::Begun {
            MoveWriter::one(&mut self.open.as_mut().expect("a change is begun in the open chunk").body);
        }
        self.motion.ordered = false;
        self.one = One::No;
        Ok(())
    }

    pub(super) fn flush_motion(&mut self, restore_cursor: bool) -> Result<()> {
        if !self.motion.has_staged() {
            return Ok(());
        }
        if !self.motion.has_net_changes(&self.frame) && !self.motion.changed_in_order() {
            self.motion.clear_stage();
            return Ok(());
        }
        let staged_ns = self.motion.staged_ns();
        let target_chunk = self.chunk_start(staged_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS);
        let may_open_chunk = self.open.as_ref().is_none_or(|o| o.index < target_chunk);
        let old_glyphs = if may_open_chunk { Some(self.glyphs.clone()) } else { None };
        let prev_chunk = self.open.as_ref().map(|o| o.index);
        self.at(staged_ns)?;
        let opened = prev_chunk != self.open.as_ref().map(|o| o.index);
        let renumbered = opened && self.open.as_ref().is_some_and(|o| o.base.is_none());
        let o = self.open.as_mut().expect("at() opens a chunk");
        self.motion.commit(
            &mut o.body,
            &mut self.w,
            &mut self.frame,
            &mut self.glyphs,
            if renumbered { old_glyphs.as_ref() } else { None },
            restore_cursor,
        )
    }

    pub fn write(&mut self, now_ns: u64, row: u16, col: u16, cells: &[CellIn]) -> Result<bool> {
        if row >= self.frame.rows || usize::from(col) + cells.len() > usize::from(self.frame.cols) {
            return Err(Error::InvalidArg);
        }
        if self.motion.enabled && self.one != One::No {
            let beat = now_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS;
            if self.motion.has_staged() && (beat > self.motion.staged_beat() || self.motion.full()) {
                self.flush_motion(true)?;
            }
            self.motion.stage_write(&self.frame, &self.glyphs, now_ns, beat, (row, col), cells);
            return Ok(true);
        }
        // A write that changes nothing must not open a chunk. Each text is
        // looked up once; UNDEFINED marks one the code page lacks so far.
        const UNDEFINED: u32 = u32::MAX;
        let s = usize::from(self.frame.active);
        let base = self.frame.index(row, col);
        let mut same = true;
        self.cells.clear();
        for (i, c) in cells.iter().enumerate() {
            let cell = [self.glyphs.find(c.text).unwrap_or(UNDEFINED), c.fg, c.bg, c.attr, c.underline_color, c.link];
            same = same && cell == self.frame.screens[s].cell(base + i);
            self.cells.push(cell);
        }
        if same {
            return Ok(false);
        }
        let chunk = self.open.as_ref().map(|o| o.index);
        self.at(now_ns)?;
        let o = self.open.as_mut().expect("at() opens a chunk");
        // A chunk that opened here may have its own code page (`renumber`):
        // the numbers looked up above are the old page's, so each is looked
        // up again.
        let opened = chunk != Some(o.index);
        for (cell, c) in self.cells.iter_mut().zip(cells) {
            if opened && cell[L_GLYPH] != UNDEFINED {
                cell[L_GLYPH] = self.glyphs.find(c.text).unwrap_or(UNDEFINED);
            }
            if cell[L_GLYPH] == UNDEFINED {
                cell[L_GLYPH] = match self.glyphs.find(c.text) {
                    Some(g) => g, // defined by an earlier cell of this write
                    None => {
                        MoveWriter::define(&mut o.body, c.text);
                        self.glyphs.define(c.text).map_err(|_| Error::InvalidArg)?
                    }
                };
            }
        }
        if self.motion.enabled {
            let active = self.frame.active;
            for (i, new_cell) in self.cells.iter().enumerate() {
                let old_cell = self.frame.screens[s].cell(base + i);
                if old_cell != *new_cell {
                    self.motion.hashes.update_cell(active, row, col + i as u16, &old_cell, new_cell);
                }
            }
        }
        self.w.write(&mut o.body, &mut self.frame, row, col, &self.cells)
    }

    /// Where the cursor rests.
    pub fn cursor(&mut self, now_ns: u64, row: u16, col: u16) -> Result<()> {
        if self.motion.has_staged() {
            self.flush_motion(false)?;
        }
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
        self.scroll_rows(now_ns, top, bottom, k, None)
    }

    pub fn scroll_rows(&mut self, now_ns: u64, top: u16, bottom: u16, k: i32, wraps: Option<u64>) -> Result<()> {
        if self.motion.has_staged() {
            self.flush_motion(true)?;
        }
        if self.one != One::No {
            self.motion.skip_search_once = true;
        }
        if top > bottom || bottom >= self.frame.rows || k == 0 || i64::from(k).abs() > i64::from(bottom - top) + 1 {
            return Err(Error::InvalidArg);
        }
        self.at(now_ns)?;
        self.w.scroll_rows(&mut self.open.as_mut().expect("open").body, &mut self.frame, (top, bottom), k, wraps)?;
        if self.motion.enabled {
            self.motion.hashes.apply_scroll(self.frame.active, top, bottom, k);
        }
        Ok(())
    }

    pub fn resize(&mut self, now_ns: u64, rows: u16, cols: u16) -> Result<()> {
        if self.motion.has_staged() {
            self.flush_motion(true)?;
        }
        if rows == 0 || cols == 0 {
            return Err(Error::InvalidArg);
        }
        if (rows, cols) != (self.frame.rows, self.frame.cols) {
            self.at(now_ns)?;
            self.w.resize(&mut self.open.as_mut().expect("open").body, &mut self.frame, rows, cols);
            if self.motion.enabled {
                self.motion.hashes.recompute_from_frame(&self.frame);
            }
        }
        Ok(())
    }

    pub fn cursor_flags(&mut self, now_ns: u64, flags: u8) -> Result<()> {
        if self.motion.has_staged() {
            self.flush_motion(true)?;
        }
        if self.frame.cursor_flags != flags & 15 {
            self.at(now_ns)?;
            self.w.cursor_flags(&mut self.open.as_mut().expect("open").body, &mut self.frame, flags);
        }
        Ok(())
    }

    pub fn screen(&mut self, now_ns: u64, alternate: bool) -> Result<()> {
        if self.motion.has_staged() {
            self.flush_motion(true)?;
        }
        if self.frame.active != u8::from(alternate) {
            self.at(now_ns)?;
            self.w.screen(&mut self.open.as_mut().expect("open").body, &mut self.frame, alternate);
        }
        Ok(())
    }

    pub fn extra(&mut self, now_ns: u64, bytes: &[u8]) -> Result<()> {
        if self.motion.has_staged() {
            self.flush_motion(true)?;
        }
        if self.frame.extra != bytes {
            self.at(now_ns)?;
            self.w.extra(&mut self.open.as_mut().expect("open").body, &mut self.frame, bytes);
        }
        Ok(())
    }

    /// The last moment of the beat before the one `now_ns` falls in: a
    /// change recorded then is in place as that beat starts, where a reader
    /// spreads the beat's own changes. `now_ns` itself when its beat is the
    /// recording's first, or when the stream has reached that beat already.
    pub fn before_beat(&self, now_ns: u64) -> Result<u64> {
        let beats = now_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS;
        if beats == 0 || self.reached().is_some_and(|b| b >= beats) {
            return Ok(now_ns);
        }
        Ok(self.origin_ns + beats * BEAT_NS - 1)
    }

    pub fn bell(&mut self, now_ns: u64) -> Result<()> {
        if self.motion.has_staged() {
            self.flush_motion(true)?;
        }
        self.at(now_ns)?;
        self.w.bell(&mut self.open.as_mut().expect("open").body);
        Ok(())
    }

    /// The beat the stream has reached, counted from the recording's start.
    pub(super) fn reached(&self) -> Option<u64> {
        let ob = self.open.as_ref().map(|o| o.index + o.offsets.len().saturating_sub(1) as u64 * u64::from(SLICE_BEATS) + u64::from(o.beat));
        match (ob, self.mouse_stage.pending_beat) { (Some(a), Some(b)) => Some(a.max(b)), (a, b) => a.or(b) }
    }

    /// Brings the stream to `now` for a move: the right chunk, slice and
    /// beat, and the change the move is part of.
    fn at(&mut self, now_ns: u64) -> Result<()> {
        let beats = now_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS;
        if self.mouse_stage.pending_before(beats) { self.flush_mouse()?; }
        if self.one == One::Begun && self.reached().is_some_and(|b| b < beats) {
            MoveWriter::one(&mut self.open.as_mut().expect("a change is begun in the open chunk").body);
            self.one = One::Asked;
        }
        self.go(now_ns)?;
        if self.one == One::Asked && !self.motion.ordered {
            MoveWriter::one(&mut self.open.as_mut().expect("go() opens a chunk").body);
            self.one = One::Begun;
        }
        Ok(())
    }

    // End a large slice at the next beat. Starting another chunk keeps
    // existing slice offsets valid and leaves atomic changes intact.
    fn chunk_start(&self, beats: u64) -> u64 {
        let grid = beats / CHUNK_BEATS * CHUNK_BEATS;
        let Some(o) = &self.open else { return grid };
        if grid > o.index { return grid; }
        let start = o.offsets.last().copied().unwrap_or(0) as usize;
        if o.body.len() - start >= 256 * 1024 && self.reached().is_some_and(|prev| beats > prev) {
            beats
        } else {
            o.index
        }
    }

    /// Brings the stream to `now`: the right chunk, slice and beat.
    pub(super) fn go(&mut self, now_ns: u64) -> Result<()> {
        let beats = now_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS;
        let index = self.chunk_start(beats);
        let within = beats.saturating_sub(index) as u32;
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
        if self.motion.enabled {
            self.motion.hashes.recompute_from_frame(&self.frame);
        }
    }

    fn close(&mut self) -> Result<()> {
        self.motion.inferred.clear();
        let Some(o) = self.open.take() else { return Ok(()) };
        let time = |index: u64| self.origin_ns + index * BEAT_NS;
        let base = o.base.map(|(chunk, slice)| (time(chunk), slice));
        if self.full.as_ref().is_some_and(|f| f.1 == o.index) {
            self.base_glyphs = self.glyphs.len();
        }
        self.closed.push(seal(time(o.index), base, o.body, &o.offsets, o.map, &self.glyphs)?);
        Ok(())
    }
}
