//! Link the visible primary rows to their unwrapped history lines.
//! The mapping expires as rows leave the screen. History does not.
use super::compose::rows_to_line_record;
use super::recorder::PinotRecorder;
use super::vt::{Performer, PinotVt};
use super::vt_repaint::{Repaint, REPAINTED};

impl PinotVt {
    // Only the VT emulator uses screen coordinates. Inline capture stores
    // a distance from the text tail. Translate it to a slice at copy time.
    pub(super) fn band(&self) -> Option<(u16, u16)> {
        let depth = self.band_rows?;
        let used = if self.pinned_bottom { self.primary.rows }
            else { (self.max_touched_row.max(self.cursor_row) + 1).min(self.primary.rows) };
        let height = depth.min(used);
        Some((used - height, height))
    }

    // Keep only cells already in the terminal. The application fills new
    // space through PTY output. Recorded lines never feed the emulator.
    pub(super) fn resize_inline(&mut self, rec: &mut PinotRecorder, rows: u16, cols: u16) -> bool {
        use super::layers::Screen;
        if self.active != 0 || self.pinned_bottom { return false; }
        let Some((start, height)) = self.band() else { return false };
        self.sync_active_glyphs(&mut rec.glyphs);
        self.publish_prefix(rec, start);
        let mut screen = Screen::empty(rows, cols);
        let mut ids = vec![None; usize::from(rows)];
        let used = start + height;
        let from = used.saturating_sub(rows);
        let keep = used - from;
        let first = start.saturating_sub(from);
        screen.retain_band(first,keep);
        screen.copy_rows_window(&self.primary,from+first,first,keep-first);
        self.row_bytes.copy_within(from as usize..used as usize,0);
        for r in 0..keep {
            screen.wraps[r as usize] = self.primary.wraps[(from + r) as usize];
            ids[r as usize] = self.row_lines[(from + r) as usize];
        }
        self.cursor_row = self.cursor_row.saturating_sub(from).min(keep - 1);
        self.cursor_col = self.cursor_col.min(cols - 1);
        self.max_touched_row = keep - 1;
        self.wrap_next &= self.primary.cols == cols;
        if self.primary.cols != cols {
            self.tab_stops = super::vt_csi::default_tab_stops(cols);
            self.last_printed = None;
        }
        self.row_lines = ids;
        self.primary = screen;
        self.row_bytes.resize(usize::from(rows),0);
        self.alt = Screen::empty(rows, cols);
        self.scroll_top = 0;
        self.scroll_bot = rows - 1;
        if self.lr.is_some() { self.lr = Some((0,cols)); }
        self.flush_spatial_sync(rec);
        self.repaint = Repaint::Resized(height);
        true
    }

    // Publish only when a write, a scroll or a moving boundary touched the prefix.
    pub(super) fn publish_prefix(&mut self, rec: &mut PinotRecorder, top: u16) {
        if !self.prefix_dirty { return; }
        self.prefix_dirty = false;
        let edited = std::mem::take(&mut self.prefix_edited);
        let stop = usize::from(top);
        if let Some(id) = self.row_lines[stop..].iter().flatten().copied().find(|id| *id != REPAINTED) {
            if id>=rec.committed_logical_len && rec.logical.lines[id as usize..].iter().all(|l|!l.truncated){
                rec.logical.lines.truncate(id as usize);
            }else{rec.logical_truncate(id);}
            for slot in &mut self.row_lines {
                if slot.is_some_and(|n| n != REPAINTED && n >= id) { *slot = None; }
            }
        }
        if stop == 0 { return; }
        let mut start = 0;
        while start < stop {
            let mut end = start;
            while end + 1 < stop && self.primary.wraps[end] { end += 1; }
            // A previously published row can start mid-line after scrolling.
            // Never replace its complete text with just the part still visible.
            if self.row_lines[start] == Some(REPAINTED) || (!edited || !self.primary.contains(start as u16)) && self.row_lines[start].is_some() && self.row_lines[start] == self.row_lines[end] {
                start = end + 1;
                continue;
            }
            let line = rows_to_line_record(&self.primary, &rec.glyphs, start as u16, end as u16, true);
            let id = if let Some(id) = self.row_lines[start] {
                let old = &rec.logical.lines[id as usize];
                if old.text != line.text || old.spans != line.spans || !old.hard_newline {
                    rec.logical_patch(id, line);
                }
                id
            } else {
                rec.logical_append(line)
            };
            self.row_lines[start..=end].fill(Some(id));
            start = end + 1;
        }
    }
}

impl Performer<'_> {
    // Use the furthest upward address in this update, independent of how
    // the PTY divides it into reads. A later return to the input is not a
    // signal that the rows painted above it have become transcript.
    pub(super) fn address_above_tail(&mut self) {
        if self.vt.active != 0 || self.vt.pinned_bottom { return; }
        if self.vt.cursor_row == 0 && self.vt.sync_held() {
            let was_prelude = matches!(self.vt.repaint, Repaint::Ed3Prelude { .. });
            self.vt.repaint.follow();
            if was_prelude || (self.vt.repaint.drawing() && self.vt.walk_lines.is_none()) {
                self.vt.walk_lines = Some(Vec::new());
            }
            if was_prelude {
                self.vt.max_touched_row = 0;
                return;
            }
        }
        let reach = self.vt.max_touched_row.saturating_sub(self.vt.cursor_row) + 1;
        self.vt.redraw_reach = self.vt.redraw_reach.max(Some(reach));
        if !self.vt.repaint.drawing(){ self.enter_inline_spatial(self.vt.redraw_reach.unwrap_or(reach).max(self.vt.band_rows.unwrap_or(0))); }
    }

    pub(super) fn enter_inline_spatial(&mut self, depth: u16) {
        if self.vt.active != 0 || self.vt.pinned_bottom { return; }
        let end=(self.vt.max_touched_row.max(self.vt.cursor_row)+1).min(self.rows());
        self.materialize_text(end.saturating_sub(depth),end);
        if self.vt.band_rows != Some(depth) {
            self.vt.prefix_dirty = true;
            // Addressing a previously appended tail can change its contents
            // before it graduates in this very same PTY read.
            self.vt.prefix_edited |= self.vt.tail_line_id.is_some();
            self.vt.band_rows = Some(depth);
        }
        self.vt.tail_line_id = None;
        self.vt.tail_byte_col = 0;
    }

    pub(super) fn enter_spatial_preserving_logical(&mut self) {
        if self.vt.active != 0 || self.vt.pinned_bottom { return; }
        self.vt.redraw_reach = None;
        if !self.vt.repaint.drawing() && self.rec.spatial_curr.h_spatial == 0
            && self.vt.row_lines.iter().any(Option::is_some) && self.vt.cleared_lines.is_none() {
            // Keep the original line identities until the clear resolves.
            let empty=vec![None; self.vt.row_lines.len()];
            self.vt.cleared_lines=Some(std::mem::replace(&mut self.vt.row_lines,empty));
        } else if self.vt.band_rows.is_some() && !self.vt.repaint.drawing() {
            self.vt.prefix_dirty = true;
            self.vt.prefix_edited = true;
        } else {
            self.vt.row_lines.fill(None);
        }
        self.vt.max_touched_row = 0;
        self.enter_inline_spatial(1);
    }

    pub(super) fn shift_history(&mut self, top: u16, bot: u16, k: i32) {
        if self.vt.active != 0 { return; }
        if self.vt.walk_lines.is_some() {
            if k > 0 && top == 0 {
                let count = (k.unsigned_abs() as u16).min(bot - top + 1);
                let mut r = 0u16;
                while r < count {
                    let mut end = r;
                    while end + 1 < count && self.vt.primary.wraps[end as usize] { end += 1; }
                    let lr = rows_to_line_record(&self.vt.primary, &self.rec.glyphs, r, end, true);
                    if let Some(walk) = self.vt.walk_lines.as_mut() {
                        walk.push(lr);
                    }
                    r = end + 1;
                }
            }
            return;
        }
        if self.vt.repaint.drawing() { return; }
        self.vt.withdraw_console_clear(self.rec);
        let count = (k.unsigned_abs() as u16).min(bot - top + 1);
        if let Some((split, _)) = self.vt.band() {
            if k > 0 && top == 0 {
                // Only a previously unpublished row leaving the emulator
                // needs immediate graduation. The rest may still be part
                // of the widget when the next relative jump arrives.
                if self.vt.row_lines[..count.min(split) as usize].iter().any(Option::is_none) {
                    self.vt.publish_prefix(self.rec, split);
                }
                let mut r = split;
                while r < count {
                    let mut end = r;
                    while end + 1 < count && self.vt.primary.wraps[end as usize] { end += 1; }
                    let lr = rows_to_line_record(&self.vt.primary, &self.rec.glyphs, r, end, true);
                    self.rec.logical_append(lr);
                    r = end + 1;
                }
            }
            if split > top {
                self.vt.prefix_dirty = true;

            }
        }
        if top != 0 {
            // A partial region edit leaves both adjacent runs in place.
            // Patch those line IDs rather than appending inserted rows
            // beyond the untouched rows below the scroll region.
            self.vt.prefix_edited = true;
            self.vt.prefix_dirty = true;
            return;
        }
        let ids = &mut self.vt.row_lines[usize::from(top)..=usize::from(bot)];
        let n = usize::from(count);
        let len = ids.len();
        let offsets=&mut self.vt.row_bytes[usize::from(top)..=usize::from(bot)];
        if k > 0 {
            offsets.copy_within(n..,0); offsets[len-n..].fill(0);
            ids.copy_within(n.., 0);
            ids[len-n..].fill(None);
        } else {
            offsets.copy_within(..len-n,n);offsets[..n].fill(0);
            ids.copy_within(..len-n, n);
            ids[..n].fill(None);
        }
    }
}
