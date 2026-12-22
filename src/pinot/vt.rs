//! Authoritative pure-Rust VT parser driving Quad-Stream Split-Plane v2.0.
//!
//! - Pure console beats emit `0 B` in `SPATIAL_ARENA` (`H_spatial == 0`).
//! - Explicit `DECSTBM` (`CSI 1 ; H r`, `H < rows`) sets `pinned_bottom = 1`.
//! - Relative upward cursor jumps (`CUU` / `CPL` / `RI`)
//!   track inline `agy` BubbleTea v2 widgets without requiring `DECSTBM` or `?1049h`,
//!   graduating scrolled/above-ceiling rows into unwrapped `LOGICAL_ARENA` lines.
//! - `?1049h` freezes `LOGICAL_ARENA` untouched until `?1049l`.

use super::color::attr;
use super::layers::{spatial_flags, CursorState, Screen};
use super::logical::LineRecord;
use super::recorder::PinotRecorder;
use super::vt_modes::{mode, VtModes};
use super::vt_sgr::Pen;
use super::vt_repaint::Repaint;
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
    pub(super) band_rows: Option<u16>,
    pub(super) pinned_bottom: bool,
    pub(super) max_touched_row: u16,
    pub(super) row_lines: Vec<Option<u64>>,
    pub(super) repaint: Repaint,
    pub(super) prefix_dirty: bool,
    pub(super) prefix_edited: bool,
    pub(super) redraw_reach: Option<u16>,
    pub(super) prev_primary_snap: Screen,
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
    pub(super) clear_beats_held: u8,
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
            band_rows: None,
            pinned_bottom: false,
            max_touched_row: 0,
            row_lines: vec![None; rows as usize],
            repaint: Repaint::Idle,
            prefix_dirty: false,
            prefix_edited: false,
            redraw_reach: None,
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
        if !super::valid_terminal_size(rows, cols) {
            return;
        }
        if (rows, cols) == (self.primary.rows, self.primary.cols) { return; }
        self.resolve_before_barrier(rec);
        self.repaint = Repaint::Idle;
        if self.resize_inline(rec, rows, cols) { return; }
        self.row_lines = vec![None; rows as usize];
        self.prefix_dirty = false;
        self.prefix_edited = false;
        self.redraw_reach = None;
        self.primary = Screen::new(rows, cols);
        self.alt = Screen::new(rows, cols);
        self.prev_primary_snap = Screen::new(rows, cols);
        self.primary_epoch = rec.glyphs.epoch; self.alt_epoch = rec.glyphs.epoch; self.snap_epoch = rec.glyphs.epoch;
        self.scroll_top = 0;
        self.scroll_bot = rows.saturating_sub(1);
        self.cursor_row = self.cursor_row.min(rows.saturating_sub(1));
        self.cursor_col = self.cursor_col.min(cols.saturating_sub(1));
        self.wrap_next = false;
        self.max_touched_row = self.cursor_row;
        if self.active != 0 {
            rec.resize_spatial(cols, rows, rows, spatial_flags::ALT_SCREEN, false);
        } else if let Some((_, h)) = self.band() {
            let fl = if self.pinned_bottom { spatial_flags::PINNED_BOTTOM } else { 0 };
            rec.resize_spatial(cols, h, rows, fl, false);
        } else {
            rec.resize_spatial(cols, 0, rows, 0, false);
        }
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
        self.end_repaint(rec);
        if let Some((top, h_sp)) = self.band() {
            self.publish_prefix(rec, top);
            let fl = if self.pinned_bottom { spatial_flags::PINNED_BOTTOM } else { 0 };
            rec.resize_spatial(cols, h_sp, rows, fl, false);
            rec.sync_spatial_from(&self.primary, top, h_sp);
            let sp_row = self.cursor_row.saturating_sub(top).min(h_sp.saturating_sub(1));
            rec.spatial_curr.cursor = CursorState::Spatial {
                row: sp_row,
                col: self.cursor_col.min(cols.saturating_sub(1)),
                flags: self.cursor_flags,
            };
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

    pub(super) fn erase_row_range(&mut self, row: u16, c0: u16, c1: u16) {
        let cols = self.cols();
        let blank = self.vt.pen.blank();
        self.vt.active_screen_mut().fill_row_range(row, c0, c1, blank);
        if self.vt.active == 0 && self.vt.band().is_some_and(|(top, _)| row < top) {
            self.vt.prefix_dirty = true;
            self.vt.prefix_edited = true;
        }
        if self.vt.active == 0 && c1 >= cols {
            if let Some(w) = self.vt.primary.wraps.get_mut(usize::from(row)) {
                *w = false;
            }
        }
        if self.pure_console() && row == self.vt.cursor_row && c1 >= cols {
            let tid = self.ensure_tail_line();
            self.vt.row_lines[self.vt.cursor_row as usize] = Some(tid);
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
        self.shift_history(top, bot, k);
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
            self.vt.row_lines[self.vt.cursor_row as usize] = Some(tid);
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
                self.vt.prefix_dirty |= self.vt.band_rows.is_some();
                self.vt.max_touched_row = self.vt.cursor_row;
            }
        }
    }

    pub(super) fn put_char(&mut self, ch: char) {
        self.vt.repaint.printed();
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
        } else if self.vt.active != 0 {
            let old = self.vt.alt.get_cell(r, c);
            let cell = if is_plain_blank { pen.blank() }
                else { pen.with_glyph(self.rec.glyphs.intern_at(s, old[0]), 0) };
            if old != cell { self.vt.alt.set_cell(r, c, cell); }
        } else if is_plain_blank {
            self.vt.active_screen_mut().set_cell(r, c, pen.blank());
        } else {
            let gid = self.rec.glyphs.intern(s);
            self.vt.active_screen_mut().set_cell(r, c, pen.with_glyph(gid, 0));
        }
        if self.vt.active == 0 && self.vt.band().is_some_and(|(top, _)| r < top) {
            self.vt.prefix_dirty = true;
            self.vt.prefix_edited = true;
        }
        if self.vt.active == 0 && r > self.vt.max_touched_row {
            self.vt.prefix_dirty |= self.vt.band_rows.is_some();
            self.vt.max_touched_row = r;
        }
        if self.pure_console() {
            let tid = self.ensure_tail_line();
            self.vt.row_lines[self.vt.cursor_row as usize] = Some(tid);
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
