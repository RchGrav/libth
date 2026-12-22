//! Read occurrences with a private playhead. A hit retains the cut needed
//! for playback even when several records have the same timestamp.
use super::*;
mod pinot;
use crate::rec::frame::Frame;
use crate::search::Source;
use crate::BEAT_NS;
use std::collections::HashMap;

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct Hit {
    pub at: u64,
    pub time: u64,
    pub op: u64,
    pub line: u64,
    pub logical: bool, // Reserved C ABI field. Beat hits always use the screen coordinates.
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Scope {
    pub start: u64,
    pub end: u64,
    pub center: u64,
    pub row: i32,
    pub col: i32,
}

pub trait Sink {
    /// An incremental search already retained rows before this cut.
    fn resuming(&self) -> bool {
        false
    }
    fn bounds(&mut self, rect: [u16; 4]);
    fn add(&mut self, hit: Hit, text: String);
    fn checkpoint(&mut self) -> Result<()>;
}

fn outward(n: usize, pivot: usize) -> impl Iterator<Item = usize> {
    (0..pivot.max(n - pivot)).flat_map(move |d| {
        [
            pivot.checked_sub(d + 1),
            (pivot + d < n).then_some(pivot + d),
        ]
        .into_iter()
        .flatten()
    })
}

// Group the same continuations as history.read before the application
// masks text or considers it for a match. A frozen grid keeps each row.
fn text(rec: &Recording, f: &Frame, y: u16) -> Result<String> {
    let (terminal, wraps, _) = metadata(f);
    if terminal && y > 0 && wrapped(wraps, y - 1) {
        return Ok(String::new());
    }
    let mut line = String::new();
    for row in y..f.rows {
        page::append(rec, f, row, f.cols, &mut line)?;
        if !terminal || !wrapped(wraps, row) {
            break;
        }
    }
    line.truncate(line.trim_end_matches(' ').len());
    Ok(line)
}

fn region(rec: &mut Recording, s: Scope, at: u64, sink: &mut impl Sink) -> Result<()> {
    let mut ph = Playhead::default();
    ph.seek_beat(rec, at, s.center < s.end)?;
    let mut history = History::default();
    history.select(rec, &ph)?;
    let f = ph.frame().ok_or(Error::Corrupt)?;
    sink.bounds([0, 0, f.rows - 1, f.cols - 1]);
    let mut reader = Playhead::default();
    let mut line = String::new();
    let mut start = 0;
    let (terminal, wraps, _) = metadata(f);
    let count = history.rows.len() + usize::from(f.rows);
    for i in 0..count {
        let continued = if let Some(row) = history.rows.get(i) {
            sink.checkpoint()?;
            let frame = row.seek(&mut reader, rec)?;
            page::append(rec, frame, row.y, row.end.unwrap_or(frame.cols), &mut line)?;
            row.wrapped
        } else {
            if rec.shown() != Some(ph.position()?.0) {
                rec.prepare_chunk(ph.position()?.0)?;
            }
            let y = (i - history.rows.len()) as u16;
            page::append(rec, f, y, f.cols, &mut line)?;
            terminal && wrapped(wraps, y)
        };
        if continued && i + 1 < count {
            continue;
        }
        let (time, op) = history
            .rows
            .get(start)
            .map(|r| (r.time, u64::from(r.op)))
            .unwrap_or((
                at,
                if s.center < s.end {
                    u64::MAX
                } else {
                    u64::MAX - 1
                },
            ));
        line.truncate(line.trim_end_matches(' ').len());
        sink.add(
            Hit {
                logical: false,
                at: time.clamp(s.start, s.end),
                time,
                op,
                line: start as u64 + 1,
            },
            std::mem::take(&mut line),
        );
        start = i + 1;
    }
    Ok(())
}

pub(crate) fn scan_source<S: Sink>(source: &dyn Source, s: Scope, sink: &mut S) -> Result<()> {
    if let Some((origin, a)) = source.pinot(s.end)? {
        return pinot::scan(origin, a, s, sink);
    }
    if s.row >= 0 {
        return region(&mut source.screens()?, s, s.center, sink);
    }
    let mut rec = source.screens()?;
    let mut ph = Playhead::default();
    let mut windows = Vec::new();
    let starts = rec.starts();
    let mut ends = HashMap::new();
    for (i, &start) in starts.iter().enumerate() {
        let next = starts.get(i + 1).copied().unwrap_or(u64::MAX);
        if start > s.end || start.saturating_add(3840 * BEAT_NS) < s.start {
            continue;
        }
        for offset in (0..3840u32).step_by(32) {
            let time = start + u64::from(offset) * BEAT_NS;
            if time < next && time <= s.end && time + 32 * BEAT_NS > s.start {
                windows.push((time, start, next));
            }
        }
    }
    let pivot = windows.partition_point(|w| w.0 <= s.center);
    for i in outward(windows.len(), pivot) {
        let (time, start, next) = windows[i];
        rec.prepare_chunk(start)?;
        let c = rec.chunk(start).ok_or(Error::Corrupt)?;
        if let std::collections::hash_map::Entry::Vacant(e) = ends.entry(start) {
            e.insert(start + u64::from(c.beats()?.max(1)) * BEAT_NS);
        }
        let end = (time + 32 * BEAT_NS).min(ends[&start]).min(next);
        // The selected run or a live rescan can start partway through
        // this window. Keep its first overlapping beat and skip older moves.
        let time = time + (s.start.saturating_sub(time) / BEAT_NS) * BEAT_NS;
        if time >= end {
            continue;
        }
        let refs = c.scrolls();
        let mut idx = refs.partition_point(|e| e.time_ns < time);
        let mut moves = Vec::new();
        while idx < refs.len() && refs[idx].time_ns < end {
            if refs[idx].k != 0 {
                moves.push(refs[idx]);
            }
            idx += 1;
        }
        let mut moves = moves.into_iter().peekable();
        let mut before = Vec::new();
        if (time > s.start || sink.resuming()) && time > rec.origin_ns() {
            let f = ph.seek(&mut rec, time - 1, false)?;
            for y in 0..f.rows {
                before.push(text(&rec, f, y)?);
            }
        }
        for beat in (time..end).step_by(BEAT_NS as usize) {
            sink.checkpoint()?;
            let last = (beat + BEAT_NS - 1).min(s.end);
            let at = beat.max(s.start);
            if at > last {
                break;
            }
            if moves.peek().is_none_or(|e| e.time_ns > beat) {
                let changes = ph.changes(&mut rec, beat)?;
                // A terminal may publish wrap metadata at the end of the beat.
                let wraps = if changes.is_empty() {
                    Vec::new()
                } else {
                    let frame = ph.seek(&mut rec, beat, false)?;
                    let (terminal, bits, _) = metadata(frame);
                    if terminal {
                        bits.to_vec()
                    } else {
                        Vec::new()
                    }
                };
                for (op, cursor_move) in changes {
                    let f = ph.seek_move(&mut rec, beat, op)?;
                    let y = f.cursor.0;
                    if y >= f.rows || wrapped(&wraps, y) || y > 0 && wrapped(&wraps, y - 1) {
                        continue;
                    }
                    before.resize(f.rows as usize, String::new());
                    let line = text(&rec, f, y)?;
                    // A forward move on the same row can skip a run of unchanged
                    // cells inside a write. Only the completed overwrite is a line.
                    let x = f.cursor.1;
                    if cursor_move {
                        let next = ph.seek_move(&mut rec, beat, op + 1)?;
                        if next.cursor.0 == y && next.cursor.1 > x {
                            continue;
                        }
                    }
                    if before[y as usize] != line {
                        before[y as usize] = line.clone();
                        sink.add(
                            Hit {
                                logical: false,
                                at,
                                time: beat,
                                op: op as u64,
                                line: y.into(),
                            },
                            line,
                        );
                    }
                }
            }
            while let Some(e) = moves.next_if(|e| e.time_ns <= beat) {
                sink.checkpoint()?;
                let m = e;
                let f = ph.seek_move(&mut rec, beat, m.move_index as usize)?;
                let b = e;
                let n = m.k.unsigned_abs();
                let first = if m.k > 0 {
                    u32::from(b.top)
                } else {
                    u32::from(b.bottom) + 1 - n
                };
                for y in first..first + n {
                    let line = text(&rec, f, y as u16)?;
                    if before.get(y as usize) != Some(&line) {
                        sink.add(
                            Hit {
                                logical: false,
                                at,
                                time: beat,
                                op: m.move_index.into(),
                                line: y.into(),
                            },
                            line,
                        );
                    }
                }
                if let Some(rows) = before.get_mut(b.top as usize..=b.bottom as usize) {
                    let n = m.k.unsigned_abs() as usize;
                    if m.k > 0 {
                        rows.rotate_left(n);
                    } else {
                        rows.rotate_right(n);
                    }
                    let first = if m.k > 0 { rows.len() - n } else { 0 };
                    rows[first..first + n].fill(String::new());
                }
            }
            let f = ph.seek(&mut rec, beat, false)?;
            before.resize(f.rows as usize, String::new());
            for y in 0..f.rows {
                let line = text(&rec, f, y)?;
                if before[y as usize] != line {
                    before[y as usize] = line.clone();
                    sink.add(
                        Hit {
                            logical: false,
                            at: last,
                            time: beat,
                            op: u64::MAX - 1,
                            line: y.into(),
                        },
                        line,
                    );
                }
            }
        }
    }
    Ok(())
}
