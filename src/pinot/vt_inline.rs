//! Link the visible primary rows to their unwrapped history lines.
//! The mapping expires as rows leave the screen. History does not.
use super::color::attr;
use super::compose::rows_to_line_record;
use super::glyphs::GlyphTable;
use super::layers::{Screen, L_ATTR, L_GLYPH};
use super::recorder::PinotRecorder;
use super::vt::{Performer, PinotVt};
use super::vt_repaint::{Repaint, REPAINTED};

fn is_rule_char(c: char) -> bool {
    matches!(c, '─' | '━' | '═' | '-' | '_')
}

fn row_is_divider_logical(
    screen: &Screen,
    logical: &super::logical::LogicalArena,
    row_lines: &[Option<u64>],
    glyphs: &GlyphTable,
    row: u16,
) -> bool {
    if screen.contains(row) {
        return row_is_divider(screen, glyphs, row);
    }
    let min_rules = usize::from((screen.cols / 2).clamp(4, 16));
    row_lines
        .get(usize::from(row))
        .and_then(|&id| id)
        .filter(|&id| id != REPAINTED)
        .and_then(|id| logical.lines.get(id as usize))
        .is_some_and(|l| {
            !l.truncated
                && l.text.trim().chars().count() >= min_rules
                && super::logical_reflow_anchor::is_divider_line(&l.text)
        })
}

fn row_first_char(screen: &Screen, glyphs: &GlyphTable, row: u16) -> Option<char> {
    if row >= screen.rows {
        return None;
    }
    for col in 0..screen.cols {
        let id = screen.get_cell(row, col)[L_GLYPH];
        if id == 0 {
            continue;
        }
        let text = glyphs.resolve(id);
        if let Some(ch) = text.chars().find(|c| !c.is_whitespace()) {
            return Some(ch);
        }
    }
    None
}

fn row_first_char_logical(
    screen: &Screen,
    logical: &super::logical::LogicalArena,
    row_lines: &[Option<u64>],
    glyphs: &GlyphTable,
    row: u16,
) -> Option<char> {
    if screen.contains(row) {
        return row_first_char(screen, glyphs, row);
    }
    row_lines
        .get(usize::from(row))
        .and_then(|&id| id)
        .filter(|&id| id != REPAINTED)
        .and_then(|id| logical.lines.get(id as usize))
        .filter(|l| !l.truncated)
        .and_then(|l| l.text.chars().find(|c| !c.is_whitespace()))
}

fn row_starts_with_prompt_logical(
    screen: &Screen,
    logical: &super::logical::LogicalArena,
    row_lines: &[Option<u64>],
    glyphs: &GlyphTable,
    row: u16,
) -> bool {
    matches!(
        row_first_char_logical(screen, logical, row_lines, glyphs, row),
        Some('>' | '❯' | '›')
    )
}

fn row_is_divider(screen: &Screen, glyphs: &GlyphTable, row: u16) -> bool {
    if row >= screen.rows || screen.cols == 0 {
        return false;
    }
    let mut rules = 0usize;
    for col in 0..screen.cols {
        let cell = screen.get_cell(row, col);
        let id = cell[L_GLYPH];
        if id == 0 {
            if (cell[L_ATTR] & attr::WIDE_TRAIL) != 0 {
                continue;
            }
            continue;
        }
        let text = glyphs.resolve(id);
        if text.is_empty() || text.chars().all(char::is_whitespace) {
            continue;
        }
        if !text.chars().all(is_rule_char) {
            return false;
        }
        rules += 1;
    }
    rules >= usize::from((screen.cols / 2).clamp(4, 16))
}

impl PinotVt {
    /// Detect a framed inline bottom chatbox (`rule`, `>= 1` prompt/wrapped input
    /// rows, `rule`, `0..=3` footer rows). Returns at least `5` rows when matched,
    /// growing dynamically with wrapped input and `0` for unframed widgets.
    pub(super) fn chatline_floor(
        &self,
        logical: &super::logical::LogicalArena,
        glyphs: &GlyphTable,
    ) -> u16 {
        let used = if self.pinned_bottom {
            self.primary.rows
        } else {
            (self.max_touched_row.max(self.cursor_row) + 1).min(self.primary.rows)
        };
        if self.active != 0 || self.pinned_bottom || used < 5 {
            return 0;
        }
        let r_bot = (used.saturating_sub(4)..used).rev().find(|&r| {
            row_is_divider_logical(&self.primary, logical, &self.row_lines, glyphs, r)
        });
        let Some(r_bot) = r_bot.filter(|&r| r >= 2) else {
            return 0;
        };
        let r_top = (r_bot.saturating_sub(24)..r_bot)
            .rev()
            .filter(|&r| r + 1 < r_bot)
            .find(|&r| {
                row_is_divider_logical(&self.primary, logical, &self.row_lines, glyphs, r)
            });
        let Some(mut r_top) = r_top else {
            return 0;
        };
        if self.cursor_row < r_top && self.cursor_row >= r_bot.saturating_sub(24) {
            if let Some(upper) = (r_bot.saturating_sub(24)..=self.cursor_row)
                .rev()
                .find(|&r| {
                    row_is_divider_logical(&self.primary, logical, &self.row_lines, glyphs, r)
                })
            {
                r_top = upper;
            }
        }
        let is_chatbox = self.cursor_row > r_top
            || self.band_rows.is_some()
            || row_starts_with_prompt_logical(
                &self.primary,
                logical,
                &self.row_lines,
                glyphs,
                r_top + 1,
            );
        if !is_chatbox {
            return 0;
        }
        let mut header = 0u16;
        let max_up = 12u16.min(r_top);
        let mut blank_run = 0u8;
        for d in 1..=max_up {
            let ch = row_first_char_logical(
                &self.primary,
                logical,
                &self.row_lines,
                glyphs,
                r_top - d,
            );
            match ch {
                Some('└' | '├') => {
                    blank_run = 0;
                    header = header.max((d + 1).min(r_top));
                }
                Some('\u{2800}'..='\u{28FF}') => {
                    blank_run = 0;
                    header = header.max(d);
                }
                Some('│' | '✓' | '✔' | '●' | '○' | '◐' | '✕' | '✗') => {
                    blank_run = 0;
                }
                None if blank_run == 0 => {
                    blank_run = 1;
                }
                _ => break,
            }
        }
        (used - r_top + header).max(5).min(used.saturating_sub(1).max(1))
    }

    // Only the VT emulator uses screen coordinates. Inline capture stores
    // a distance from the text tail. Translate it to a slice at copy time.
    pub(super) fn band(&self) -> Option<(u16, u16)> {
        let depth = self.band_rows?;
        let used = if self.pinned_bottom { self.primary.rows }
            else { (self.max_touched_row.max(self.cursor_row) + 1).min(self.primary.rows) };
        let height = depth.min(used);
        Some((used - height, height))
    }

    pub(super) fn inline_min_depth(&self, reach: u16, floor: u16) -> u16 {
        if floor > 0 {
            return floor;
        }
        reach.max(self.band_rows.unwrap_or(0))
    }

    pub(super) fn inline_grow_target(&self, r_top: Option<u16>, used: u16, floor: u16) -> u16 {
        if floor > 0 {
            return floor;
        }
        let reach = r_top.map_or(0, |t| used.saturating_sub(t));
        self.inline_min_depth(reach, floor)
    }

    // Keep only cells already in the terminal. The application fills new
    // space through PTY output. Recorded lines never feed the emulator.
    pub(super) fn resize_inline(&mut self, rec: &mut PinotRecorder, rows: u16, cols: u16) -> bool {
        use super::layers::Screen;
        if self.active != 0 || self.pinned_bottom { return false; }
        self.sync_active_glyphs(&mut rec.glyphs);
        let Some((start, height)) = self.band() else { return false };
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
        if edited && self.align_prefix_seam(rec, top) {
            return;
        }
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
            self.row_bytes[start] = 0;
            if end > start {
                let wrapped = super::compose::wrap_line(
                    id,
                    &rec.logical.lines[id as usize],
                    self.primary.cols,
                    None,
                );
                for (off, wr) in wrapped.iter().enumerate().take(end - start + 1) {
                    self.row_bytes[start + off] = wr.byte_start;
                }
            }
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
        let floor = self.vt.chatline_floor(&self.rec.logical, &self.rec.glyphs);
        if self.vt.cursor_row == 0 && self.vt.sync_held() {
            let was_prelude = matches!(self.vt.repaint, Repaint::Ed3Prelude { .. });
            let was_idle = matches!(self.vt.repaint, Repaint::Idle);
            let was_follow = matches!(self.vt.repaint, Repaint::Follow(_));
            let allow_idle = !self.rec.logical.lines.is_empty() && self.vt.cursor_col == 0;
            self.vt.repaint.on_sync_top(self.vt.band_rows, allow_idle);
            if was_prelude || (self.vt.repaint.drawing() && self.vt.walk_lines.is_none()) {
                self.vt.walk_lines = Some(Vec::new());
            }
            if was_prelude {
                self.vt.max_touched_row = 0;
                return;
            }
            if (was_idle || was_follow) && self.vt.repaint.drawing() {
                let end = (self.vt.max_touched_row.max(self.vt.cursor_row) + 1).min(self.rows());
                self.materialize_text(0, end);
                self.vt.redraw_reach = None;
                self.vt.redraw_top = None;
                return;
            }
        }
        if self.vt.repaint.drawing() { return; }
        let used = (self.vt.max_touched_row.max(self.vt.cursor_row) + 1).min(self.rows());
        if floor > 0 {
            let cur_band = self.vt.band_rows.unwrap_or(0).max(floor);
            let cb_top = used.saturating_sub(cur_band);
            if self.vt.cursor_row < cb_top
                && self.vt.row_lines[usize::from(self.vt.cursor_row)..usize::from(cb_top)]
                    .iter()
                    .any(|s| s.is_some_and(|id| id != REPAINTED))
            {
                self.materialize_text(self.vt.cursor_row, used);
                self.enter_inline_spatial(cur_band);
                return;
            }
        }
        if self.vt.cursor_row < self.vt.max_touched_row {
            self.vt.redraw_top = Some(
                self.vt.redraw_top.map_or(self.vt.cursor_row, |t| t.min(self.vt.cursor_row)),
            );
        }
        let reach = self.vt.max_touched_row.saturating_sub(self.vt.cursor_row) + 1;
        self.vt.redraw_reach = self.vt.redraw_reach.max(Some(reach));
        let depth = self.vt.inline_min_depth(self.vt.redraw_reach.unwrap_or(reach), floor);
        self.enter_inline_spatial(depth);
    }

    pub(super) fn enter_inline_below(&mut self, r: u16) {
        let floor = self.vt.chatline_floor(&self.rec.logical, &self.rec.glyphs);
        let depth = self.vt.inline_min_depth(r + 1, floor);
        self.enter_inline_spatial(depth);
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
        self.vt.redraw_top = None;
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
                    let hard_nl = !self.vt.primary.wraps[end as usize];
                    let lr = rows_to_line_record(&self.vt.primary, &self.rec.glyphs, r, end, hard_nl);
                    if let Some(walk) = self.vt.walk_lines.as_mut() {
                        if let Some(prev) = walk.last_mut().filter(|p| !p.hard_newline) {
                            let base = prev.text.len() as u32;
                            prev.text.push_str(&lr.text);
                            prev.append_spans(&lr.spans, base);
                            prev.hard_newline = hard_nl;
                        } else {
                            walk.push(lr);
                        }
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
