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
        let beat = self.beat_start(at_ns)?;
        let end = beat + BEAT_NS;
        if !spread {
            return Ok(Cut { time_ns: end - 1, ordinal: u64::MAX });
        }
        let mut keys = Vec::new();
        self.text_timeline().scan(&self.io, self.end, (beat, 0), &mut |e| {
            let inside = e.key.0 < end;
            if inside {
                keys.push(e.key);
            }
            inside
        })?;
        let shown = (u128::from(at_ns - beat) * keys.len() as u128 / u128::from(BEAT_NS)) as usize;
        // Ordinals start at 1: ordinal 0 holds none of the beat.
        let (time_ns, ordinal) = shown.checked_sub(1).map_or((beat, 0), |i| keys[i]);
        Ok(Cut { time_ns, ordinal })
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
        let cut = self.played_cut(at_ns, spread)?;
        self.layout_by(0, 0, width, height, cut)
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

    pub fn layout<S: Storage>(&mut self, r: &mut Reader<S>, width: u32, height: u32, cut: Cut) -> Result<State> {
        let first = match (self.first, self.window) {
            (Some(id), _) => Some(id),
            (None, Some(window)) => r.first_line_in(window)?,
            (None, None) => r.line_range()?.map(|pair| pair.0),
        };
        let Some(first) = first else { return State::new(width, height) };
        self.first = Some(first);
        let run = self.window.map(|w| w.id);
        let cut = self.window.map_or(cut, |w| w.limit(cut));
        let mut changed = first;
        if let Some(prev) = self.cut.filter(|_| width == self.width) {
            let (mut a, mut b) = ((prev.time_ns, prev.ordinal), (cut.time_ns, cut.ordinal));
            if a > b { std::mem::swap(&mut a, &mut b); }
            changed = u64::MAX;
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
                    let v = r.line_version_by(id, cut)?;
                    if run.is_some_and(|id| v.run_id != id) { break; }
                    self.rows.extend(r.line_rows(&v, width)?.into_iter().map(|g| (id, g)));
                }
            }
        }
        self.cut = Some(cut);
        self.width = width;
        self.max = self.rows.len().saturating_sub(height as usize);
        self.top = self.anchor.map_or(self.max, |a| self.rows.partition_point(|&k| k <= a)
            .saturating_sub(1).min(self.max));
        if self.top == self.max { return r.layout_scoped(0, 0, width, height, cut, run); }
        let (line, glyph) = self.rows[self.top];
        let mut view = r.layout_scoped(line, glyph, width, height, cut, run)?;
        let mut cursor = view.cursor(0)?;
        cursor.visible = false;
        view.set_cursor(0, &cursor)?;
        Ok(view)
    }
}
