//! What a player shows at a playhead, on the beat schedule (A19). Beats
//! are 1/16 s and count from the start of the run the playhead is in, as a
//! format 5 recording's beats count from the start of its part: a host
//! starts the two at the same moment. A player plays each beat's changes
//! across the beat, in the order they were made: a beat's line versions
//! here, its moves in `rec::chunk`.

use crate::btree::{Tree, TREE_TEXT_TIMELINE};
use crate::gop::STILL_OPEN;
use crate::io::Storage;
use crate::reader::Reader;
use crate::state::State;
use crate::text::{Entry, Glyph, GlyphMeta, LineVersion, ENDING_OPEN, NO_CURSOR};
use crate::{Error, Result, BEAT_NS};

/// A place in the order line versions were written, which is the order of
/// the text timeline (§13.3): every version written before `time_ns`, and
/// of those written at `time_ns`, the ones numbered up to `ordinal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub time_ns: u64,
    pub ordinal: u64,
}

impl Cut {
    /// Every version.
    pub const ALL: Cut = Cut { time_ns: u64::MAX, ordinal: u64::MAX };

    /// Every version written at or before `at_ns`; every version for None.
    pub fn at(at_ns: Option<u64>) -> Cut {
        Cut { time_ns: at_ns.unwrap_or(u64::MAX), ordinal: u64::MAX }
    }

    /// Whether the cut holds the version written at `time_ns` as `ordinal`.
    pub fn holds(self, time_ns: u64, ordinal: u64) -> bool {
        (time_ns, ordinal) <= (self.time_ns, self.ordinal)
    }
}

// Only the display uses an intermediate line. A stored reference and
// played_cut always identify a complete version.
pub(crate) struct LineFrame {
    pub cut: Cut,
    partial: Option<PartialLine>,
}

impl From<Cut> for LineFrame {
    fn from(cut: Cut) -> Self { Self { cut, partial: None } }
}

struct PartialLine {
    id: u64,
    shown: usize,
    // Keep the old suffix visible until the new text overwrites it.
    suffix: Vec<Glyph>,
}

impl LineFrame {
    fn partial(&self, v: &LineVersion) -> Option<&PartialLine> {
        self.partial.as_ref().filter(|p| p.id == v.line_id && self.cut.ordinal == v.ordinal)
    }

    pub(crate) fn metas<S: Storage>(&self, reader: &mut Reader<S>, v: &mut LineVersion) -> Result<Vec<GlyphMeta>> {
        let mut metas = reader.line_metas(v)?;
        if let Some(p) = self.partial(v) {
            metas.truncate(p.shown);
            metas.extend(p.suffix.iter().map(|g| GlyphMeta { len: g.text.len() as u16, width: g.width, style: g.style }));
            if v.cursor_glyph != NO_CURSOR { v.cursor_glyph = p.shown as u64; }
            v.ending = ENDING_OPEN;
        }
        Ok(metas)
    }

    pub(crate) fn glyphs<S: Storage>(&self, reader: &mut Reader<S>, v: &LineVersion, start: u64, end: u64) -> Result<Vec<Glyph>> {
        let count = (end - start) as usize;
        let Some(p) = self.partial(v) else { return reader.line_glyphs(v, start, count) };
        let n = p.shown.saturating_sub(start as usize).min(count);
        let mut out = reader.line_glyphs(v, start, n)?;
        if n < count {
            let from = (start as usize).saturating_sub(p.shown);
            out.extend_from_slice(p.suffix.get(from..from + count - n).ok_or(Error::Corrupt)?);
        }
        Ok(out)
    }
}

impl<S: Storage> Reader<S> {
    fn text_timeline(&self) -> Tree {
        Tree { kind: TREE_TEXT_TIMELINE, root: self.commit.text_timeline_root }
    }

    /// Where the beat holding `at_ns` begins. Beats count from the start of
    /// the last run to start by `at_ns`; before the first run, from 0.
    pub fn beat_start(&self, at_ns: u64) -> Result<u64> {
        // Runs have consecutive ids and start in order: the last to start
        // by `at_ns` is found by halving.
        let (mut lo, mut hi) = (0, self.committed_run_count()?);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if self.run(mid)?.start_ns <= at_ns {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let origin = if lo == 0 { 0 } else { self.run(lo)?.start_ns };
        Ok(origin + (at_ns - origin) / BEAT_NS * BEAT_NS)
    }

    /// The time a player shows at the playhead `at_ns`. Where the start or
    /// end of a span divides the playhead's beat, the side the playhead is
    /// in plays all of the beat's changes across its own part of the beat:
    /// the time is as far through the beat as the playhead is through that
    /// part. Elsewhere it is `at_ns`. web/lines.js `place` does the same.
    pub fn beat_time(&mut self, at_ns: u64) -> Result<u64> {
        let beat = self.beat_start(at_ns)?;
        let span = match self.span_at_or_before(at_ns) {
            Ok(span) => span,
            Err(Error::NotFound) => return Ok(at_ns),
            Err(e) => return Err(e),
        };
        let end = if span.end_ns == STILL_OPEN { u64::MAX } else { span.end_ns };
        let (a, b) = (span.start_ns.max(beat), end.min(beat + BEAT_NS));
        if b <= a || (a == beat && b == beat + BEAT_NS) {
            return Ok(at_ns);
        }
        let part = u128::from(at_ns.min(b) - a) * u128::from(BEAT_NS) / u128::from(b - a);
        Ok(beat + (part as u64).min(BEAT_NS - 1))
    }

    /// How far into the line versions a player is at `at_ns`, a time
    /// `beat_time` gave: every version of the beats before, and the first
    /// of the beat's own, as large a part of them as the time is of the
    /// beat. With `spread` false, include the entire beat.
    pub fn played_cut(&mut self, at_ns: u64, spread: bool) -> Result<Cut> {
        Ok(self.line_progress(at_ns, spread)?.0)
    }

    // Each version retains its original interval. Subdivide only the active
    // edit, so a seek to a complete version keeps its existing meaning.
    fn line_progress(&self, at_ns: u64, spread: bool) -> Result<(Cut, Option<(u64, u64)>)> {
        let beat = self.beat_start(at_ns)?;
        let end = beat + BEAT_NS;
        if !spread {
            return Ok((Cut { time_ns: end - 1, ordinal: u64::MAX }, None));
        }
        let mut keys = Vec::new();
        self.text_timeline().scan(&self.io, self.end, (beat, 0), &mut |e| {
            if e.key.0 >= end { return false; }
            keys.push((e.key, e.target));
            true
        })?;
        let progress = u128::from(at_ns - beat) * keys.len() as u128;
        let shown = (progress / u128::from(BEAT_NS)) as usize;
        let part = (progress % u128::from(BEAT_NS)) as u64;
        let (time_ns, ordinal) = shown.checked_sub(1).map_or((beat, 0), |i| keys[i].0);
        let next = keys.get(shown).filter(|_| part > 0).map(|e| (e.1, part));
        Ok((Cut { time_ns, ordinal }, next))
    }

    pub(crate) fn line_frame(&mut self, at_ns: u64, spread: bool) -> Result<LineFrame> {
        let (cut, next) = self.line_progress(at_ns, spread)?;
        let Some((target, part)) = next else { return Ok(cut.into()) };
        let Entry::Version(v) = self.entry(target, self.end)? else { return Err(Error::Corrupt) };
        let (prefix, inserted, removed, mut old) = if v.version == 0 {
            (0, self.line_metas(&v)?.len(), 0, Vec::new())
        } else {
            let prev = self.line_version_number(v.line_id, v.version - 1)?;
            if prev.text_root == v.text_root { return Ok(cut.into()); }
            let old = self.line_glyphs(&prev, 0, usize::MAX)?;
            let new = self.line_glyphs(&v, 0, usize::MAX)?;
            let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
            let suffix = old[prefix..].iter().rev().zip(new[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
            (prefix, new.len() - prefix - suffix, old.len() - prefix - suffix, old)
        };
        let n = (u128::from(part) * inserted as u128 / u128::from(BEAT_NS)) as usize;
        if n == 0 { return Ok(cut.into()); }
        old.drain(..prefix + n.min(removed));
        Ok(LineFrame {
            cut: Cut { time_ns: v.observed_ns, ordinal: v.ordinal },
            partial: Some(PartialLine { id: v.line_id, shown: prefix + n, suffix: old }),
        })
    }

    #[cfg(unix)]
    pub(crate) fn search_fraction(&self, cut: Cut) -> Result<f64> {
        let beat = self.beat_start(cut.time_ns)?;
        let (mut seen, mut total) = (0usize, 0usize);
        self.text_timeline().scan(&self.io, self.end, (beat, 0), &mut |entry| {
            if entry.key.0 >= beat + BEAT_NS { return false; }
            total += 1;
            seen += usize::from(cut.holds(entry.key.0, entry.key.1));
            true
        })?;
        Ok(seen as f64 / total.max(1) as f64)
    }

    /// The lines a player shows at `at_ns`, a time `beat_time` gave, laid
    /// out as `layout_viewport` lays them out with anchor 0.
    pub fn layout_played(&mut self, width: u32, height: u32, at_ns: u64, spread: bool) -> Result<State> {
        let frame = self.line_frame(at_ns, spread)?;
        self.layout_scoped(0, 0, width, height, &frame, None)
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Logical playback uses (line id, glyph) as the durable identity of the
/// first visible row. Rebuild only the suffix touched between two cuts.
#[derive(Default)]
pub(crate) struct LineViewport {
    pub(crate) window: Option<crate::run::RunWindow>,
    first: Option<u64>,
    rows: Vec<(u64, u64)>,
    anchor: Option<(u64, u64)>,
    cut: Option<Cut>,
    partial_line: Option<u64>,
    width: u32,
    max: usize,
    top: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl LineViewport {
    pub(crate) fn select(&mut self, window: crate::run::RunWindow) {
        if self.window.is_none_or(|old| old.id != window.id) {
            *self = Self::default();
        }
        self.window = Some(window);
    }

    pub fn wheel(&mut self, delta: i32) -> bool {
        let next = self.top.saturating_add_signed(-(delta as i64) as isize).min(self.max);
        self.anchor = if next == self.max { None } else { Some(self.rows[next]) };
        let changed = next != self.top;
        self.top = next;
        changed
    }

    pub fn scrollbar(&self) -> (u64, u64) {
        (self.max as u64, (self.max - self.top) as u64)
    }

    pub fn layout<S: Storage>(&mut self, r: &mut Reader<S>, width: u32, height: u32, mut frame: LineFrame) -> Result<State> {
        let first = match (self.first, self.window) {
            (Some(id), _) => Some(id),
            (None, Some(window)) => r.first_line_in(window)?,
            (None, None) => r.line_range()?.map(|pair| pair.0),
        };
        let Some(first) = first else { return State::new(width, height) };
        self.first = Some(first);
        let run = self.window.map(|w| w.id);
        if let Some(w) = self.window {
            let limited = w.limit(frame.cut);
            if limited != frame.cut { frame = limited.into(); }
        }
        let cut = frame.cut;
        let partial = frame.partial.as_ref().map(|p| p.id);
        let mut changed = first;
        if let Some(prev) = self.cut.filter(|_| width == self.width) {
            let (mut a, mut b) = ((prev.time_ns, prev.ordinal), (cut.time_ns, cut.ordinal));
            if a > b { std::mem::swap(&mut a, &mut b); }
            changed = self.partial_line.into_iter().chain(partial).min().unwrap_or(u64::MAX);
            if a < b {
                r.text_timeline().scan(&r.io, r.end, a, &mut |e| {
                    if e.key > b { return false; }
                    if e.key > a { changed = changed.min(e.aux); }
                    true
                })?;
            }
        }
        changed = changed.max(first);
        if changed != u64::MAX {
            self.rows.truncate(self.rows.partition_point(|&(id, _)| id < changed));
            if let Some(last) = r.last_line_by(cut)? {
                for id in changed..=last {
                    let mut v = r.line_version_by(id, cut)?;
                    if run.is_some_and(|id| v.run_id != id) { break; }
                    let metas = frame.metas(r, &mut v)?;
                    self.rows.extend(crate::text::row_starts(&metas, width).into_iter().map(|g| (id, g)));
                }
            }
        }
        self.cut = Some(cut);
        self.partial_line = partial;
        self.width = width;
        self.max = self.rows.len().saturating_sub(height as usize);
        self.top = self.anchor.map_or(self.max, |a| self.rows.partition_point(|&k| k <= a)
            .saturating_sub(1).min(self.max));
        if self.top == self.max { return r.layout_scoped(0, 0, width, height, &frame, run); }
        let (line, glyph) = self.rows[self.top];
        let mut view = r.layout_scoped(line, glyph, width, height, &frame, run)?;
        let mut cursor = view.cursor(0)?;
        cursor.visible = false;
        view.set_cursor(0, &cursor)?;
        Ok(view)
    }
}
