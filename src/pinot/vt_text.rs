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
        for (col, text) in self.rec.spinners.take_row_active(self.vt.active, row) {
            let gid = self.rec.glyphs.intern(&text);
            let mut cell = self.vt.primary.get_cell(row, col);
            cell[0] = gid;
            self.vt.primary.set_cell(row, col, cell);
        }
        self.rec.sync_spatial_from(&self.vt.primary, row, 1);
        self.rec.capture_burst_subbeat();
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
    pub(super) fn apply_spinner_sync(&mut self, rec: &mut super::recorder::PinotRecorder) {
        if rec.vt_cell_sync.is_empty() {
            return;
        }
        for (active, row, col, gid) in rec.vt_cell_sync.drain(..) {
            let scr = if active != 0 { &mut self.alt } else { &mut self.primary };
            if row < scr.rows && col < scr.cols && scr.contains(row) {
                let mut cell = scr.get_cell(row, col);
                cell[0] = gid;
                scr.set_cell(row, col, cell);
            }
        }
    }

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

    #[test]
    fn cbt_decst8c_cht_vpa_and_rep_preserve_inline_alignment() {
        let mut v = PinotVt::new(6, 125);
        let mut r = PinotRecorder::new(6, 125, Codec::Stored);
        let mut frame = Vec::new();
        frame.extend_from_slice(b"\x1b[?5W");
        frame.extend_from_slice(b"\x1b[?2026h");
        frame.extend_from_slice(b"  status line.........................................................................................\r\n");
        frame.extend_from_slice("─".repeat(125).as_bytes());
        frame.extend_from_slice(b"\r\n>\r\n");
        frame.extend_from_slice("─".repeat(125).as_bytes());
        frame.extend_from_slice(b"\r\nesc to cancel");
        frame.extend_from_slice(b"\x1b[84Gauto \x1b[2A\x1b[112G\x1b[?2026l");
        v.feed(&mut r, &frame);
        r.commit_beat(0).unwrap();
        // BubbleTea v2 backward tab from col 111 (8 stops -> col 48) updates row without wrapping onto footer.
        v.feed(&mut r, b"\x1b[?2026h\x1b[8Zhello\n\n\x1b[58C\x1b[?2026l");
        r.commit_beat(1).unwrap();
        let text = v.visible_text(&r);
        let rows: Vec<&str> = text.lines().collect();
        // Cursor was on row 4 (`esc to cancel`), `CSI 2 A` moved to row 2 (`>`), `CSI 112 G` -> col 111, `CSI 8 Z` -> col 48.
        assert!(rows[2].contains("hello"), "row2 missing CBT write: {rows:?}");
        assert!(rows[2].len() >= 53 && &rows[2][48..53] == "hello", "CBT landed wrong col: {:?}", rows[2]);
        assert!(rows[4].contains("esc to cancel"), "footer shifted: {rows:?}");
        assert!(rows[4].contains("auto"), "footer right overwritten: {rows:?}");
        // Verify CHT (CSI I), VPA (CSI d), and REP (CSI b) in alt screen.
        v.feed(&mut r, b"\x1b[?1049h\x1b[1;1H\x1b[2IA\x1b[3b\x1b[3dX");
        let alt = v.visible_text(&r);
        let arows: Vec<&str> = alt.lines().collect();
        assert_eq!(arows[0].get(16..20), Some("AAAA"), "CHT+REP mismatch: {:?}", arows[0]);
        assert_eq!(arows[2].get(20..21), Some("X"), "VPA mismatch: {:?}", arows[2]);
    }

    #[test]
    fn dch_and_ich_materialize_logical_row_before_shifting() {
        let mut v = PinotVt::new(6, 20);
        let mut r = PinotRecorder::new(6, 20, Codec::Stored);
        v.feed(&mut r, b"abcdef\r\n");
        r.commit_beat(0).unwrap();
        // Move up into the unmaterialized logical row and delete 2 chars with DCH (CSI 2 P).
        v.feed(&mut r, b"\x1b[A\x1b[1G\x1b[2P");
        r.commit_beat(1).unwrap();
        let rows: Vec<String> = v.visible_text(&r).lines().map(str::to_owned).collect();
        assert_eq!(rows[0], "cdef", "DCH lost unmaterialized text: {rows:?}");
        // Insert 2 blanks with ICH (CSI 2 @) at column 1.
        v.feed(&mut r, b"\x1b[1G\x1b[2@");
        r.commit_beat(2).unwrap();
        let rows2: Vec<String> = v.visible_text(&r).lines().map(str::to_owned).collect();
        assert_eq!(rows2[0], "  cdef", "ICH lost text: {rows2:?}");
    }
}
