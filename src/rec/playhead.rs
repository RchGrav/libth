//! Stateful playhead with a `Note` undo stack for Format 6 recordings.
//!
//! Mirrors the stateful reader in `web/reader.js`:
//! - caches the decoded base full keyframe for the current chain of diff slices;
//! - resumes forward within the active slice from `rd_pos`;
//! - unwinds backward within the active slice via `play::undo` in O(moves undone);
//! - handles both whole-beat (`spread = false`) and sub-beat (`spread = true`) seeks.

use super::chunk::Chunk;
use super::file::Recording;
use super::frame::Frame;
use super::mouse::spline::{MouseSample, MouseSlice};
use super::moves::{Pen, OP_BEAT, OP_BEATS, OP_SLICE};
use super::play::{moves_in_beat, undo, Note, Player};
use super::{Rd, CHUNK_BEATS, SLICE_BEATS};
use crate::{Error, Result, BEAT_NS};

#[derive(Clone)]
struct BeatMark {
    beat: u32,
    rd_pos: usize,
    note_len: usize,
    pen: Pen,
    total: Option<usize>,
}

struct SliceState {
    chunk_start: u64,
    slice: usize,
    frame: Frame,
    rd_pos: usize,
    player: Player,
    marks: Vec<BeatMark>,
    notes: Vec<Note>,
    mouse: MouseSlice,
    prior_mouse: Option<(u8, f64)>,
}

/// Stateful playback cursor over a `Recording`.
#[derive(Default)]
pub struct Playhead {
    /// Cached decoded full keyframe: `(chunk_start, slice, frame, moves_start)`.
    full: Option<(u64, usize, Frame, usize)>,
    /// Active slice playback state and undo stack.
    state: Option<SliceState>,
}

impl Playhead {
    /// Drops cached playback state (call after `Recording::refresh_changed()` returns `true`).
    pub fn reset(&mut self) {
        self.full = None;
        self.state = None;
    }

    /// The screen at the last successful `seek`, if any.
    pub fn frame(&self) -> Option<&Frame> {
        self.state.as_ref().map(|s| &s.frame)
    }

    /// Start timestamp of the chunk currently held by this playhead, if any.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn chunk_start(&self) -> Option<u64> {
        self.state.as_ref().map(|s| s.chunk_start)
    }

    /// Exclusive read position of the displayed frame. A partial repeat
    /// cannot contain a scroll. An atomic change advances in one step.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn position(&self) -> Result<(u64, u64, usize, usize)> {
        let s = self.state.as_ref().ok_or(Error::NotFound)?;
        let beat = s.slice as u64 * u64::from(SLICE_BEATS) + u64::from(s.player.beat);
        Ok((s.chunk_start, s.chunk_start + beat * BEAT_NS, s.player.ordinal, s.rd_pos))
    }

    /// Seeks to `time_ns`, reusing the current slice state when possible.
    /// Produces a `Frame` bit-identical to `Recording::seek` (`spread = false`)
    /// or `Recording::seek_spread` (`spread = true`).
    pub fn seek(&mut self, rec: &mut Recording, time_ns: u64, spread: bool) -> Result<&Frame> {
        self.seek_clock(rec, time_ns, spread, false)
    }

    // Span-aware callers already remap a short interval to a whole beat.
    #[cfg(unix)]
    pub(crate) fn seek_beat(&mut self, rec: &mut Recording, time_ns: u64, spread: bool) -> Result<&Frame> {
        self.seek_clock(rec, time_ns, spread, true)
    }

    fn seek_clock(&mut self, rec: &mut Recording, time_ns: u64, spread: bool, normalized: bool) -> Result<&Frame> {
        match self.seek_inner(rec, time_ns, spread, None, normalized) {
            Ok(()) => Ok(&self.state.as_ref().expect("set by seek_inner").frame),
            Err(e) => {
                self.state = None;
                Err(e)
            }
        }
    }

    /// Evaluates the reconstructed continuous mouse trajectory and button/modifier
    /// state at `time_ns` (forward, backward, or after an arbitrary seek).
    pub fn mouse_at(&mut self, rec: &mut Recording, time_ns: u64) -> Result<MouseSample> {
        if let Err(e) = self.seek_inner(rec, time_ns, true, None, false) {
            self.state = None;
            return Err(e);
        }
        let s = self.state.as_mut().expect("set by seek_inner");
        if time_ns < s.chunk_start {
            return Ok(MouseSample::default());
        }
        let slice_ns = s.chunk_start + (s.slice as u64) * u64::from(SLICE_BEATS) * BEAT_NS;
        let beat = time_ns.saturating_sub(slice_ns) / BEAT_NS;
        let part = if (time_ns - slice_ns).is_multiple_of(BEAT_NS) { 0.0 } else { rec.beat_fraction(s.chunk_start, time_ns) };
        let offset_sec = (beat as f64 + part) * super::mouse::spline::BEAT_SEC;
        let mut sample = s.mouse.at(offset_sec);
        if s.mouse.init_state().valid && !sample.since_discrete_sec.is_finite() {
            if s.prior_mouse.is_none() {
                s.prior_mouse = Some(previous_mouse(rec, s.chunk_start, slice_ns)?);
            }
            if let Some((ctrl, age)) = s.prior_mouse {
                sample.since_discrete_sec = age + offset_sec;
                if sample.last_ctrl == 0 { sample.last_ctrl = ctrl; }
            }
        }
        Ok(sample)
    }

    /// Seeks to the beat containing `time_ns` and stops after exactly
    /// `move_index` top-level moves in that beat (0 = right before the first
    /// move of the beat). Used for exact sub-beat scrollback reconstruction.
    pub fn seek_move(&mut self, rec: &mut Recording, time_ns: u64, move_index: usize) -> Result<&Frame> {
        match self.seek_inner(rec, time_ns, false, Some(SubBeat::ExactMove(move_index)), false) {
            Ok(()) => Ok(&self.state.as_ref().expect("set by seek_inner").frame),
            Err(e) => {
                self.state = None;
                Err(e)
            }
        }
    }

    #[cfg(unix)]
    pub(crate) fn search_fraction(&self, rec: &Recording) -> Result<f64> {
        let s = self.state.as_ref().ok_or(Error::NotFound)?;
        let c = rec.chunk(s.chunk_start).ok_or(Error::NotFound)?;
        let pos = s.marks.last().ok_or(Error::Corrupt)?.rd_pos;
        let total = moves_in_beat(c.slice_bytes(s.slice), pos)?;
        Ok(s.player.done as f64 / total.max(1) as f64)
    }

    /// Positions before cursor jumps and atomic replacements in a beat.
    #[cfg(unix)]
    pub(super) fn changes(&mut self, rec: &mut Recording, beat: u64) -> Result<Vec<(usize,bool)>> {
        use super::moves::*;
        self.seek_move(rec, beat, 0)?;
        let (start, time, _, pos) = self.position()?;
        if time != beat {return Ok(Vec::new())}
        let mut stops = Vec::new();
        let c = rec.chunk(start).ok_or(Error::Corrupt)?;
        let mut written = false;
        super::play::walk_beat(c.slice_bytes(self.state.as_ref().ok_or(Error::Corrupt)?.slice), pos, |op, ordinal| {
            if matches!(op, OP_MOVE | OP_NEXT_ROW | OP_SCREEN | OP_ONE | OP_RESIZE) {
                if written {stops.push((ordinal,op==OP_MOVE));}
                written = false;
            }
            written |= matches!(op, 0..=223 | OP_ONE | OP_REPEAT | OP_GLYPH);
        })?;
        Ok(stops)
    }

    /// An exact position can fall inside a repeated run of cells.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn bookmark(&self) -> Result<Bookmark> {
        let state = self.state.as_ref().ok_or(Error::NotFound)?;
        let (_, time, ordinal, _) = self.position()?;
        Ok(Bookmark { time, ordinal, cells: state.player.done, partial: state.player.partial })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn restore(&mut self, rec: &mut Recording, at: Bookmark) -> Result<&Frame> {
        let sub = if at.partial { SubBeat::Cells(at.cells) } else { SubBeat::ExactMove(at.ordinal) };
        self.seek_inner(rec, at.time, false, Some(sub), false)?;
        self.frame().ok_or(Error::NotFound)
    }

    fn seek_inner(&mut self, rec: &mut Recording, time_ns: u64, spread: bool, exact_move: Option<SubBeat>, normalized: bool) -> Result<()> {
        let start = rec.prepare_chunk(time_ns)?;
        let c = rec.chunk(start).expect("fetched");
        let (slice, target_beat, sub) = if time_ns < start {
            (0usize, -1i32, SubBeat::End)
        } else {
            let beats = (time_ns - start) / BEAT_NS;
            let beat = beats.min(CHUNK_BEATS - 1) as u32;
            let slice = ((beat / SLICE_BEATS) as usize).min(c.slices() - 1);
            let past = (beat / SLICE_BEATS) as usize > slice;
            let target_beat = if past { SLICE_BEATS as i32 } else { (beat % SLICE_BEATS) as i32 };
            let sub = if past {
                SubBeat::End
            } else if let Some(m) = exact_move {
                m
            } else if spread && beats < CHUNK_BEATS {
                SubBeat::Fraction(if normalized {
                    ((time_ns - start) % BEAT_NS) as f64 / BEAT_NS as f64
                } else {
                    rec.beat_fraction(start, time_ns)
                })
            } else {
                SubBeat::End
            };
            (slice, target_beat, sub)
        };

        let same_slice = self.state.as_ref().is_some_and(|s| s.chunk_start == start && s.slice == slice);
        if !same_slice {
            let base = c.base().and_then(|(ns, _)| rec.chunk(ns));
            self.enter(c, base, slice)?;
        }
        let state = self.state.as_mut().expect("entered");
        to(state, c, target_beat, sub)
    }

    fn enter(&mut self, c: &Chunk, base: Option<&Chunk>, slice: usize) -> Result<()> {
        let (frame, rd_pos) = match (0..=slice).rev().find(|&i| c.map() >> i & 1 == 1) {
            Some(full_slice) => {
                if !self.full.as_ref().is_some_and(|f| f.0 == c.start_ns && f.1 == full_slice) {
                    let (f, pos) = c.full_at_with_pos(full_slice)?;
                    self.full = Some((c.start_ns, full_slice, f, pos));
                }
                let (_, _, full_frame, full_pos) = self.full.as_ref().expect("cached");
                if full_slice == slice {
                    (full_frame.clone(), *full_pos)
                } else {
                    c.diff_at_with_pos(slice, full_frame)?
                }
            }
            None => {
                let (base_ns, base_slice) = c.base().ok_or(Error::Corrupt)?;
                if !self.full.as_ref().is_some_and(|f| f.0 == base_ns && f.1 == base_slice) {
                    let base_chunk = base.filter(|b| b.start_ns == base_ns).ok_or(Error::NotFound)?;
                    let (f, pos) = base_chunk.full_at_with_pos(base_slice)?;
                    self.full = Some((base_ns, base_slice, f, pos));
                }
                let (_, _, full_frame, _) = self.full.as_ref().expect("cached");
                c.diff_at_with_pos(slice, full_frame)?
            }
        };
        let mouse = MouseSlice::from_slice_moves(frame.mouse, &c.slice_bytes(slice)[rd_pos..])?;
        let mark0 = BeatMark {
            beat: 0,
            rd_pos,
            note_len: 0,
            pen: Pen::default(),
            total: None,
        };
        self.state = Some(SliceState {
            chunk_start: c.start_ns,
            slice,
            frame,
            rd_pos,
            player: Player::default(),
            marks: vec![mark0],
            notes: Vec::new(),
            mouse,
            prior_mouse: None,
        });
        Ok(())
    }
}

fn rewind(state: &mut SliceState, mark: &BeatMark) {
    undo(&mut state.frame, &mut state.notes, mark.note_len);
    state.rd_pos = mark.rd_pos;
    state.player.pen = mark.pen.clone();
    state.player.beat = mark.beat;
    state.player.done = 0;
    state.player.ordinal = 0;
    state.player.partial = false;
    state.player.inside = false;
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Bookmark {
    time: u64,
    ordinal: usize,
    cells: usize,
    partial: bool,
}

#[derive(Clone, Copy)]
enum SubBeat {
    #[cfg(not(target_arch = "wasm32"))]
    Cells(usize),
    End,
    Fraction(f64),
    ExactMove(usize),
}

fn to(state: &mut SliceState, chunk: &Chunk, target_beat: i32, sub: SubBeat) -> Result<()> {
    if target_beat < 0 {
        state.marks.truncate(1);
        let m0 = state.marks[0].clone();
        rewind(state, &m0);
        return Ok(());
    }
    let target = target_beat as u32;
    if state.marks.last().expect("non-empty").beat > target {
        while state.marks.len() > 1 && state.marks.last().expect("non-empty").beat > target {
            state.marks.pop();
        }
        let top = state.marks.last().expect("non-empty").clone();
        rewind(state, &top);
    }

    let raw = chunk.slice_bytes(state.slice);
    let glyphs = chunk.glyphs();
    let byte = match sub {
        SubBeat::ExactMove(m) if m & (1 << 31) != 0 => Some(m & 0x7fff_ffff),
        _ => None,
    };
    if state.player.partial || byte.is_some_and(|pos| state.rd_pos > pos) || (state.player.inside && byte.is_none()) {
        let mark = state.marks.last().expect("beat").clone();
        rewind(state, &mark);
    }
    loop {
        if byte == Some(state.rd_pos) { return Ok(()); }
        let top_idx = state.marks.len() - 1;
        let top_beat = state.marks[top_idx].beat;
        if top_beat > target {
            return Ok(());
        }
        state.player.limit = None;
        if top_beat == target && !state.player.inside {
            let want = match sub {
                SubBeat::End => None,
                SubBeat::Fraction(p) if p < 1.0 => {
                    let total = match state.marks[top_idx].total {
                        Some(t) => t,
                        None => {
                            let t = moves_in_beat(raw, state.marks[top_idx].rd_pos)?;
                            state.marks[top_idx].total = Some(t);
                            t
                        }
                    };
                    Some((p.max(0.0) * total as f64) as usize)
                }
                SubBeat::Fraction(_) => None,
                #[cfg(not(target_arch = "wasm32"))]
                SubBeat::Cells(n) => Some(n),
                SubBeat::ExactMove(m) => Some(m),
            };
            if let Some(want) = want {
                let exact = matches!(sub, SubBeat::ExactMove(_));
                if !exact { state.player.limit = Some(want); }
                if (if exact { state.player.ordinal } else { state.player.done }) > want {
                    let top = state.marks[top_idx].clone();
                    rewind(state, &top);
                }
                if (if exact { state.player.ordinal } else { state.player.done }) >= want {
                    return Ok(());
                }
            }
        }
        if state.rd_pos >= raw.len() {
            return Ok(());
        }
        let at = state.rd_pos;
        let mut rd = Rd { b: raw, i: at };
        let op = rd.byte()?;
        if op == OP_BEAT || op == OP_BEATS {
            let n = if op == OP_BEAT { 1 } else { rd.var32()? };
            let next = top_beat.checked_add(n).ok_or(Error::Corrupt)?;
            if next > target {
                return Ok(());
            }
            state.rd_pos = rd.i;
            state.player.beat = next;
            state.player.done = 0;
            state.player.ordinal = 0;
            state.player.inside = false;
            if next > top_beat {
                state.marks.push(BeatMark {
                    beat: next,
                    rd_pos: state.rd_pos,
                    note_len: state.notes.len(),
                    pen: state.player.pen.clone(),
                    total: None,
                });
            }
        } else if op == OP_SLICE {
            state.player.inside = false;
            return Ok(());
        } else {
            state.player.advance(op);
            state.player.apply(op, &mut rd, &mut state.frame, glyphs, Some(&mut state.notes))?;
            state.rd_pos = rd.i;
        }
    }
}

// A click at the end of the previous slice takes effect exactly here.
// Use the same lookup on a cold seek and when playing across the seam.
fn previous_mouse(rec: &mut Recording, current: u64, at: u64) -> Result<(u8, f64)> {
    let start = if current < at { current } else {
        let Some(ns) = rec.starts().into_iter().rfind(|&ns| ns < at) else {
            return Ok((0, f64::INFINITY));
        };
        rec.fetch(ns)?;
        ns
    };
    let c = rec.chunk(start).ok_or(Error::NotFound)?;
    let slice_ns = u64::from(SLICE_BEATS) * BEAT_NS;
    let slice = ((at - start - 1) / slice_ns).min(c.slices() as u64 - 1);
    let prior = MouseSlice::prior(c.slice_record(slice as usize), at - start - slice * slice_ns);
    if start != current { rec.fetch(current)?; }
    prior
}
