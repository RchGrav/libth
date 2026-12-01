//! SPEC.md, amendment A1: a blank that is drawn over at once is not
//! recorded.
//!
//! Why: a program that clears the screen and draws it again shows a blank
//! for about a millisecond. When the clear and the redraw fall on two sides
//! of a beat, the blank would be recorded as a change that nobody saw, and a
//! full capture that landed on it would be a blank screen.
//!
//! The sweep works on changes that are still in memory, written out as plain
//! "this cell went from A to B" steps.
//!
//! On a beat: for a step that makes a visible cell blank, it looks for the
//! next write of something visible to that cell, in the rest of that beat or
//! in the next beat. When there is one, the blank step takes that value and
//! the later write is removed: moved, not copied. A step that then goes from
//! A to A is dropped by the caller. That is the look back: when the cell is
//! drawn the same as before, the earlier content simply stays where it was.
//!
//! On a full capture: a cell that is blank in the capture and is filled in
//! the next beat takes the fill. There is no look back, because a capture
//! stores every cell whether it changed or not.

use std::collections::{HashMap, HashSet};

use crate::cell::{Cell, ROLE_EMPTY, ROLE_LEADING};
use crate::key::{Key, KIND_CELL};
use crate::shift::RowShift;

/// One change with both sides written out, or a scroll.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Step {
    Set { key: Key, before: Option<Vec<u8>>, after: Option<Vec<u8>> },
    Shift(RowShift),
}

/// Whether a cell value shows nothing: the erased cell, with or without a
/// background colour (§5.7).
pub fn is_blank(value: &Option<Vec<u8>>) -> bool {
    value.as_deref().and_then(|v| Cell::decode(v).ok()).is_some_and(|c| c.role == ROLE_EMPTY)
}

/// Whether a non-blank cell can move safely on its own without splitting a
/// wide glyph pair (§5.7.2) or outrunning a hyperlink registration (§5.9).
fn can_move_alone(value: &Option<Vec<u8>>) -> bool {
    value
        .as_deref()
        .and_then(|v| Cell::decode(v).ok())
        .is_some_and(|c| c.role == ROLE_LEADING && c.width == 1 && c.style.hyperlink_id == 0)
}

/// Where a step is: which transaction of the window, and which step in it.
type At = (usize, usize);

/// A scroll's place and region. After a scroll, a key in the region names a
/// different cell, so nothing is carried across it.
struct Scroll {
    at: At,
    buffer: u8,
    top: u32,
    bottom: u32,
}

impl Scroll {
    fn of(at: At, shift: &RowShift) -> Scroll {
        Scroll { at, buffer: shift.buffer, top: shift.top_row, bottom: shift.bottom_row }
    }

    fn moves(&self, key: &Key) -> bool {
        key.buffer == self.buffer && key.row_of().is_some_and(|r| (self.top..=self.bottom).contains(&r))
    }
}

/// Makes the writes at `places` change nothing: the value they led up to is
/// already there, because an earlier step took it.
fn settle(window: &mut [Vec<Step>], places: &[At], value: &Option<Vec<u8>>) {
    for (t, i) in places {
        if let Step::Set { before, after, .. } = &mut window[*t][*i] {
            *before = value.clone();
            *after = value.clone();
        }
    }
}

fn after_of(window: &[Vec<Step>], (t, i): At) -> Option<Vec<u8>> {
    match &window[t][i] {
        Step::Set { after, .. } => after.clone(),
        Step::Shift(_) => None,
    }
}

/// Sweeps the transactions `beat` (indexes into `window`) of one beat. The
/// window runs on to the end of the next beat, which is as far as a fill is
/// looked for: a cell still blank after that was seen blank.
///
/// A step the sweep empties stays in place with both sides equal, so the
/// places of later steps do not move; the caller drops such steps.
pub fn sweep_beat(window: &mut [Vec<Step>], beat: std::ops::Range<usize>) {
    // Where each cell is written, in order, and where the scrolls are. Built
    // once: a cleared screen is thousands of blank steps, and each must find
    // its fill without reading the window again.
    let mut writes: HashMap<Key, Vec<At>> = HashMap::new();
    let mut scrolls = Vec::new();
    for (t, steps) in window.iter().enumerate().skip(beat.start) {
        for (i, step) in steps.iter().enumerate() {
            match step {
                Step::Set { key, .. } if key.kind == KIND_CELL => writes.entry(*key).or_default().push((t, i)),
                Step::Shift(shift) => scrolls.push(Scroll::of((t, i), shift)),
                Step::Set { .. } => {}
            }
        }
    }
    for t in beat {
        for i in 0..window[t].len() {
            let Step::Set { key, before, after } = &window[t][i] else { continue };
            // A step that makes a visible cell blank, and nothing else.
            if key.kind != KIND_CELL || before.is_none() || is_blank(before) || !is_blank(after) {
                continue;
            }
            let key = *key;
            let later = &writes[&key];
            let from = later.partition_point(|at| *at <= (t, i));
            let mut passed = Vec::new();
            let mut fill = None;
            for at in &later[from..] {
                let scrolled = scrolls.iter().any(|s| s.at > (t, i) && s.at < *at && s.moves(&key));
                let value = after_of(window, *at);
                if scrolled || value.is_none() {
                    break; // the cell moved away, or is gone: the blank is real
                }
                if !is_blank(&value) {
                    if can_move_alone(&value) {
                        fill = Some(*at);
                    }
                    break;
                }
                passed.push(*at); // blank again over blank: it goes with the fill
            }
            let Some(fill) = fill else { continue };
            let taken = after_of(window, fill);
            passed.push(fill);
            settle(window, &passed, &taken); // moved, not copied
            if let Step::Set { after, .. } = &mut window[t][i] {
                *after = taken;
            }
        }
    }
}

/// The capture rule. `ahead` holds the transactions of the beat after a full
/// capture. Each cell that is blank in the capture and that this beat fills
/// gives up its fill: the fill is taken out of the beat and returned, to be
/// recorded at the capture.
pub fn take_for_capture(ahead: &mut [Vec<Step>]) -> Vec<Step> {
    // A cell's value in the capture is the "before" of the first step that
    // touches it in the next beat. One pass over the beat finds every cell
    // that was blank there, with no need to look at the capture itself.
    let mut blank_so_far: HashMap<Key, (Vec<u8>, Vec<At>)> = HashMap::new();
    let mut settled: HashSet<Key> = HashSet::new();
    let mut scrolls: Vec<Scroll> = Vec::new();
    let mut takes = Vec::new();
    for (t, steps) in ahead.iter().enumerate() {
        for (i, step) in steps.iter().enumerate() {
            let (key, before, after) = match step {
                Step::Shift(shift) => {
                    let scroll = Scroll::of((t, i), shift);
                    blank_so_far.retain(|k, _| !scroll.moves(k));
                    scrolls.push(scroll);
                    continue;
                }
                Step::Set { key, before, after } if key.kind == KIND_CELL => (key, before, after),
                Step::Set { .. } => continue,
            };
            if settled.contains(key) {
                continue;
            }
            let first_sight = !blank_so_far.contains_key(key);
            if first_sight {
                let blank_in_capture = before.is_some() && is_blank(before) && !scrolls.iter().any(|s| s.moves(key));
                if !blank_in_capture {
                    settled.insert(*key);
                    continue;
                }
                blank_so_far.insert(*key, (before.clone().unwrap(), Vec::new()));
            }
            if after.is_some() && is_blank(after) {
                blank_so_far.get_mut(key).unwrap().1.push((t, i));
                continue;
            }
            let (blank, mut places) = blank_so_far.remove(key).unwrap();
            settled.insert(*key);
            if can_move_alone(after) {
                places.push((t, i));
                takes.push((*key, blank, places));
            }
        }
    }
    takes.sort_by_key(|(key, _, _)| *key);
    let mut moved = Vec::new();
    for (key, blank, places) in takes {
        let taken = after_of(ahead, *places.last().unwrap());
        settle(ahead, &places, &taken);
        moved.push(Step::Set { key, before: Some(blank), after: taken });
    }
    moved
}
