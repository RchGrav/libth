//! A projection is a list of slices of physical rows. The cells and their
//! glyphs stay in the recording, including when several wraps collapse.
use super::{metadata, wrapped, Frame, Playhead, Recording, Row};
use crate::cell::{Cell, Cursor, RowMeta, ROW_SOFT_WRAP, ROW_SPATIAL};
use crate::rec::scrollback::state_cell;
use crate::{state::State, Error, Result};

struct Part {
    src: usize,
    start: u16,
    len: u16,
    row: usize,
    col: u16,
    continues: bool,
    wrapped: bool,
}

#[derive(Default)]
pub(crate) struct Layout {
    parts: Vec<Part>,
    height: u32,
    width: u32,
    pub(super) limit: usize,
    cursor: (usize, u16),
    direct: bool,
    history_rows: usize,
    hidden: usize,
    reflow: bool,
    // Only reuse rows within this cut and geometry, even when the caller
    // renders each wheel step into a different output buffer.
    previous: Option<(usize, State)>,
    reader: Playhead,
}

fn wide(cell: [u32; 6]) -> bool {
    cell[0] != 0 && cell[3] >> 12 & 3 == 2
}

fn source<'a>(
    rows: &[Row],
    idx: usize,
    reader: &'a mut Playhead,
    rec: &mut Recording,
    live: &'a Playhead,
) -> Result<(&'a Frame, u16, bool)> {
    if let Some(&r) = rows.get(idx) {
        Ok((r.seek(reader, rec)?, r.y, r.wrapped))
    } else {
        let f = live.frame().ok_or(Error::NotFound)?;
        let y = (idx - rows.len()) as u16;
        if rec.shown() != Some(live.position()?.0) {
            rec.prepare_chunk(live.position()?.0)?;
        }
        Ok((f, y, wrapped(metadata(f).1, y)))
    }
}

impl Layout {
    pub(super) fn build(
        &mut self,
        rows: &[Row],
        rec: &mut Recording,
        live: &Playhead,
        height: u32,
        width: u32,
        resized: bool,
    ) -> Result<()> {
        if width == 0 || width > u16::MAX.into() || height == 0 {
            return Err(Error::InvalidArg);
        }
        self.height = height;
        self.width = width;
        self.parts.clear();
        self.previous = None;
        self.reader = Playhead::default();
        self.history_rows = rows.len();
        let f = live.frame().ok_or(Error::NotFound)?;
        self.reflow = metadata(f).0;
        let _ = resized;
        let same_cols = width == u32::from(f.cols)
            && rows.iter().all(|r| u32::from(r.cols) == width && r.end.is_none());
        self.direct = !self.reflow || same_cols;
        self.cursor = (
            rows.len() + usize::from(f.cursor.0),
            f.cursor.1.min(f.cols - 1),
        );
        self.limit = 0;
        if !self.reflow {
            return Ok(());
        }
        if self.direct {
            // The playback controls can cost a row. Discard empty space
            // below the cursor before hiding any actual output. Rows that
            // left the terminal are still reachable at their exact offsets.
            let mut end = f.rows;
            while u32::from(end) > height && end > f.cursor.0 + 1 {
                let y = end - 1;
                if wrapped(metadata(f).1, y)
                    || (0..f.cols).any(|x| {
                        let c = f.screens[0].cell(f.index(y, x));
                        c[0] != 0 || c[2] != 0
                    })
                {
                    break;
                }
                end -= 1;
            }
            self.limit = rows.len()
                + usize::from(end)
                    .saturating_sub(height as usize)
                    .min(usize::from(f.cursor.0));
            return Ok(());
        }
        let mut reader = Playhead::default();
        let (mut row, mut col) = (0usize, 0u16);
        let mut end = 0;
        let w = width as u16;
        for src in 0..rows.len() + usize::from(f.rows) {
            if let Some(&r) = rows.get(src) {
                if !r.wrapped && r.end.is_none() && col == 0 && u32::from(r.cols) <= width {
                    self.parts.push(Part {
                        src,
                        start: 0,
                        len: r.cols,
                        row,
                        col: 0,
                        continues: false,
                        wrapped: false,
                    });
                    end = row + 1;
                    row += 1;
                    col = 0;
                    continue;
                }
            }
            let (s, y, wrap) = source(rows, src, &mut reader, rec, live)?;
            if y >= s.rows {
                return Err(Error::Corrupt);
            }
            let plane = &s.screens[s.active as usize];
            let cell = |x| plane.cell(s.index(y, x));
            let mut len = rows.get(src).and_then(|r| r.end).unwrap_or(s.cols);
            if !wrap {
                while len > 0 && cell(len - 1)[0] == 0 && cell(len - 1)[2] == 0 {
                    if len >= 2 && wide(cell(len - 2)) {
                        break;
                    }
                    len -= 1;
                }
            }
            let cursor = src == rows.len() + usize::from(f.cursor.0);
            let meaningful = src < rows.len() || len > 0 || cursor;
            if cursor && f.cursor_flags & 1 != 0 {
                len = len.max(f.cursor.1.saturating_add(1).min(f.cols));
            }
            let mut start = 0;
            loop {
                if col == w || (w > 1 && col + 1 == w && start < len && wide(cell(start))) {
                    if let Some(p) = self.parts.last_mut() {
                        p.continues = true;
                    }
                    row += 1;
                    col = 0;
                }
                let mut take = (len - start).min(w - col);
                if take > 1 && take < len - start && wide(cell(start + take - 1)) {
                    take -= 1;
                }
                if cursor && start <= f.cursor.1 {
                    self.cursor = (row, col.saturating_add(f.cursor.1 - start).min(w - 1));
                }
                self.parts.push(Part {
                    src,
                    start,
                    len: take,
                    row,
                    col,
                    continues: false,
                    wrapped: wrap,
                });
                col += take;
                start += take;
                if start == len {
                    break;
                }
            }
            if meaningful {
                end = row + 1;
            }
            if !wrap {
                row += 1;
                col = 0;
            }
        }
        self.hidden = end.saturating_sub(height as usize).min(self.cursor.0);
        self.limit = self.hidden;
        if width == u32::from(f.cols) {
            if let Some(first) = self.parts.iter().find(|p| p.src == rows.len()) {
                self.limit = self.limit.max(first.row);
            }
        }
        Ok(())
    }

    // Reflow can clip a fraction of a physical row. Keep a reference to
    // that exact prefix. A subsequent widening can restore it to the grid.
    pub(super) fn clipped(&self, source: &[Row], e: &super::ScrollRef) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut parts = self.parts.iter().peekable();
        while let Some(first) = parts.next() {
            if first.row >= self.hidden {
                break;
            }
            let mut last = first;
            while let Some(p) = parts.next_if(|p| p.src == first.src && p.row < self.hidden) {
                last = p;
            }
            let mut r = source.get(first.src).copied().unwrap_or_else(|| Row {
                time: e.time_ns,
                op: e.move_index,
                y: (first.src - source.len()) as u16,
                cols: e.cols,
                wrapped: last.wrapped,
                end: None,
            });
            if parts.peek().is_some_and(|p| p.src == first.src) {
                r.end = Some(last.start + last.len);
                r.wrapped = true;
            }
            rows.push(r);
        }
        rows
    }

    pub(super) fn offset(&self, up: usize) -> usize {
        if self.direct || up == 0 {
            return up;
        }
        let target = self.history_rows.saturating_sub(up);
        let top = self.parts.partition_point(|p| p.src < target);
        self.limit.saturating_sub(self.parts[top].row)
    }

    pub(super) fn render(
        &mut self,
        rows: &[Row],
        rec: &mut Recording,
        live: &Playhead,
        up: usize,
        out: &mut State,
    ) -> Result<()> {
        let f = live.frame().ok_or(Error::NotFound)?;
        let screen = f.active;
        if out.dims() != (self.width, self.height) {
            out.resize(self.width, self.height)?;
        }
        out.set_active_buffer(screen)?;
        let meta = RowMeta {
            ending: ROW_SPATIAL,
            ..Default::default()
        };
        let blank = Cell::empty();
        let top = self.limit.saturating_sub(up);
        let end = top + self.height as usize;
        let previous = self.previous.take();
        let overlap = previous.as_ref().map_or(0..0, |(start, _)| {
            *start..*start + self.height as usize
        });
        for y in 0..self.height {
            let row = top + y as usize;
            out.set_row_meta(screen, y, &meta)?;
            if let Some((start, view)) = previous.as_ref().filter(|_| overlap.contains(&row)) {
                let src = (row - start) as u32;
                for x in 0..self.width {
                    out.set_cell(screen, y, x, view.cell_ref(screen, src, x)?)?;
                }
                out.set_row_meta(screen, y, &view.row_meta(screen, src)?)?;
            } else {
                for x in 0..self.width {
                    out.set_cell(screen, y, x, &blank)?;
                }
            }
        }
        // Adjacent wheel steps usually land in the same slice. Retain the
        // decoder so stepping back only undoes the intervening operations.
        let reader = &mut self.reader;
        let mut draw = |p: &Part| -> Result<()> {
            if overlap.contains(&p.row) {
                return Ok(());
            }
            let (src, y, wrap) = source(rows, p.src, reader, rec, live)?;
            if y >= src.rows {
                return Err(Error::Corrupt);
            }
            let dest = (p.row - top) as u32;
            let plane = &src.screens[src.active as usize];
            for x in 0..p.len.min(src.cols.saturating_sub(p.start)) {
                let i = src.index(y, p.start + x);
                let c = plane.cell(i);
                let before = (x > 0).then(|| plane.cell(i - 1));
                let mut value = state_cell(rec, &c, before.as_ref())?;
                if self.width == 1 && value.width == 2 {
                    value.width = 1;
                }
                out.set_cell(screen, dest, u32::from(p.col + x), &value)?;
            }
            if p.continues || (self.direct && self.reflow && wrap) {
                out.set_row_meta(
                    screen,
                    dest,
                    &RowMeta {
                        ending: ROW_SOFT_WRAP,
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        };
        if self.direct {
            for row in top..end.min(rows.len() + usize::from(f.rows)) {
                draw(&Part {
                    src: row,
                    start: 0,
                    len: self.width as u16,
                    row,
                    col: 0,
                    continues: false,
                    wrapped: false,
                })?;
            }
        } else {
            let start = self.parts.partition_point(|p| p.row < top);
            for p in self.parts[start..].iter().take_while(|p| p.row < end) {
                draw(p)?;
            }
        }
        let (row, col) = self.cursor;
        out.set_cursor(
            screen,
            &Cursor {
                row: row.saturating_sub(top).min(self.height as usize - 1) as u32,
                column: u32::from(col).min(self.width - 1),
                visible: up == 0 && row >= top && row < end && f.cursor_flags & 1 != 0,
                shape: f.cursor_flags >> 2 & 3,
                blink: f.cursor_flags & 2 != 0,
                wrap_pending: false,
            },
        )?;
        out.set_title(metadata(f).2)?;
        if rec.shown() != Some(live.position()?.0) {
            rec.prepare_chunk(live.position()?.0)?;
        }
        if up > 0 {
            self.previous = Some((top, out.clone()));
        }
        Ok(())
    }
}
