//! One history for the terminal. A fixed screen has no wheel history.
//! Keep references to displaced rows. Resolve cell data only for the view.
use super::{
    file::Recording,
    frame::Frame,
    playhead::{Bookmark, Playhead},
    scroll_index::ScrollRef,
};
use crate::{state::State, Error, Result};

mod layout;
mod marker;
mod page;
#[cfg(unix)]
pub(crate) mod search;

const BYTE: u32 = 1 << 31;
type Cut = (u64, u64, usize, usize);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Row {
    time: u64,
    op: u32,
    y: u16,
    wrapped: bool,
    end: Option<u16>,
}

impl Row {
    fn seek<'a>(self, reader: &'a mut Playhead, rec: &mut Recording) -> Result<&'a Frame> {
        reader.seek_move(rec, self.time, self.op as usize)
    }
}

fn visible(e: &ScrollRef, (_, beat, ordinal, byte): Cut) -> bool {
    if e.time_ns != beat {
        return e.time_ns < beat;
    }
    if e.move_index & BYTE != 0 {
        ((e.move_index & !BYTE) as usize) < byte
    } else {
        (e.move_index as usize) < ordinal
    }
}

pub(crate) fn metadata(frame: &Frame) -> (bool, &[u8], &[u8]) {
    let Some((&flags, mut title)) = frame
        .extra
        .strip_prefix(b"\0BM6T")
        .and_then(|b| b.split_first())
    else {
        return (frame.active == 0, &[], &frame.extra);
    };
    let terminal = frame.active == 0 && (flags & 64 != 0 || (!frame.mouse_reporting() && flags & 32 != 0));
    let mut wraps = &[][..];
    if flags & 0x80 != 0 {
        let Some((&[a, b], rest)) = title.split_first_chunk() else {
            return (terminal, &[], &[]);
        };
        let Some((bits, text)) = rest.split_at_checked(usize::from(u16::from_le_bytes([a, b])))
        else {
            return (terminal, &[], &[]);
        };
        wraps = bits;
        title = text;
    }
    (terminal, wraps, title)
}

pub(crate) fn wrapped(bits: &[u8], row: u16) -> bool {
    bits.get(usize::from(row / 8))
        .is_some_and(|v| v & (1 << (row % 8)) != 0)
}

#[derive(Clone, Copy)]
struct Anchor {
    first: Row,
    last: Row,
    frame: Bookmark,
    size: (u16, u16),
}

#[derive(Default)]
pub struct History {
    rows: Vec<Row>,
    events: Vec<ScrollRef>,
    loaded: usize,
    count: Option<usize>,
    anchor: Option<Anchor>,
    terminal: bool,
    resized: bool,
    prefix: Option<usize>,
    skip: u16,
    layout: layout::Layout,
    layout_key: Option<(Cut, u32, u32)>,
    projected: Option<(usize, usize)>,
}

impl History {
    pub fn refresh(&mut self) {
        self.loaded = 0;
        self.events.clear();
        self.count = None;
        self.layout_key = None;
        self.layout = Default::default();
    }

    pub fn select(&mut self, rec: &mut Recording, ph: &Playhead) -> Result<()> {
        let cut = ph.position()?;
        let f = ph.frame().ok_or(Error::NotFound)?;
        self.terminal = metadata(f).0;
        if !self.terminal {
            self.projected = None;
            self.rows.clear();
            self.count = None;
            self.layout_key = None;
            self.layout = Default::default();
            return Ok(());
        }
        let starts = rec.starts();
        for &start in starts.iter().skip(self.loaded).take_while(|&&s| s <= cut.0) {
            rec.prepare_chunk(start)?;
            self.events
                .extend_from_slice(rec.chunk(start).ok_or(Error::Corrupt)?.scrolls());
            self.loaded += 1;
        }
        if rec.shown() != Some(cut.0) {
            rec.prepare_chunk(cut.0)?;
        }
        let count = self.events.partition_point(|e| visible(e, cut));
        if self.count == Some(count) {
            return Ok(());
        }
        let events = &self.events[..count];
        let mut first = self.count.filter(|&n| n < count).unwrap_or_default();
        if first == 0 {
            self.rows.clear();
            self.prefix = None;
            self.resized = false;
            self.skip = 0;
        }
        if let Some(i) = events[first..]
            .iter()
            .rposition(|e| e.screen == 0 && e.k == 0 && e.bottom == u16::MAX)
        {
            first += i + 1;
            self.rows.clear();
            self.prefix = None;
            self.resized = false;
            self.skip = events[first - 1].top;
        }
        self.layout_key = None;
        self.layout = Default::default();
        for e in &events[first..] {
            if e.k == 0 && e.bottom == 65534 && e.screen == 0 {
                self.resized = true;
                let start = *self.prefix.get_or_insert(self.rows.len());
                let mut prior = Playhead::default();
                let f = prior.seek_move(rec, e.time_ns, e.move_index as usize)?;
                if metadata(f).0 {
                    let mut layout = layout::Layout::default();
                    layout.build(
                        &self.rows[start..],
                        rec,
                        &prior,
                        u32::from(e.top),
                        e.wrap_bits as u32,
                        true,
                    )?;
                    let clipped = layout.clipped(&self.rows[start..], e);
                    self.rows.truncate(start);
                    self.rows.extend_from_slice(&clipped);
                }
            }
            // Only rows leaving the top edge join terminal history. A change
            // within the grid is visible in playback but creates no history.
            if e.screen != 0 || e.top != 0 || e.k <= 0 {
                continue;
            }
            if e.k as u32 > u32::from(e.bottom) + 1 {
                return Err(Error::Corrupt);
            }
            for y in 0..e.k as u16 {
                if self.skip > 0 {
                    self.skip -= 1;
                    continue;
                }
                self.rows.push(Row {
                    time: e.time_ns,
                    op: e.move_index,
                    y,
                    end: None,
                    wrapped: y < 64 && e.wrap_bits & (1 << y) != 0,
                });
            }
        }
        if rec.shown() != Some(cut.0) {
            rec.prepare_chunk(cut.0)?;
        }
        self.count = Some(count);
        Ok(())
    }

    pub fn terminal(&self) -> bool {
        self.terminal
    }

    fn offset(&self) -> usize {
        self.anchor
            .and_then(|a| self.rows.iter().rev().position(|r| *r == a.first))
            .map_or(0, |i| i + 1)
    }

    pub fn active(&self) -> bool {
        self.offset() > 0
    }

    pub fn scrollbar(&self) -> (usize, usize) {
        self.projected
            .unwrap_or_else(|| (self.rows.len(), self.offset()))
    }

    pub fn wheel(
        &mut self,
        rec: &mut Recording,
        ph: &Playhead,
        _row: u16,
        _col: u16,
        delta: i32,
    ) -> Result<bool> {
        self.select(rec, ph)?;
        if let Some((limit, up)) = self.projected.as_mut() {
            let prev = *up;
            *up = up.saturating_add_signed(delta as isize).min(*limit);
            return Ok(*up != prev);
        }
        let prev = self.offset();
        let next = prev
            .saturating_add_signed(delta as isize)
            .min(self.rows.len());
        if prev == next {
            return Ok(false);
        }
        if next == 0 {
            self.anchor = None;
            return Ok(true);
        }
        let f = ph.frame().ok_or(Error::NotFound)?;
        let first = self.rows[self.rows.len() - next];
        let frame = ph.bookmark()?;
        let size = (f.rows, f.cols);
        if let Some(old) = &mut self.anchor {
            if frame >= old.frame
                && size == old.size
                && self.rows[self.rows.len() - next..].contains(&old.last)
            {
                old.first = first;
                return Ok(true);
            }
        }
        self.anchor = Some(Anchor {
            first,
            last: *self.rows.last().ok_or(Error::Corrupt)?,
            frame,
            size,
        });
        Ok(true)
    }

    pub fn overlay(&mut self, rec: &mut Recording, ph: &Playhead, out: &mut State) -> Result<()> {
        self.select(rec, ph)?;
        if !self.active() {
            return Ok(());
        }
        let f = ph.frame().ok_or(Error::NotFound)?;
        let (cols, rows) = out.dims();
        let mut held = Playhead::default();
        let mut up = self.offset();
        let mut len = self.rows.len();
        let mut source = ph;
        if let Some(a) = self.anchor {
            if a.frame <= ph.bookmark()? && a.size == (f.rows, f.cols) {
                if let Some(i) = self.rows[len - up..].iter().position(|r| *r == a.last) {
                    held.restore(rec, a.frame)?;
                    source = &held;
                    len = len - up + i + 1;
                    up = i + 1;
                }
            }
        }
        let mut view = layout::Layout::default();
        view.build(&self.rows[..len], rec, source, rows, cols, self.resized)?;
        view.render(&self.rows[..len], rec, source, view.offset(up), out)?;
        rec.prepare_chunk(ph.position()?.0)?;
        Ok(())
    }
}

impl History {
    pub(crate) fn size(
        &mut self,
        rec: &mut Recording,
        ph: &Playhead,
        rows: u32,
        cols: u32,
    ) -> Result<u64> {
        let key = (ph.position()?, rows, cols);
        if self.layout_key != Some(key) {
            self.layout_key = None;
            self.layout
                .build(&self.rows, rec, ph, rows, cols, self.resized)?;
            self.layout_key = Some(key);
        }
        Ok(self.layout.limit as u64)
    }

    pub(crate) fn reset_view(&mut self) {
        self.projected = None;
    }

    pub(crate) fn project(
        &mut self,
        rec: &mut Recording,
        ph: &Playhead,
        rows: u32,
        cols: u32,
        out: &mut State,
    ) -> Result<()> {
        self.select(rec, ph)?;
        let max = self.size(rec, ph, rows, cols)? as usize;
        let up = match self.projected {
            Some((_, 0)) => 0,
            Some((old, up)) => max.saturating_sub(old.saturating_sub(up)),
            None => self.layout.offset(self.offset()),
        };
        self.projected = Some((max, up));
        self.anchor = None;
        self.layout.render(&self.rows, rec, ph, up, out)
    }

    pub(crate) fn draw(
        &mut self,
        rec: &mut Recording,
        ph: &Playhead,
        rows: u32,
        cols: u32,
        up: u64,
        out: &mut State,
    ) -> Result<()> {
        self.size(rec, ph, rows, cols)?;
        self.layout.render(&self.rows, rec, ph, up as usize, out)
    }
}
