//! Authoritative pure-Rust VT parser driving Quad-Stream Split-Plane v2.0.
//!
//! - Pure console beats emit `0 B` in `SPATIAL_ARENA` (`H_spatial == 0`).
//! - Explicit `DECSTBM` (`CSI 1 ; H r`, `H < rows`) sets `pinned_bottom = 1`.
//! - Relative upward cursor jumps (`CUU` / `CPL` / `RI` / `CUP` to `r < max_touched_row`)
//!   track inline `agy` BubbleTea v2 widgets without requiring `DECSTBM` or `?1049h`,
//!   graduating scrolled/above-ceiling rows into unwrapped `LOGICAL_ARENA` lines.
//! - `?1049h` freezes `LOGICAL_ARENA` untouched until `?1049l`.

use super::color::attr;
use super::compose::{detect_fnv_shift, rows_to_line_record};
use super::glyphs::GlyphTable;
use super::layers::{spatial_flags, CursorState, Screen};
use super::logical::LineRecord;
use super::recorder::PinotRecorder;
use super::vt_modes::{mode, VtModes};
use super::vt_sgr::Pen;
use unicode_width::UnicodeWidthChar;
use vte::Parser;

/// Complete VT terminal state driving a Quad-Stream `PinotRecorder`.
pub struct PinotVt {
    parser: Parser,
    pub modes: VtModes,
    pub(super) primary: Screen,
    pub(super) alt: Screen,
    pub(super) active: u8,
    pub(super) cursor_row: u16,
    pub(super) cursor_col: u16,
    pub(super) cursor_flags: u8,
    pub(super) pen: Pen,
    pub(super) scroll_top: u16,
    pub(super) scroll_bot: u16,
    pub(super) saved: [(u16, u16, Pen); 2],
    pub(super) saved_primary_spatial: (Option<u16>, bool, u16),
    pub(super) spatial_top_row: Option<u16>,
    pub(super) pinned_bottom: bool,
    pub(super) max_touched_row: u16,
    prev_primary_snap: Screen,
    pub(super) primary_epoch: u32,
    pub(super) alt_epoch: u32,
    pub(super) snap_epoch: u32,
    pub(super) wrap_next: bool,
    /// Tracks active logical tail line edited in pure console mode.
    pub(super) tail_line_id: Option<u64>,
    pub(super) tail_byte_col: usize,
    pub(super) tail_dirty_cr: bool,
    pub(super) kitty_stack: [Vec<u8>; 2],
    pub clear_held: bool,
    pub clear_drawn: bool,
    clear_beats_held: u8,
    pub(super) sync_beats_held: u8,
    pub query_replies: Vec<Vec<u8>>,
}

impl PinotVt {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: Parser::new(),
            modes: VtModes::default(),
            primary: Screen::new(rows, cols),
            alt: Screen::new(rows, cols),
            active: 0,
            cursor_row: 0,
            cursor_col: 0,
            cursor_flags: 1,
            pen: Pen::default(),
            scroll_top: 0,
            scroll_bot: rows.saturating_sub(1),
            saved: [(0, 0, Pen::default()); 2],
            saved_primary_spatial: (None, false, 0),
            spatial_top_row: None,
            pinned_bottom: false,
            max_touched_row: 0,
            prev_primary_snap: Screen::new(rows, cols),
            primary_epoch: 0,
            alt_epoch: 0,
            snap_epoch: 0,
            wrap_next: false,
            tail_line_id: None,
            tail_byte_col: 0,
            tail_dirty_cr: false,
            kitty_stack: [Vec::new(), Vec::new()],
            clear_held: false,
            clear_drawn: false,
            clear_beats_held: 0,
            sync_beats_held: 0,
            query_replies: Vec::new(),
        }
    }

    #[inline]
    pub fn active_screen(&self) -> &Screen {
        if self.active == 0 { &self.primary } else { &self.alt }
    }

    #[inline]
    pub(super) fn active_screen_mut(&mut self) -> &mut Screen {
        if self.active == 0 { &mut self.primary } else { &mut self.alt }
    }

    pub fn sync_glyph_epoch(&mut self, glyphs: &mut GlyphTable) {
        if self.active == 0 {
            if self.primary_epoch != glyphs.epoch {
                glyphs.remap_screen_from_epoch(self.primary_epoch, &mut self.primary);
                self.primary_epoch = glyphs.epoch;
            }
            if self.snap_epoch != glyphs.epoch {
                glyphs.remap_screen_from_epoch(self.snap_epoch, &mut self.prev_primary_snap);
                self.snap_epoch = glyphs.epoch;
            }
        } else if self.alt_epoch != glyphs.epoch {
            glyphs.remap_screen_from_epoch(self.alt_epoch, &mut self.alt);
            self.alt_epoch = glyphs.epoch;
        }
    }

    pub fn feed(&mut self, rec: &mut PinotRecorder, bytes: &[u8]) {
        self.sync_glyph_epoch(&mut rec.glyphs);
        let mut parser = std::mem::take(&mut self.parser);
        let mut perf = Performer { vt: self, rec };
        parser.advance(&mut perf, bytes);
        self.parser = parser;
        if !self.hold_active() {
            self.flush_spatial_sync(rec);
        }
    }

    pub fn take_query_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.query_replies)
    }

    pub fn on_resize(&mut self, rec: &mut PinotRecorder, rows: u16, cols: u16) {
        if rows == 0 || cols == 0 || rows > 1024 || cols > 1024
            || usize::from(rows).saturating_mul(usize::from(cols)) > 262_144
        {
            return;
        }
        self.primary = Screen::new(rows, cols);
        self.alt = Screen::new(rows, cols);
        self.prev_primary_snap = Screen::new(rows, cols);
        self.primary_epoch = rec.glyphs.epoch;
        self.alt_epoch = rec.glyphs.epoch;
        self.snap_epoch = rec.glyphs.epoch;
        self.scroll_top = 0;
        self.scroll_bot = rows.saturating_sub(1);
        self.cursor_row = self.cursor_row.min(rows.saturating_sub(1));
        self.cursor_col = self.cursor_col.min(cols.saturating_sub(1));
        self.wrap_next = false;
        self.max_touched_row = self.cursor_row;
        if self.active != 0 {
            rec.resize_spatial(cols, rows, rows, spatial_flags::ALT_SCREEN, false);
        } else if let Some(top) = self.spatial_top_row {
            let new_top = top.min(rows.saturating_sub(1));
            self.spatial_top_row = Some(new_top);
            let h = rows.saturating_sub(new_top);
            let fl = if self.pinned_bottom { spatial_flags::PINNED_BOTTOM } else { 0 };
            rec.resize_spatial(cols, h, rows, fl, false);
        } else {
            rec.resize_spatial(cols, 0, rows, 0, false);
        }
    }

    #[inline]
    pub fn sync_held(&self) -> bool {
        self.modes.has(mode::SYNC_UPDATE)
    }

    #[inline]
    pub fn hold_active(&self) -> bool {
        self.sync_held() || self.clear_held
    }

    /// Stage a fake clear-screen hold so `clear + redraw` diffs against pre-clear state.
    pub fn begin_clear_hold(&mut self, rec: &mut PinotRecorder) {
        if self.sync_held() {
            return;
        }
        if self.clear_held {
            if !self.clear_drawn {
                return;
            }
            self.release_clear_hold(rec);
        }
        self.clear_held = true;
        self.clear_drawn = false;
        self.clear_beats_held = 0;
    }

    pub fn release_clear_hold(&mut self, rec: &mut PinotRecorder) {
        if !self.clear_held {
            return;
        }
        self.clear_held = false;
        self.clear_drawn = false;
        self.clear_beats_held = 0;
        self.flush_spatial_sync(rec);
    }

    /// Advance beat-level hold watchdogs; returns `true` when the caller may commit this beat.
    pub fn on_beat_boundary(&mut self, rec: &mut PinotRecorder) -> bool {
        if self.sync_held() {
            self.sync_beats_held = self.sync_beats_held.saturating_add(1);
            if self.sync_beats_held < 16 {
                return false;
            }
            self.modes.set(mode::SYNC_UPDATE, false);
            self.sync_beats_held = 0;
            self.flush_spatial_sync(rec);
            return true;
        }
        if self.clear_held {
            self.clear_beats_held = self.clear_beats_held.saturating_add(1);
            if !self.clear_drawn && self.clear_beats_held < 2 {
                return false;
            }
            self.release_clear_hold(rec);
        }
        true
    }

    /// Reconcile `SPATIAL_ARENA`, inline `agy` FNV shift graduation, and cursor domain.
    pub fn flush_spatial_sync(&mut self, rec: &mut PinotRecorder) {
        self.sync_glyph_epoch(&mut rec.glyphs);
        let rows = self.primary.rows;
        let cols = self.primary.cols;
        if self.active != 0 {
            rec.sync_spatial_from(&self.alt, 0, rows);
            rec.spatial_curr.cursor = CursorState::Spatial {
                row: self.cursor_row.min(rows.saturating_sub(1)),
                col: self.cursor_col.min(cols.saturating_sub(1)),
                flags: self.cursor_flags,
            };
            return;
        }
        if let Some(top) = self.spatial_top_row {
            // Check for upward shift in non-DECSTBM inline mode (BubbleTea v2).
            if !self.pinned_bottom && top > 0 {
                if let Some(k) = detect_fnv_shift(&self.prev_primary_snap, &self.primary, top.saturating_sub(1)) {
                    let mut r = 0u16;
                    while r < k {
                        let mut end = r;
                        while end + 1 < k && self.prev_primary_snap.wraps.get(usize::from(end)).copied().unwrap_or(false) {
                            end += 1;
                        }
                        let lr = rows_to_line_record(&self.prev_primary_snap, &rec.glyphs, r, end, true);
                        rec.logical_append(lr);
                        r = end + 1;
                    }
                }
            }
            let bot = if self.pinned_bottom {
                rows.saturating_sub(1)
            } else {
                self.max_touched_row.max(top).min(rows.saturating_sub(1))
            };
            let h_sp = bot.saturating_sub(top).saturating_add(1);
            let fl = if self.pinned_bottom { spatial_flags::PINNED_BOTTOM } else { 0 };
            rec.resize_spatial(cols, h_sp, rows, fl, false);
            rec.sync_spatial_from(&self.primary, top, h_sp);
            let sp_row = self.cursor_row.saturating_sub(top).min(h_sp.saturating_sub(1));
            rec.spatial_curr.cursor = CursorState::Spatial {
                row: sp_row,
                col: self.cursor_col.min(cols.saturating_sub(1)),
                flags: self.cursor_flags,
            };
            if !self.pinned_bottom && top > 0 {
                self.prev_primary_snap = self.primary.clone();
                self.snap_epoch = self.primary_epoch;
            }
        } else {
            let byte_off = self.tail_byte_col as u32;
            rec.spatial_curr.cursor = CursorState::Logical {
                byte_offset: byte_off,
                flags: self.cursor_flags,
            };
        }
    }
}

pub(super) struct Performer<'a> {
    pub(super) vt: &'a mut PinotVt,
    pub(super) rec: &'a mut PinotRecorder,
}

impl Performer<'_> {
    #[inline]
    pub(super) fn rows(&self) -> u16 { self.vt.active_screen().rows }
    #[inline]
    pub(super) fn cols(&self) -> u16 { self.vt.active_screen().cols }

    #[inline]
    pub(super) fn pure_console(&self) -> bool { self.vt.is_pure_console() }

    pub(super) fn ensure_tail_line(&mut self) -> u64 {
        if let Some(id) = self.vt.tail_line_id {
            if (id as usize) < self.rec.logical.lines.len()
                && !self.rec.logical.lines[id as usize].hard_newline
                && !self.rec.logical.lines[id as usize].truncated
            {
                return id;
            }
        }
        let id = self.rec.logical_append(LineRecord::plain("", false));
        self.vt.tail_line_id = Some(id);
        self.vt.tail_byte_col = 0;
        self.vt.tail_dirty_cr = false;
        id
    }

    pub(super) fn enter_inline_spatial(&mut self, top: u16) {
        if self.vt.active != 0 || self.vt.pinned_bottom {
            return;
        }
        let new_top = top.min(self.rows().saturating_sub(1));
        if self.vt.spatial_top_row.is_none() {
            // Snapshot any existing logical lines above `new_top` cleanly and keep
            // the live screen region `[new_top ..= max_touched_row]` in SPATIAL_ARENA.
            let lines_to_keep = usize::from(new_top).min(self.rec.logical.lines.len());
            if self.rec.logical.lines.len() > lines_to_keep {
                // Only truncate lines that were written purely in-place below `new_top`.
                self.rec.logical_truncate(lines_to_keep as u64);
            }
            self.vt.tail_line_id = None;
            self.vt.tail_byte_col = 0;
            self.vt.spatial_top_row = Some(new_top);
            let h = self.vt.max_touched_row.max(new_top).saturating_sub(new_top) + 1;
            self.rec.resize_spatial(self.cols(), h, self.rows(), 0, false);
        } else if let Some(cur) = self.vt.spatial_top_row {
            if new_top < cur && !self.vt.pinned_bottom {
                self.vt.spatial_top_row = Some(new_top);
                if self.rec.logical.lines.len() <= usize::from(self.rows())
                    && self.rec.logical.lines.len() > usize::from(new_top)
                {
                    self.rec.logical_truncate(u64::from(new_top));
                }
            }
        }
    }

    pub(super) fn erase_row_range(&mut self, row: u16, c0: u16, c1: u16) {
        let cols = self.cols();
        let blank = self.vt.pen.blank();
        self.vt.active_screen_mut().fill_row_range(row, c0, c1, blank);
        if self.vt.active == 0 && c1 >= cols {
            if let Some(w) = self.vt.primary.wraps.get_mut(usize::from(row)) {
                *w = false;
            }
        }
        if self.pure_console() && row == self.vt.cursor_row && c1 >= cols {
            let tid = self.ensure_tail_line();
            if c0 == 0 {
                self.rec.snapshot_for_patch(tid);
                if let Some(l) = self.rec.logical.lines.get_mut(tid as usize) {
                    l.text.clear();
                    l.spans.clear();
                }
                self.vt.tail_byte_col = 0;
                self.vt.tail_dirty_cr = true;
            } else {
                let target_b = self.vt.tail_byte_col;
                self.rec.snapshot_for_patch(tid);
                if let Some(l) = self.rec.logical.lines.get_mut(tid as usize) {
                    l.text.truncate(target_b);
                    l.spans.retain(|s| (s.offset as usize) < target_b);
                    for s in &mut l.spans {
                        if (s.offset + s.byte_len) as usize > target_b {
                            s.byte_len = target_b as u32 - s.offset;
                        }
                    }
                }
                self.vt.tail_dirty_cr = true;
            }
        }
    }

    pub(super) fn scroll_region(&mut self, top: u16, bot: u16, k: i32) {
        if k == 0 || top > bot || bot >= self.rows() {
            return;
        }
        // On primary screen, graduate evicted top rows into LOGICAL_ARENA when in hybrid/DECSTBM.
        if self.vt.active == 0 && k > 0 && top == 0 && self.vt.spatial_top_row.is_some() {
            let span = (bot - top + 1) as usize;
            let count = (k.unsigned_abs() as u16).min(span as u16);
            let mut r = top;
            let limit = top + count;
            while r < limit {
                let mut end = r;
                while end + 1 < limit && self.vt.primary.wraps.get(usize::from(end)).copied().unwrap_or(false) {
                    end += 1;
                }
                let lr = rows_to_line_record(&self.vt.primary, &self.rec.glyphs, r, end, true);
                self.rec.logical_append(lr);
                r = end + 1;
            }
        }
        self.vt.active_screen_mut().shift_rows(top, bot, k);
        let bg = self.vt.pen.bg;
        if bg != 0 {
            let cols = self.cols();
            let count = (k.unsigned_abs() as u16).min(bot - top + 1);
            let blank = [0, 0, bg, 0, 0, 0];
            if k > 0 {
                for r in (bot + 1 - count)..=bot {
                    self.vt.active_screen_mut().fill_row_range(r, 0, cols, blank);
                }
            } else {
                for r in top..(top + count) {
                    self.vt.active_screen_mut().fill_row_range(r, 0, cols, blank);
                }
            }
        }
    }

    pub(super) fn line_feed(&mut self, hard_nl: bool) {
        if self.pure_console() && hard_nl {
            let tid = self.ensure_tail_line();
            if let Some(l) = self.rec.logical.lines.get_mut(tid as usize) {
                l.hard_newline = true;
            }
            self.vt.tail_line_id = None;
            self.vt.tail_byte_col = 0;
            self.vt.tail_dirty_cr = false;
        }
        let bot = self.vt.scroll_bot.min(self.rows().saturating_sub(1));
        if self.vt.cursor_row == bot {
            self.scroll_region(self.vt.scroll_top, bot, 1);
        } else if self.vt.cursor_row + 1 < self.rows() {
            self.vt.cursor_row += 1;
            if self.vt.active == 0 && self.vt.cursor_row > self.vt.max_touched_row {
                self.vt.max_touched_row = self.vt.cursor_row;
            }
        }
    }

    pub(super) fn put_char(&mut self, ch: char) {
        let w = ch.width().unwrap_or(0);
        if w == 0 || self.cols() == 0 || self.rows() == 0 {
            return;
        }
        let cols = self.cols();
        if self.vt.wrap_next || (w == 2 && self.vt.cursor_col + 1 >= cols) {
            if self.vt.modes.has(mode::AUTOWRAP) {
                if self.vt.active == 0 {
                    let r = usize::from(self.vt.cursor_row);
                    if let Some(wf) = self.vt.primary.wraps.get_mut(r) { *wf = true; }
                }
                self.vt.cursor_col = 0;
                // Autowrap stays inside the same unwrapped logical line!
                self.line_feed(false);
            } else {
                self.vt.cursor_col = cols.saturating_sub(w as u16);
            }
            self.vt.wrap_next = false;
        }
        let r = self.vt.cursor_row;
        let c = self.vt.cursor_col;
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let pen = self.vt.pen;
        const VISIBLE_BLANK_ATTRS: u32 = attr::UNDERLINE | attr::REVERSE | attr::STRIKE;
        let is_plain_blank = ch == ' ' && (pen.attrs & VISIBLE_BLANK_ATTRS) == 0 && pen.link == 0;
        if self.vt.clear_held && (!is_plain_blank || pen.bg != 0) {
            self.vt.clear_drawn = true;
        }
        if w == 2 {
            let gid = self.rec.glyphs.intern(s);
            self.vt.active_screen_mut().set_cell(r, c, pen.with_glyph(gid, attr::WIDE_LEAD));
            if c + 1 < cols {
                self.vt.active_screen_mut().set_cell(r, c + 1, pen.with_glyph(0, attr::WIDE_TRAIL));
            }
        } else if is_plain_blank {
            self.vt.active_screen_mut().set_cell(r, c, pen.blank());
        } else {
            let gid = self.rec.glyphs.intern(s);
            self.vt.active_screen_mut().set_cell(r, c, pen.with_glyph(gid, 0));
        }
        if self.vt.active == 0 && r > self.vt.max_touched_row {
            self.vt.max_touched_row = r;
        }
        if self.pure_console() {
            let tid = self.ensure_tail_line();
            let style = pen.as_style();
            let byte_pos = self.vt.tail_byte_col;
            if self.vt.tail_dirty_cr || byte_pos < self.rec.logical.lines[tid as usize].text.len() {
                self.rec.snapshot_for_patch(tid);
                let l = &mut self.rec.logical.lines[tid as usize];
                if byte_pos >= l.text.len() {
                    l.push_styled(s, style);
                } else {
                    let mut end = byte_pos + 1;
                    while end < l.text.len() && !l.text.is_char_boundary(end) { end += 1; }
                    l.text.replace_range(byte_pos..end, s);
                    if !style.is_default_style() {
                        l.spans.retain(|sp| {
                            let se = sp.offset + sp.byte_len;
                            (se as usize) <= byte_pos || (sp.offset as usize) >= byte_pos + s.len()
                        });
                        l.spans.push(super::logical::StyleSpan { offset: byte_pos as u32, byte_len: s.len() as u32, ..style });
                        l.spans.sort_by_key(|sp| sp.offset);
                    }
                }
                self.vt.tail_byte_col = byte_pos + s.len();
            } else {
                self.rec.logical.lines[tid as usize].push_styled(s, style);
                self.vt.tail_byte_col += s.len();
            }
        }
        if c + (w as u16) >= cols {
            self.vt.cursor_col = cols - 1;
            self.vt.wrap_next = true;
        } else {
            self.vt.cursor_col = c + (w as u16);
        }
    }
}
