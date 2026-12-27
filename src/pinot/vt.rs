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
    #[cfg(test)] pub(super) compared: usize,
    // Flat offsets of candidate writes since the last handoff.
    pub(super) edits: std::ops::Range<usize>,
    pub(super) synced: Option<(u8,u16,u16)>,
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
    pub(super) lr: Option<(u16,u16)>,
    pub(super) tab_stops: Vec<bool>,
    pub(super) last_printed: Option<char>,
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
    pub(super) redraw_top: Option<u16>,
    pub(super) row_bytes:Vec<usize>,
    pub(super) screen_epoch: [u32; 2],
    pub(super) saved_primary_glyphs: Vec<String>,
    pub(super) overwrite: bool,
    pub(super) wrap_next: bool,
    /// Tracks active logical tail line edited in pure console mode.
    pub(super) tail_line_id: Option<u64>,
    pub(super) tail_byte_col: usize,
    pub(super) tail_dirty_cr: bool,
    pub(super) kitty_stack: [Vec<u8>; 2],
    pub(super) pending_address: bool,
    pub(super) cleared_lines: Option<Vec<Option<u64>>>,
    /// Active `ED 3` scrollback repaint walk (collects repopulated lines for
    /// non-destructive diff against `LOGICAL_ARENA` on frame close).
    pub(super) walk_lines: Option<Vec<LineRecord>>,
    pub(super) ed3_accum: Option<super::vt_accum::PostEd3Accum>,
    pub clear_held: bool,
    pub clear_drawn: bool,
    pub(super) clear_beats_held: u8,
    pub query_replies: Vec<Vec<u8>>,
}

impl PinotVt {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            edits: 0..0,
            synced: None,
            parser: Parser::new(),
            #[cfg(test)] compared: 0,
            modes: VtModes::default(),
            primary: Screen::empty(rows, cols),
            alt: Screen::empty(rows, cols),
            active: 0,
            cursor_row: 0,
            cursor_col: 0,
            cursor_flags: 3, // visible + blinking block (DECSCUSR default)
            pen: Pen::default(),
            scroll_top: 0,
            scroll_bot: rows.saturating_sub(1),
            lr: None,
            tab_stops: super::vt_csi::default_tab_stops(cols),
            last_printed: None,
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
            redraw_top: None,
            row_bytes:vec![0;rows as usize],
            screen_epoch: [0; 2],
            saved_primary_glyphs: Vec::new(),
            overwrite: false,
            wrap_next: false,
            tail_line_id: None,
            tail_byte_col: 0,
            tail_dirty_cr: false,
            kitty_stack: [Vec::new(), Vec::new()],
            pending_address: false,
            cleared_lines: None,
            walk_lines: None,
            ed3_accum: None,
            clear_held: false,
            clear_drawn: false,
            clear_beats_held: 0,
            query_replies: Vec::new(),
        }
    }

    #[inline]
    pub fn active_screen(&self) -> &Screen {
        if self.active == 0 { &self.primary } else { &self.alt }
    }
    #[inline]
    pub(super) fn active_screen_mut(&mut self) -> &mut Screen {
        self.synced = None;
        if self.active == 0 { &mut self.primary } else { &mut self.alt }
    }
    #[inline]
    pub(super) fn edit(&mut self, row:u16, col:u16, count:usize) -> &mut Screen {
        let at = usize::from(row)*usize::from(self.primary.cols)+usize::from(col);
        self.edits.start=self.edits.start.min(at);
        self.edits.end=self.edits.end.max(at+count);
        if self.active == 0 { &mut self.primary } else { &mut self.alt }
    }
    pub(super) fn sync_active_glyphs(&mut self, _glyphs: &mut super::glyphs::GlyphTable) {}

    pub fn feed(&mut self, rec: &mut PinotRecorder, bytes: &[u8]) {
        self.apply_spinner_sync(rec);
        self.sync_active_glyphs(&mut rec.glyphs);
        let mut parser = std::mem::take(&mut self.parser);
        let mut perf = Performer { vt: self, rec };
        for &b in bytes {
            parser.advance(&mut perf, std::slice::from_ref(&b));
            perf.rec.spinners.on_cursor_row(perf.vt.active, perf.vt.cursor_row, &perf.rec.glyphs);
        }
        self.parser = parser;
        if !self.hold_active() && !self.pending_address { self.flush_spatial_sync(rec); }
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
        self.synced = None;
        self.repaint = Repaint::Idle;
        if self.resize_inline(rec, rows, cols) { return; }
        let had_transcript = self.active == 0 && !self.pinned_bottom && !rec.logical.lines.is_empty();
        if had_transcript {
            self.repaint = Repaint::Resized(0);
        }
        self.row_lines = vec![None; rows as usize];
        self.prefix_dirty = false;
        self.prefix_edited = false;
        self.redraw_reach = None;
        self.redraw_top = None;
        self.primary = Screen::empty(rows, cols);
        self.alt = if self.active!=0 {Screen::new(rows,cols)} else {Screen::empty(rows,cols)};
        self.row_bytes=vec![0;rows as usize];
        self.screen_epoch = [rec.glyphs.epoch; 2];
        self.scroll_top = 0;
        self.scroll_bot = rows.saturating_sub(1);
        if self.lr.is_some() { self.lr = Some((0,cols)); }
        self.tab_stops = super::vt_csi::default_tab_stops(cols);
        self.last_printed = None;
        self.cursor_row = self.cursor_row.min(rows.saturating_sub(1));
        self.cursor_col = self.cursor_col.min(cols.saturating_sub(1));
        self.wrap_next = false;
        self.max_touched_row = self.cursor_row;
        if had_transcript {
            self.row_lines[..usize::from(self.cursor_row)].fill(Some(super::vt_repaint::REPAINTED));
        }
        if self.active != 0 {
            rec.resize_spatial(cols, rows, rows, spatial_flags::ALT_SCREEN, false);
            rec.spatial_curr.cursor = CursorState::Spatial {
                row: self.cursor_row,
                col: self.cursor_col,
                flags: self.cursor_flags,
            };
        } else if let Some((_, h)) = self.band() {
            let fl = if self.pinned_bottom { spatial_flags::PINNED_BOTTOM } else { 0 };
            rec.resize_spatial(cols, h, rows, fl, false);
        } else {
            rec.resize_spatial(cols, 0, rows, 0, false);
        }
    }

    /// Reconcile `SPATIAL_ARENA`, inline `agy` FNV shift graduation, and cursor domain.
    pub fn flush_spatial_sync(&mut self, rec: &mut PinotRecorder) {
        self.pending_address=false;
        self.sync_active_glyphs(&mut rec.glyphs);
        let rows = self.primary.rows;
        let cols = self.primary.cols;
        if self.active != 0 {
            self.sync_edits(rec,0,rows);
            rec.spatial_curr.cursor = CursorState::Spatial {
                row: self.cursor_row.min(rows.saturating_sub(1)),
                col: self.cursor_col.min(cols.saturating_sub(1)),
                flags: self.cursor_flags | (u8::from(self.wrap_next) << 6),
            };
            return;
        }
        self.resolve_console_clear(rec);
        self.end_repaint(rec);
        let r_top = self.redraw_top.take();
        if self.band_rows.is_some() && !self.pinned_bottom {
            let floor = self.chatline_floor(&rec.logical, &rec.glyphs);
            let used = (self.max_touched_row.max(self.cursor_row) + 1).min(rows);
            let want = self.inline_grow_target(r_top, used, floor);
            if want > self.band_rows.unwrap_or(0) {
                self.band_rows = Some(want);
                self.prefix_dirty = true;
            }
        }
        if let Some((top, h_sp)) = self.band() {
            rec.last_band_top = top;
            if h_sp!=1 || self.pinned_bottom {rec.overwrite_row=false;}
            self.publish_prefix(rec, top);
            if !self.pinned_bottom && !self.primary.data.is_empty() {
                let keep_top = self.primary.origin.min(top);
                self.primary.retain_band(keep_top, top + h_sp);
            }
            let fl = if self.pinned_bottom { spatial_flags::PINNED_BOTTOM } else { 0 };
            rec.resize_spatial(cols, h_sp, rows, fl, false);
            self.sync_edits(rec,top,h_sp);
            let sp_row = self.cursor_row.saturating_sub(top).min(h_sp.saturating_sub(1));
            rec.spatial_curr.cursor = CursorState::Spatial {
                row: sp_row,
                col: self.cursor_col.min(cols.saturating_sub(1)),
                flags: self.cursor_flags | (u8::from(self.wrap_next) << 6),
            };
        } else {
            self.synced=None;
            let byte_off = self.tail_byte_col as u32;
            rec.spatial_curr.cursor = CursorState::Logical {
                byte_offset: byte_off,
                flags: self.cursor_flags | (u8::from(self.wrap_next) << 6)
                    | if byte_off == 0 && self.tail_line_id.is_some() {
                        CursorState::OPEN_AT_START
                    } else { 0 },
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
            if self
                .rec
                .logical
                .lines
                .get(id as usize)
                .is_some_and(|l| !l.hard_newline && !l.truncated)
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

    pub(super) fn scroll_region(&mut self, top: u16, bot: u16, k: i32) {
        if k == 0 || top > bot || bot >= self.rows() {
            return;
        }
        if let Some((left,right)) = self.vt.lr.filter(|&lr| lr != (0,self.cols())) {
            let blank = self.vt.pen.blank();
            let screen = self.vt.active_screen_mut();
            for i in 0..=bot-top {
                let to = if k > 0 { top+i } else { bot-i };
                let from = i32::from(to) + k;
                for col in left..right {
                    let cell = if (i32::from(top)..=i32::from(bot)).contains(&from) {
                        screen.get_cell(from as u16,col)
                    } else { blank };
                    screen.set_cell(to,col,cell);
                }
            }
            return;
        }
        self.rec.initial_order.clear();
        // A region straddling logical and materialized rows must move
        // their contents together. A disjoint band only moves line IDs.
        if self.vt.active == 0 && self.vt.pinned_bottom
            && top < self.vt.primary.origin && bot >= self.vt.primary.origin {
            self.materialize_text(top,bot+1);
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
        if !self.vt.sync_held() { self.vt.flush_ed3_prelude(self.rec); }
        // An accepted console line ends the resize interval. A spinner byte
        // or a soft wrap before the application redraws does not.
        if hard_nl && matches!(self.vt.repaint, Repaint::Resized(_)) {
            self.vt.repaint = Repaint::Idle;
        }
        self.vt.overwrite=false;
        if self.rec.overwrite_row && hard_nl && self.vt.active==0 {
            self.graduate_overwrite();
        } else if self.pure_console() && hard_nl {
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
        self.vt.pending_address=false;
        if !self.vt.sync_held() { self.vt.flush_ed3_prelude(self.rec); }
        self.vt.repaint.printed();
        let w = ch.width().unwrap_or(0);
        if self.cols() == 0 || self.rows() == 0 { return; }
        if w == 0 {
            let (r,c) = (self.vt.cursor_row,self.vt.cursor_col+u16::from(self.vt.wrap_next));
            if self.pure_console(){
                self.append_combining(r,c,ch);
                return;
            }
            if !super::compose::combine(self.vt.active_screen_mut(),r,c,ch,&mut self.rec.glyphs) {
                return;
            } else if self.vt.active==0 && self.vt.band().is_some_and(|(top,_)|r<top) {
                self.vt.prefix_dirty=true;
                self.vt.prefix_edited=true;
            }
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
        if self.vt.active==0 && self.vt.band_rows.is_some() && !self.vt.hold_active()
            && !self.vt.pinned_bottom && self.rec.previous_height()==0
            && self.rec.pending_subbeats.is_empty() && self.vt.primary.get_cell(r,c)==[0;6] {
            self.rec.initial_order.push((r,c));
        }
        let overstrike = std::mem::take(&mut self.vt.overwrite);
        let style = [pen.fg, pen.bg, pen.attrs, pen.ul_color, pen.link];
        let sp_next = w == 1 && !self.pure_console() && !self.vt.hold_active()
            && self.rec.spinners.matches_expected_next(self.vt.active, r, c, s, style);
        let editing = self.pure_console()
            && self.vt.tail_line_id.and_then(|id| self.rec.logical.lines.get(id as usize))
                .is_some_and(|l| self.vt.tail_byte_col < l.text.len());
        if !sp_next && (overstrike || editing || self.rec.overwrite_row) && !self.vt.hold_active() {
            let old=self.vt.active_screen().get_cell(r,c);
            if editing || (old[0]!=0 && self.rec.glyphs.resolve(old[0]) != s) {
                let first_run = self.pure_console() && c == 0 && !self.rec.overwrite_row
                    && self.vt.tail_line_id.is_some_and(|id| id >= self.rec.committed_logical_len);
                if self.pure_console() { self.begin_overwrite(); } else { self.vt.flush_spatial_sync(self.rec); }
                self.rec.capture_burst_subbeat();
                if first_run { super::subbeat::initial_run(self.rec); }
                else if let Some((top,_))=self.vt.band() { super::subbeat::initial_inline(self.rec,top); }
            }
        }
        const VISIBLE_BLANK_ATTRS: u32 = attr::UNDERLINE | attr::REVERSE | attr::STRIKE;
        let is_plain_space = ch == ' ' && (pen.attrs & VISIBLE_BLANK_ATTRS) == 0 && pen.link == 0;
        if self.vt.clear_held && (!is_plain_space || pen.bg != 0) { self.vt.clear_drawn = true; }
        let mut keep_spinner = false;
        if self.pure_console(){
            if self.vt.row_lines[r as usize].is_none(){self.vt.row_bytes[r as usize]=self.vt.tail_byte_col;}
        } else if w == 2 {
            self.rec.spinners.invalidate_row_range(self.vt.active, r, c, c + 2);
            let gid = self.rec.glyphs.intern(s);
            self.vt.edit(r,c,1).set_cell(r, c, pen.with_glyph(gid, attr::WIDE_LEAD));
            if c + 1 < cols { self.vt.edit(r,c+1,1).set_cell(r, c + 1, pen.with_glyph(0, attr::WIDE_TRAIL)); }
        } else {
            let old = self.vt.active_screen().get_cell(r, c);
            let sw = self.rec.spinners.check_active_write(self.vt.active, r, c, s, style, self.rec.mono_ns);
            if matches!(sw, super::spinner::SpinnerWrite::Keep(_)) { keep_spinner = true; }
            else {
                let cell = pen.with_glyph(self.rec.glyphs.intern_at(s, old[0]), 0);
                if old != cell {
                    self.vt.edit(r,c,1).set_cell(r, c, cell);
                    self.rec.spinners.on_actual_damage(
                        self.vt.active, r, c, old, cell[0], s, style,
                        &self.rec.glyphs, self.rec.pending_subbeats.len(), self.rec.mono_ns,
                    );
                }
            }
        }
        if !keep_spinner && self.vt.active == 0 && self.vt.band().is_some_and(|(top, _)| r < top) {
            self.vt.prefix_dirty = true;
            self.vt.prefix_edited = true;
        }
        if !keep_spinner && self.vt.active == 0 && r > self.vt.max_touched_row {
            self.vt.prefix_dirty |= self.vt.band_rows.is_some();
            self.vt.max_touched_row = r;
        }
        if self.pure_console() {
            let tid = self.ensure_tail_line();
            self.vt.row_lines[self.vt.cursor_row as usize] = Some(tid);
            // Raw PTY (`ONLCR = 0`): bare `\n` preserves `cursor_col` across rows.
            // Materialize leading spaces before the first glyph on an empty line.
            if self.vt.tail_byte_col == 0
                && self.vt.cursor_col > 0
                && self.rec.logical.lines[tid as usize].text.is_empty()
            {
                let pad = " ".repeat(usize::from(self.vt.cursor_col));
                self.rec.logical.lines[tid as usize].push_styled(&pad, super::logical::StyleSpan::default());
                self.vt.tail_byte_col = pad.len();
            }
            let style = pen.as_style();
            self.rec.logical.lines[tid as usize].push_styled(s, style);
            self.vt.tail_byte_col += s.len();
        }
        self.vt.last_printed = Some(ch);
        if c + (w as u16) >= cols {
            self.vt.cursor_col = cols - 1;
            self.vt.wrap_next = true;
        } else {
            self.vt.cursor_col = c + (w as u16);
        }
    }
}
