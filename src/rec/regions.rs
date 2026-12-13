//! Playback viewports. The spatial playhead owns the selected frame.
//! A separate playhead follows historical references without changing it.
use super::{file::Recording, playhead::Playhead, scroll_index::ScrollRef, Rd};
use crate::{
    cell::{Cell, RowMeta, ROW_SOFT_WRAP},
    state::State,
    Error, Result,
};
use std::collections::HashMap;
use super::playhead::Bookmark;

const BYTE: u32 = 1 << 31;
type Origin = (u64, u32);
type Cut = (u64, u64, usize, usize);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rect {
    top: u16,
    bottom: u16,
    left: u16,
    right: u16,
}

impl Rect {
    fn contains(self, row: u16, col: u16) -> bool {
        (self.top..=self.bottom).contains(&row) && (self.left..=self.right).contains(&col)
    }

    fn area(self) -> u64 {
        (1 + u64::from(self.bottom - self.top)) * (1 + u64::from(self.right - self.left))
    }
}

#[derive(Clone, Copy)]
struct Event {
    reference: ScrollRef,
    rect: Rect,
    id: u16,
    action: u8,
}

impl Event {
    fn decode(mut e: ScrollRef, body: &[u8]) -> Result<Self> {
        let mut rect = Rect {
            top: e.top,
            bottom: e.bottom,
            left: 0,
            right: u16::MAX,
        };
        let (mut id, mut action) = (0, 0);
        if e.k == 0 && e.bottom == 65534 {
            // Metadata references point directly to the operation in the body.
            let mut rd = Rd {
                b: body,
                i: (e.move_index & !BYTE) as usize,
            };
            match rd.byte()? {
                super::moves::OP_RESIZE => {
                    action = 4;
                    rect.top = 0;
                    rect.bottom = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    rect.right = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                }
                super::moves::OP_EXTRA => {
                    if rd.var()? != 20 || rd.take(5)? != b"\0BM6R" {
                        return Err(Error::Corrupt);
                    }
                    action = rd.byte()?;
                    if action > 3 {
                        return Err(Error::Corrupt);
                    }
                    let mut word = || Ok::<_, Error>(u16::from_le_bytes([rd.byte()?, rd.byte()?]));
                    id = word()?;
                    rect = Rect {
                        top: word()?,
                        bottom: word()?,
                        left: word()?,
                        right: word()?,
                    };
                    e.k = i32::from_le_bytes(rd.take(4)?.try_into().unwrap());
                }
                _ => return Err(Error::Corrupt),
            }
        } else if e.k == 0 {
            action = 2;
        }
        if rect.top > rect.bottom
            || rect.left > rect.right
            || e.k.unsigned_abs() > 1 + u32::from(rect.bottom - rect.top)
        {
            return Err(Error::Corrupt);
        }
        Ok(Self {
            reference: e,
            rect,
            id,
            action,
        })
    }

    fn visible(&self, (start, beat, ordinal, byte): Cut) -> bool {
        let e = self.reference;
        if e.time_ns != beat {
            return e.time_ns < beat;
        }
        if e.move_index & BYTE != 0 {
            e.time_ns >= start && ((e.move_index & !BYTE) as usize) < byte
        } else {
            (e.move_index as usize) < ordinal
        }
    }
}

struct Row {
    sequence: usize,
    at: Origin,
    y: u16,
    left: u16,
    right: u16,
    wrapped: bool,
}

struct Region {
    origin: Origin,
    rect: Rect,
    id: u16,
    rows: Vec<Row>,
    inherited: u16,
    order: usize,
}

// The last eviction and the exact frame at the wheel event describe
// the visible rows that had not yet scrolled into history.
struct Anchor {
    first: (Origin, u16),
    last: (Origin, u16),
    frame: Bookmark,
    rect: Rect,
}

impl Anchor {
    fn split(&self, r: &Region, up: usize, now: Bookmark) -> Option<usize> {
        if up == 0 || self.frame > now || self.rect != r.rect { return None; }
        r.rows[r.rows.len() - up..].iter().position(|row| (row.at, row.y) == self.last).map(|n| n + 1)
    }
}

#[derive(Default)]
pub struct Regions {
    // An anchor names an occurrence, including equal rows from one scroll.
    anchors: HashMap<(bool, Origin), Anchor>,
    mouse: bool,
    revision: Option<(usize, u16, u16, u8, bool)>,
    events: Vec<Event>,
    loaded: usize,
    cut: Option<Cut>,
    regions: Vec<Region>,
}

impl Regions {
    pub fn refresh(&mut self) {
        self.events.clear();
        self.loaded = 0;
        self.cut = None;
        self.revision = None;
    }

    pub fn active(&self) -> bool {
        self.regions.iter().any(|r| self.offset(r) != 0)
    }

    pub fn scrollbar(&self) -> (usize, usize) {
        if self.mouse {
            return (0, 0);
        }
        self.regions.first().map_or((0, 0), |r| (r.rows.len(), self.offset(r)))
    }

    pub fn select(&mut self, rec: &mut Recording, ph: &Playhead) -> Result<()> {
        let cut = ph.position()?;
        if self.cut == Some(cut) {
            return Ok(());
        }
        let f = ph.frame().ok_or(Error::NotFound)?;
        let starts = rec.starts();
        for &start in &starts[self.loaded..] {
            if start > cut.0 {
                break;
            }
            rec.prepare_chunk(start)?;
            let c = rec.chunk(start).ok_or(Error::Corrupt)?;
            let body = c.slice_bytes(c.slices() - 1);
            for &e in c.scrolls() {
                self.events.push(Event::decode(e, body)?);
            }
            self.loaded += 1;
        }
        if rec.shown() != Some(cut.0) {
            rec.prepare_chunk(cut.0)?;
        }
        let mouse = matches!(f.extra.strip_prefix(b"\0BM6T"), Some([flags, ..]) if flags & 2 != 0);
        let count = self.events.partition_point(|event| event.visible(cut));
        let revision = (count, f.rows, f.cols, f.active, mouse);
        if self.revision == Some(revision) {
            self.cut = Some(cut);
            return Ok(());
        }
        self.mouse = mouse;
        self.revision = Some(revision);
        self.regions.clear();
        let mut boundary = (0, 0);
        let mut inherited = 0;
        let mut serial = 0;
        let events = &self.events[..count];
        let first = events.iter().rposition(|e| e.action == 2 && e.reference.screen == f.active).unwrap_or(0);
        for (sequence, event) in events.iter().enumerate().skip(first) {
            let e = event.reference;
            let rect = event.rect;
            if event.action == 4 {
                self.regions.retain_mut(|r| {
                    if r.rect.top >= rect.bottom || r.rect.left >= rect.right {
                        return false;
                    }
                    r.rect.bottom = if r.rect.bottom == e.top && r.id == 0 {
                        rect.bottom - 1
                    } else {
                        r.rect.bottom.min(rect.bottom - 1)
                    };
                    if r.rect.right != u16::MAX {
                        r.rect.right = r.rect.right.min(rect.right - 1);
                    }
                    true
                });
                continue;
            }
            if e.screen != f.active {
                continue;
            }
            if event.action == 2 {
                self.regions.clear();
                boundary = (e.time_ns, e.move_index);
                inherited = if e.bottom == u16::MAX { e.top } else { 0 };
                continue;
            }
            let at = (e.time_ns, e.move_index);
            let matches = |r: &Region| {
                if event.id != 0 {
                    r.id == event.id
                } else {
                    r.rect == rect
                }
            };
            if event.action == 1 || event.action == 3 {
                self.regions.retain(|r| !matches(r));
                if event.action == 1 {
                    continue;
                }
            }
            let i = self.regions.iter().position(matches).unwrap_or(self.regions.len());
            if i == self.regions.len() {
                serial += 1;
                self.regions.push(Region {
                    origin: at,
                    id: event.id,
                    rect,
                    rows: Vec::new(),
                    inherited: inherited.saturating_sub(rect.top),
                    order: serial,
                });
            }
            let r = &mut self.regions[i];
            r.rect = rect;
            if e.k < 0 {
                r.rows
                    .truncate(r.rows.len().saturating_sub(e.k.unsigned_abs() as usize));
                continue;
            }
            if rect.top == 0 && rect.right == u16::MAX {
                inherited = inherited.saturating_sub(e.k as u16);
            }
            for n in 0..e.k as u16 {
                if r.inherited > 0 {
                    r.inherited -= 1;
                    continue;
                }
                r.rows.push(Row {
                    sequence,
                    at,
                    y: rect.top + n,
                    left: rect.left,
                    right: rect.right,
                    wrapped: n < 64 && e.wrap_bits & (1 << n) != 0,
                });
            }
        }
        if !mouse {
            let mut rows: Vec<_> = self.regions.drain(..).flat_map(|r| r.rows).collect();
            rows.sort_by_key(|r| r.sequence);
            for row in &mut rows {
                row.left = 0;
                row.right = u16::MAX;
            }
            let rect = Rect {
                top: 0,
                bottom: f.rows - 1,
                left: 0,
                right: f.cols - 1,
            };
            self.regions.push(Region {
                origin: boundary,
                rect,
                id: 0,
                rows,
                inherited: 0,
                order: 0,
            });
        }
        self.regions.retain(|r| r.rect.top < f.rows && r.rect.left < f.cols);
        for r in &mut self.regions {
            r.rect.right = r.rect.right.min(f.cols - 1);
            r.rect.bottom = r.rect.bottom.min(f.rows - 1);
        }
        // Paint larger regions first. Hit testing walks this order backwards.
        self.regions
            .sort_by_key(|r| (std::cmp::Reverse(r.rect.area()), r.order));
        self.cut = Some(cut);
        Ok(())
    }

    pub fn wheel(&mut self, rec: &mut Recording, ph: &Playhead, row: u16, col: u16, delta: i32) -> Result<bool> {
        self.select(rec, ph)?;
        let Some(r) = self.regions.iter().rev().find(|r| r.rect.contains(row, col)) else {
            return Ok(false);
        };
        let prev = self.offset(r);
        let next = prev.saturating_add_signed(delta as isize).min(r.rows.len());
        let key = (self.mouse, r.origin);
        if next == 0 {
            return Ok(self.anchors.remove(&key).is_some());
        }
        if next == prev {
            return Ok(false);
        }
        let anchor = &r.rows[r.rows.len() - next];
        let first = (anchor.at, anchor.y);
        let frame = ph.bookmark()?;
        if let Some(old) = self.anchors.get_mut(&key) {
            if old.split(r, next, frame).is_some() {
                old.first = first;
                return Ok(true);
            }
        }
        let last = r.rows.last().ok_or(Error::Corrupt)?;
        self.anchors.insert(key, Anchor { first, last: (last.at, last.y), frame, rect: r.rect });
        Ok(true)
    }

    fn offset(&self, r: &Region) -> usize {
        let Some(anchor) = self.anchors.get(&(self.mouse, r.origin)) else {
            return 0;
        };
        // When reversing past the anchor, follow the frame until the
        // occurrence becomes available again. Never read a future row.
        r.rows
            .iter()
            .rev()
            .position(|row| (row.at, row.y) == anchor.first)
            .map_or(0, |i| i + 1)
    }

    pub fn overlay(&mut self, rec: &mut Recording, ph: &Playhead, out: &mut State) -> Result<()> {
        self.select(rec, ph)?;
        if !self.regions.iter().any(|r| self.offset(r) > 0) {
            return Ok(());
        }
        let base = out.clone();
        let screen = base.active_buffer();
        let mut reader = Playhead::default();
        let now = ph.bookmark()?;
        let mut cursor = base.cursor(screen)?;
        for region in &self.regions {
            let bounds = region.rect;
            let up = self.offset(region);
            if bounds.contains(cursor.row as u16, cursor.column as u16) {
                cursor.visible = up == 0 && base.cursor(screen)?.visible;
            }
            let pin = self.anchors.get(&(self.mouse, region.origin))
                .and_then(|a| a.split(region, up, now).map(|n| (a.frame, n)));
            let tail = pin.map_or(up, |(_, n)| n);
            for y in bounds.top..=bounds.bottom {
                let rel = usize::from(y - bounds.top);
                let row = (rel < tail).then(|| &region.rows[region.rows.len() - up + rel]);
                let src = if let Some(row) = row {
                    Some((reader.seek_move(rec, row.at.0, row.at.1 as usize)?, row.y, row.left, row.right))
                } else if let Some((frame, _)) = pin {
                    if rel == tail { reader.restore(rec, frame)?; }
                    Some((reader.frame().ok_or(Error::NotFound)?, y - tail as u16, bounds.left, bounds.right))
                } else { None };
                for x in bounds.left..=bounds.right {
                    let col = u32::from(x);
                    let cell = if let Some((frame, sy, left, right)) = src {
                        let sx = left.saturating_add(x - bounds.left);
                        if sx > right || sx >= frame.cols || sy >= frame.rows {
                            Cell::empty()
                        } else {
                            let s = &frame.screens[screen as usize];
                            let i = frame.index(sy, sx);
                            let prev = (sx > left).then(|| s.cell(i - 1));
                            super::scrollback::state_cell(rec, &s.cell(i), prev.as_ref())?
                        }
                    } else {
                        base.cell(screen, u32::from(y) - up as u32, col)?
                    };
                    out.set_cell(screen, u32::from(y), col, &cell)?;
                }
                if bounds.left == 0 && u32::from(bounds.right) + 1 == out.dims().0 {
                    let meta = if row.is_some_and(|r| r.wrapped) {
                        RowMeta {
                            ending: ROW_SOFT_WRAP,
                            used_columns: out.dims().0,
                            ..RowMeta::default()
                        }
                    } else if row.is_some() {
                        RowMeta {
                            ending: crate::cell::ROW_SPATIAL,
                            ..RowMeta::default()
                        }
                    } else {
                        base.row_meta(screen, u32::from(y) - tail as u32)?
                    };
                    out.set_row_meta(screen, u32::from(y), &meta)?;
                }
            }
        }
        out.set_cursor(screen, &cursor)?;
        rec.prepare_chunk(ph.position()?.0)?;
        Ok(())
    }
}

/// Optional region identity from the host. Zero identifies a region by
/// its bounds. A stable nonzero id lets a region move or change size.
#[repr(C)]
pub struct RegionChange {
    pub id: u16,
    pub top: u16,
    pub bottom: u16,
    pub left: u16,
    pub right: u16,
    pub rows_up: i32,
    pub action: u8,
}

impl super::recorder::Recorder {
    /// Record the displacement before the host reports replacement cells.
    /// Reapply the previous title so consecutive identical moves stay distinct.
    pub fn region(&mut self, now: u64, change: &RegionChange) -> Result<()> {
        let c = change;
        if c.action > 3
            || c.top > c.bottom
            || c.left > c.right
            || (c.action == 0 && (c.bottom >= self.frame().rows || c.right >= self.frame().cols))
            || c.rows_up.unsigned_abs() > 1 + u32::from(c.bottom - c.top)
        {
            return Err(Error::InvalidArg);
        }
        let mut mark = Vec::from(&b"\0BM6R"[..]);
        mark.push(c.action);
        for n in [c.id, c.top, c.bottom, c.left, c.right] {
            mark.extend(n.to_le_bytes());
        }
        mark.extend(c.rows_up.to_le_bytes());
        self.marker(now, &mark)
    }

    pub(crate) fn marker(&mut self, now: u64, mark: &[u8]) -> Result<()> {
        let old = self.frame().extra.clone();
        let single = !self.changing();
        if single {
            self.begin_change();
        }
        self.extra(now, mark)?;
        self.extra(now, &old)?;
        if single {
            self.try_end_change()?;
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) mod search;
