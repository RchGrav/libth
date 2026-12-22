//! The primary screen can refer to a grapheme in an existing unwrapped
//! UTF-8 line. Resolve these references only when entering spatial mode.
//! They never appear in a recorded cell or a dictionary update.
use super::vt::Performer;

impl Performer<'_> {
    pub(super) fn materialize_text(&mut self, top: u16, end: u16) {
        let grid = &mut self.vt.primary;
        if top < grid.origin || end > grid.end() {
            self.vt.synced = None;
        }
        let old = grid.origin..grid.end();
        grid.include(top, end);
        for row in top..end {
            if old.contains(&row) {
                continue;
            }
            let Some(id) = self.vt.row_lines[row as usize] else {
                continue;
            };
            let Some(line) = self.rec.logical.lines.get(id as usize) else {
                continue;
            };
            let start = self.vt.row_bytes[row as usize];
            let Some(text) = line.text.get(start..) else {
                continue;
            };
            let wr = super::compose::WrappedRow {
                line_id: id,
                byte_start: start,
                byte_end: line.text.len(),
                text,
                spans: &line.spans,
            };
            super::compose::render_wrapped_row(grid, row, &wr, &mut self.rec.glyphs);
        }
    }
    pub(super) fn append_combining(&mut self, _r: u16, end: u16, ch: char) {
        let Some(id) = self.vt.tail_line_id else {
            return;
        };
        let line = &mut self.rec.logical.lines[id as usize];
        if end == 0 || self.vt.tail_byte_col != line.text.len() {
            return;
        }
        line.push_styled(ch.encode_utf8(&mut [0; 4]), self.vt.pen.as_style());
        self.vt.tail_byte_col += ch.len_utf8();
    }
    pub(super) fn begin_overwrite(&mut self) {
        self.materialize_text(self.vt.cursor_row, self.vt.cursor_row + 1);
        let row = self.vt.cursor_row as usize;
        if let Some(id) = self.vt.tail_line_id.take() {
            if id >= self.rec.committed_logical_len && id + 1 == self.rec.logical.lines.len() as u64
            {
                self.rec.logical.lines.pop();
            } else {
                // An already published open line leaves the logical viewport
                // at the seam. Its original bytes remain addressable.
                self.rec.logical_truncate(id);
            }
            for slot in &mut self.vt.row_lines {
                if *slot == Some(id) {
                    *slot = None
                }
            }
        }
        self.vt.row_lines[row] = None;
        self.vt.band_rows = Some(1);
        self.vt.tail_byte_col = 0;
        self.rec.overwrite_row = true;
        self.rec
            .resize_spatial(self.cols(), 1, self.rows(), 0, false);
        self.rec.sync_spatial_from(&self.vt.primary, row as u16, 1);
    }
    pub(super) fn graduate_overwrite(&mut self) {
        let row = self.vt.cursor_row;
        self.rec.sync_spatial_from(&self.vt.primary, row, 1);
        self.rec.capture_subbeat(super::subbeat::UNTIMED);
        let line =
            super::compose::rows_to_line_record(&self.vt.primary, &self.rec.glyphs, row, row, true);
        self.vt.row_lines[row as usize] = Some(self.rec.logical_append(line));
        self.rec
            .resize_spatial(self.cols(), 0, self.rows(), 0, false);
        self.vt.band_rows = None;
        self.vt.primary.retain_band(0, 0);
        self.vt.tail_line_id = None;
        self.vt.tail_byte_col = 0;
        self.rec.overwrite_row = false;
    }
}

impl super::vt::PinotVt {
    pub(super) fn sync_edits(
        &mut self,
        rec: &mut super::recorder::PinotRecorder,
        top: u16,
        height: u16,
    ) {
        let target = (self.active, top, height);
        let grid = &mut rec.spatial_curr.grid;
        let off = usize::from(top) * usize::from(grid.cols);
        let end = grid.cells();
        let range = if self.synced == Some(target) {
            self.edits.start.saturating_sub(off).min(end)
                ..self.edits.end.saturating_sub(off).min(end)
        } else {
            0..end
        };
        #[cfg(test)]
        {
            self.compared = range.len();
        }
        if !range.is_empty() {
            if let Some((a, b)) = grid.sync_band(self.active_screen(), top, height, range) {
                rec.mark_cells(a, b);
            }
        }
        rec.band_compared = true;
        self.synced = Some(target);
        self.edits.start = usize::MAX;
        self.edits.end = 0;
    }
    pub fn visible_text(&self, rec: &super::recorder::PinotRecorder) -> String {
        if self.active != 0 {
            return super::search_pinot::dump_screen_text(&self.alt, &rec.glyphs);
        }
        let mut out = String::new();
        for row in 0..self.primary.rows {
            if self.primary.contains(row) {
                let l =
                    super::compose::rows_to_line_record(&self.primary, &rec.glyphs, row, row, true);
                out.push_str(&l.text);
            } else if let Some(l) =
                self.row_lines[row as usize].and_then(|id| rec.logical.lines.get(id as usize))
            {
                let a = self.row_bytes[row as usize];
                let b = if self.primary.wraps[row as usize] {
                    self.row_bytes
                        .get(row as usize + 1)
                        .copied()
                        .unwrap_or(l.text.len())
                } else {
                    l.text.len()
                };
                out.push_str(l.text.get(a..b).unwrap_or(""));
            }
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::{recorder::PinotRecorder, vt::PinotVt, Codec};
    #[test]
    fn a_single_cell_edit_visits_one_cell_in_the_active_grid() {
        let mut v = PinotVt::new(40, 120);
        let mut r = PinotRecorder::new(40, 120, Codec::Stored);
        v.feed(&mut r, b"\x1b[?1049hA");
        r.commit_beat(0).unwrap();
        v.feed(&mut r, b"\x1b[21;44Hx");
        assert_eq!(v.compared, 1);
        r.commit_beat(1).unwrap();
        v.feed(&mut r, b"\x1b[21;44Hx");
        assert_eq!(v.compared, 0);
        assert!(r.commit_beat(2).is_none());
    }
}
