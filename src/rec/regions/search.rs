//! Read occurrences with a private playhead. A hit retains the cut needed
//! for playback even when several records have the same timestamp.
use super::*;
use crate::rec::frame::Frame;
use crate::{gop::REPR_LOGICAL, io::FileStorage, reader::Reader, BEAT_NS};
use std::{fs::File, path::Path};

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct Hit {
    pub at: u64,
    pub time: u64,
    pub op: u64,
    pub line: u64,
    pub logical: bool,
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
    fn bounds(&mut self, rect: [u16; 4]);
    fn add(&mut self, hit: Hit, text: String);
    fn checkpoint(&mut self) -> Result<()>;
}

fn outward(n: usize, pivot: usize) -> impl Iterator<Item = usize> {
    (0..pivot.max(n - pivot)).flat_map(move |d| {
        [pivot.checked_sub(d + 1), (pivot + d < n).then_some(pivot + d)]
            .into_iter()
            .flatten()
    })
}

fn text(rec: &Recording, f: &Frame, y: u16, left: u16, right: u16) -> Result<String> {
    let mut bytes = Vec::new();
    if y < f.rows {
        let mut wide = false;
        for x in left..=right.min(f.cols - 1) {
            let c = f.screens[f.active as usize].cell(f.index(y, x));
            let g = rec.text(c[0]).ok_or(Error::Corrupt)?;
            if !g.is_empty() {
                bytes.extend_from_slice(g);
            } else if !wide {
                bytes.push(b' ');
            }
            wide = c[3] >> 12 & 3 == 2;
        }
    }
    while bytes.last() == Some(&b' ') {
        bytes.pop();
    }
    String::from_utf8(bytes).map_err(|_| Error::Corrupt)
}

// A region marker restores the title with a second OP_EXTRA. If the next
// opcode implements that displacement, it describes the same eviction.
// Never merge on text equality. Two consecutive scrolls can evict equal rows.
fn implements_marker(body: &[u8], marker: &Event, event: &Event) -> bool {
    use crate::rec::moves::{OP_EXTRA, OP_SCROLL, OP_SCROLL_ROWS};
    let (a, b) = (marker.reference, event.reference);
    if marker.rect.right == u16::MAX
        || event.rect.right != u16::MAX
        || a.move_index & BYTE == 0
        || b.move_index & BYTE == 0
        || (a.time_ns, a.screen, a.k, marker.rect.top, marker.rect.bottom)
            != (b.time_ns, b.screen, b.k, event.rect.top, event.rect.bottom)
    {
        return false;
    }
    let mut rd = Rd {
        b: body,
        i: (a.move_index & !BYTE) as usize,
    };
    for _ in 0..2 {
        if rd.byte() != Ok(OP_EXTRA) {
            return false;
        }
        let Ok(len) = rd.var() else { return false };
        if rd.take(len as usize).is_err() {
            return false;
        }
    }
    rd.i == (b.move_index & !BYTE) as usize && matches!(rd.byte(), Ok(OP_SCROLL | OP_SCROLL_ROWS))
}

fn region(rec: &mut Recording, s: Scope, at: u64, sink: &mut impl Sink) -> Result<()> {
    let mut ph = Playhead::default();
    ph.seek(rec, at, s.center < s.end)?;
    let mut regions = Regions::default();
    regions.select(rec, &ph)?;
    let Some(r) = regions
        .regions
        .iter()
        .rev()
        .find(|r| r.rect.contains(s.row as u16, s.col as u16))
    else {
        sink.bounds([u16::MAX, 0, 0, 0]);
        return Ok(());
    };
    let b = r.rect;
    sink.bounds([b.top, b.left, b.bottom, b.right]);
    for y in b.top..=b.bottom {
        let line = text(rec, ph.frame().ok_or(Error::Corrupt)?, y, b.left, b.right)?;
        sink.add(
            Hit {
                at: s.center,
                time: at,
                op: if s.center < s.end { u64::MAX } else { u64::MAX - 1 },
                line: r.rows.len() as u64 + u64::from(y - b.top) + 1,
                logical: false,
            },
            line,
        );
    }
    let mut reader = Playhead::default();
    for (i, row) in r.rows.iter().enumerate().rev() {
        sink.checkpoint()?;
        let (time, op) = row.at;
        let frame = reader.seek_move(rec, time, op as usize)?;
        let line = text(rec, frame, row.y, row.left, row.right)?;
        sink.add(
            Hit {
                at: time.clamp(s.start, s.end),
                time,
                op: op.into(),
                line: i as u64 + 1,
                logical: false,
            },
            line,
        );
    }
    Ok(())
}

fn lines(r: &mut Reader<FileStorage>, s: Scope, sink: &mut impl Sink) -> Result<()> {
    let Some((first, last)) = r.line_range()? else {
        return Ok(());
    };
    let cut = if s.row >= 0 {
        let time = r.beat_time(s.center)?;
        r.played_cut(time, s.center < s.end)?
    } else {
        crate::played::Cut::at(Some(s.end))
    };
    let first = if s.start == 0 {
        first
    } else {
        first.max(r.last_line_at(Some(s.start - 1))?.unwrap_or(first))
    };
    let last = r.last_line_by(cut)?.unwrap_or(0).min(last);
    if first > last {
        return Ok(());
    }
    let pivot = r.last_line_at(Some(s.center))?.unwrap_or(0).min(last);
    for i in outward((last - first + 1) as usize, (pivot + 1).saturating_sub(first) as usize) {
        sink.checkpoint()?;
        let id = first + i as u64;
        let last_version = r.line_version_by(id, cut)?;
        let first_version = if s.row >= 0 { last_version.version } else { 0 };
        let mut prior: Option<(Hit, String)> = None;
        for k in first_version..=last_version.version {
            let earlier;
            let v = if k == last_version.version {
                &last_version
            } else {
                sink.checkpoint()?;
                earlier = r.line_version_number(id, k)?;
                &earlier
            };
            if v.observed_ns < s.start {
                continue;
            }
            let text = String::from_utf8(r.line_text(v)?).map_err(|_| Error::Corrupt)?;
            // A growing line is one occurrence. Preserve the text erased
            // by an overwrite, even when both versions share a timestamp.
            if let Some((hit, old)) = prior.take() {
                if !text.starts_with(&old) {
                    sink.add(hit, old);
                }
            }
            prior = Some((
                Hit {
                    at: v.observed_ns,
                    time: v.observed_ns,
                    op: v.ordinal,
                    line: id,
                    logical: true,
                },
                text,
            ));
        }
        if let Some((hit, text)) = prior {
            sink.add(hit, text);
        }
    }
    Ok(())
}

pub fn scan<S: Sink>(path: &Path, s: Scope, sink: &mut S) -> Result<()> {
    let mut r = Reader::open(FileStorage::new(File::open(path).map_err(|_| Error::Io)?))?;
    let mut spans = Vec::new();
    for i in 1.. {
        match r.span(i) {
            Ok(span) if span.start_ns <= s.end => spans.push(span),
            Ok(_) | Err(Error::NotFound) => break,
            Err(e) => return Err(e),
        }
    }
    let spatial = |at| {
        spans
            .iter()
            .rev()
            .find(|p| p.start_ns <= at)
            .is_some_and(|p| p.representation != REPR_LOGICAL)
    };
    let screens = path.with_extension("th5");
    if s.row >= 0 {
        if !spatial(s.center) {
            return lines(&mut r, s, sink);
        }
        return region(&mut Recording::open(&screens)?, s, r.beat_time(s.center)?, sink);
    }
    let scan_screens = |sink: &mut S| -> Result<()> {
        if !spans.iter().any(|p| p.representation != REPR_LOGICAL) {
            return Ok(());
        }
        let mut rec = Recording::open(&screens)?;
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
            if time >= end {
                continue;
            }
            let refs = c.scrolls();
            let mut idx = refs.partition_point(|e| e.time_ns < time);
            let mut moves = Vec::new();
            while idx < refs.len() && refs[idx].time_ns < end {
                let body = c.slice_bytes(c.slices() - 1);
                let e = Event::decode(refs[idx], body)?;
                if e.action == 0
                    && e.reference.k != 0
                    && !moves.last().is_some_and(|prev| implements_marker(body, prev, &e))
                {
                    moves.push(e);
                }
                idx += 1;
            }
            let mut moves = moves.into_iter().peekable();
            let mut before = Vec::new();
            if time > s.start && spatial(time - 1) && time > rec.origin_ns() {
                let f = ph.seek(&mut rec, time - 1, false)?;
                for y in 0..f.rows {
                    before.push(text(&rec, f, y, 0, u16::MAX)?);
                }
            }
            for beat in (time..end).step_by(BEAT_NS as usize) {
                sink.checkpoint()?;
                let last = (beat + BEAT_NS - 1).min(s.end);
                let at = beat.max(s.start);
                if at > last {
                    break;
                }
                let active = spatial(at) || spatial(last);
                if active && moves.peek().is_none_or(|e| e.reference.time_ns > beat) {
                    for op in ph.changes(&mut rec, beat)? {
                        let f = ph.seek_move(&mut rec, beat, op)?;
                        let y = f.cursor.0;
                        if y >= f.rows {
                            continue;
                        }
                        before.resize(f.rows as usize, String::new());
                        let line = text(&rec, f, y, 0, u16::MAX)?;
                        if before[y as usize] != line {
                            before[y as usize] = line.clone();
                            sink.add(
                                Hit {
                                    at,
                                    time: beat,
                                    op: op as u64,
                                    line: y.into(),
                                    logical: false,
                                },
                                line,
                            );
                        }
                    }
                }
                while let Some(e) = moves.next_if(|e| e.reference.time_ns <= beat) {
                    sink.checkpoint()?;
                    let m = e.reference;
                    if !active {
                        continue;
                    }
                    let f = ph.seek_move(&mut rec, beat, m.move_index as usize)?;
                    let b = e.rect;
                    let n = m.k.unsigned_abs();
                    let first = if m.k > 0 { u32::from(b.top) } else { u32::from(b.bottom) + 1 - n };
                    for y in first..first + n {
                        let line = text(&rec, f, y as u16, b.left, b.right)?;
                        if before.get(y as usize) != Some(&line) {
                            sink.add(
                                Hit {
                                    at,
                                    time: beat,
                                    op: m.move_index.into(),
                                    line: y.into(),
                                    logical: false,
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
                if !active {
                    before.clear();
                    continue;
                }
                let f = ph.seek(&mut rec, beat, false)?;
                before.resize(f.rows as usize, String::new());
                for y in 0..f.rows {
                    let line = text(&rec, f, y, 0, u16::MAX)?;
                    if before[y as usize] != line {
                        before[y as usize] = line.clone();
                        sink.add(
                            Hit {
                                at: last,
                                time: beat,
                                op: u64::MAX - 1,
                                line: y.into(),
                                logical: false,
                            },
                            line,
                        );
                    }
                }
            }
        }
        Ok(())
    };
    if spatial(s.center) {
        scan_screens(sink)?;
        lines(&mut r, s, sink)
    } else {
        lines(&mut r, s, sink)?;
        scan_screens(sink)
    }
}
