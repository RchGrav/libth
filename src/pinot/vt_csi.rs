//! `vte::Perform` ESC / CSI / OSC dispatch helpers for `PinotVt` v2.0.

use super::layers::spatial_flags;
use super::vt::{Performer, PinotVt};
use super::vt_modes::{cpr_reply, da1_reply, da2_reply, dsr_ok_reply, mode};
use super::vt_sgr::apply_sgr;
use vte::{Params, Perform};

pub(super) fn default_tab_stops(cols: u16) -> Vec<bool> {
    (0..cols).map(|c| c % 8 == 0).collect()
}

fn param_at(params: &Params, idx: usize, default: u16) -> u16 {
    params.iter().nth(idx).and_then(|s| s.first().copied()).filter(|&v| v != 0).unwrap_or(default)
}

impl Perform for Performer<'_> {
    fn print(&mut self, c: char) { self.put_char(c); }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.vt.modes.pending_bell = true,
            0x08 => {
                self.vt.overwrite = self.vt.cursor_col > 0;
                self.vt.wrap_next = false;
                self.vt.cursor_col = self.vt.cursor_col.saturating_sub(1);
                if self.pure_console() && self.vt.tail_byte_col > 0 {
                    let tid = self.ensure_tail_line();
                    let t = &self.rec.logical.lines[tid as usize].text;
                    let mut p = self.vt.tail_byte_col.min(t.len());
                    if p > 0 { p -= 1; while p > 0 && !t.is_char_boundary(p) { p -= 1; } }
                    self.vt.tail_byte_col = p;
                }
            }
            0x09 => self.tab(1, 1, true),
            0x0a..=0x0c => { self.vt.wrap_next = false; self.line_feed(true); }
            0x0d => {
                self.vt.overwrite |= self.vt.cursor_col > 0;
                self.vt.wrap_next = false;
                self.vt.cursor_col = 0;
                if self.pure_console() { self.vt.tail_byte_col = 0; }
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        match (intermediates, byte) {
            ([], b'c') => {
                if self.vt.sync_held() {
                    self.vt.on_sync_mode(self.rec, false);
                }
                self.vt.begin_clear_hold(self.rec);
                self.enter_spatial_preserving_logical();
                let (rows, cols) = (self.rows(), self.cols());
                self.vt.cursor_row = 0;
                self.vt.cursor_col = 0;
                self.vt.wrap_next = false;
                self.vt.tab_stops = default_tab_stops(cols);
                self.vt.last_printed = None;
                for rr in 0..rows { self.erase_row_range(rr, 0, cols); }
            }
            ([], b'H') => {
                let c = usize::from(self.vt.cursor_col);
                if c < self.vt.tab_stops.len() { self.vt.tab_stops[c] = true; }
            }
            ([], b'=') => self.vt.modes.set(mode::DECKPAM, true),
            ([], b'>') => self.vt.modes.set(mode::DECKPAM, false),
            ([], b'D') => self.line_feed(true),
            ([], b'E') => { self.vt.cursor_col = 0; self.line_feed(true); }
            ([], b'M') => {
                if self.vt.cursor_row == self.vt.scroll_top {
                    self.scroll_region(self.vt.scroll_top, self.vt.scroll_bot, -1);
                } else {
                    self.vt.cursor_row = self.vt.cursor_row.saturating_sub(1);
                    if self.vt.active == 0 && self.vt.cursor_row < self.vt.max_touched_row {
                        self.address_above_tail();
                    }
                }
            }
            ([], b'7') => {
                let s = usize::from(self.vt.active & 1);
                self.vt.saved[s] = (self.vt.cursor_row, self.vt.cursor_col, self.vt.pen);
            }
            ([], b'8') => {
                let s = usize::from(self.vt.active & 1);
                let (r, c, p) = self.vt.saved[s];
                self.vt.cursor_row = r.min(self.rows().saturating_sub(1));
                self.vt.cursor_col = c.min(self.cols().saturating_sub(1));
                self.vt.pen = p;
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let priv_q = intermediates == b"?";
        match (priv_q, intermediates, action) {
            (false, b" ", 'q') => {
                // DECSCUSR sets shape and blink independently of DECTCEM.
                let ps = param_at(params,0,1);
                if ps <= 6 {
                    let shape=((ps-1)/2) as u8;
                    self.vt.cursor_flags=(self.vt.cursor_flags & !14) | (shape<<2) | ((ps as u8 & 1)<<1);
                }
            }
            (true, _, 'h') => { for s in params.iter() { let (r, c) = (self.rows(), self.cols()); self.vt.apply_private_mode(self.rec, s[0], true, r, c); } }
            (true, _, 'l') => { for s in params.iter() { let (r, c) = (self.rows(), self.cols()); self.vt.apply_private_mode(self.rec, s[0], false, r, c); } }
            (true, _, 'W') => {
                if param_at(params, 0, 0) == 5 {
                    self.vt.tab_stops = default_tab_stops(self.cols());
                }
            }
            (true, _, 'u') => {
                self.vt.query_replies.push(format!("\x1b[?{}u", self.vt.modes.kitty_flags).into_bytes());
            }
            _ if intermediates == b"?$" && action == 'p' => {
                let ps = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0);
                self.vt.query_replies.push(self.vt.modes.decrqm_reply(ps, (self.vt.cursor_flags & 1) != 0));
            }
            (false, b">", 'm') => { self.vt.modes.modify_other_keys = params.iter().nth(1).and_then(|s| s.first().copied()).unwrap_or(0) as u8; }
            (false, b"=", 'u') => {
                let f = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0) as u8;
                let m = param_at(params, 1, 1);
                self.vt.modes.kitty_flags = match m {
                    2 => self.vt.modes.kitty_flags | f,
                    3 => self.vt.modes.kitty_flags & !f,
                    _ => f,
                };
                self.vt.modes.set(mode::KITTY_KBD, self.vt.modes.kitty_flags != 0);
            }
            (false, b">", 'u') => {
                let f = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0) as u8;
                let s = usize::from(self.vt.active & 1);
                self.vt.kitty_stack[s].push(self.vt.modes.kitty_flags);
                self.vt.modes.kitty_flags = f;
                self.vt.modes.set(mode::KITTY_KBD, f != 0);
            }
            (false, b"<", 'u') => {
                let s = usize::from(self.vt.active & 1);
                let prev = self.vt.kitty_stack[s].pop().unwrap_or(0);
                self.vt.modes.kitty_flags = prev;
                self.vt.modes.set(mode::KITTY_KBD, prev != 0);
            }
            (false, b">", 'c') => self.vt.query_replies.push(da2_reply()),
            (false, [], 'c') => self.vt.query_replies.push(da1_reply()),
            (false, [], 'n') => match params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0) {
                5 => self.vt.query_replies.push(dsr_ok_reply()),
                6 => self.vt.query_replies.push(cpr_reply(self.vt.cursor_row, self.vt.cursor_col)),
                _ => {}
            },
            (false, [], 'm') => apply_sgr(&mut self.vt.pen, params),
            (false, [], 'A') | (false, [], 'k') => {
                self.vt.wrap_next = false;
                self.vt.cursor_row = self.vt.cursor_row.saturating_sub(param_at(params, 0, 1)).max(self.vt.scroll_top);
                if self.vt.active == 0 && self.vt.cursor_row < self.vt.max_touched_row { self.address_above_tail(); }
            }
            (false, [], 'B') | (false, [], 'e') => {
                self.vt.wrap_next = false;
                let old_r = self.vt.cursor_row;
                self.vt.cursor_row = self.vt.cursor_row.saturating_add(param_at(params, 0, 1)).min(self.vt.scroll_bot);
                if self.pure_console() && self.vt.cursor_row != old_r {
                    self.enter_inline_spatial(self.vt.cursor_row.saturating_sub(old_r) + 1);
                }
            }
            (false, [], 'C') | (false, [], 'a') => {
                self.vt.wrap_next = false;
                let old_c = self.vt.cursor_col;
                self.vt.cursor_col = self.vt.cursor_col.saturating_add(param_at(params, 0, 1)).min(self.cols().saturating_sub(1));
                if self.pure_console() && self.vt.cursor_col != old_c && self.vt.cursor_col != 0 {
                    self.enter_inline_spatial(1);
                }
            }
            (false, [], 'D') | (false, [], 'j') => {
                self.vt.wrap_next = false;
                let old_c = self.vt.cursor_col;
                self.vt.cursor_col = self.vt.cursor_col.saturating_sub(param_at(params, 0, 1));
                self.sync_pure_console_col(old_c);
            }
            (false, [], 'E') => {
                self.vt.wrap_next = false;
                let old_r = self.vt.cursor_row;
                self.vt.cursor_col = 0;
                self.vt.cursor_row = self.vt.cursor_row.saturating_add(param_at(params, 0, 1)).min(self.vt.scroll_bot);
                if self.pure_console() && self.vt.cursor_row != old_r {
                    self.enter_inline_spatial(self.vt.cursor_row.saturating_sub(old_r) + 1);
                }
            }
            (false, [], 'F') => {
                self.vt.wrap_next = false;
                self.vt.cursor_col = 0;
                self.vt.cursor_row = self.vt.cursor_row.saturating_sub(param_at(params, 0, 1)).max(self.vt.scroll_top);
                if self.vt.active == 0 && self.vt.cursor_row < self.vt.max_touched_row { self.address_above_tail(); }
            }
            (false, [], 'G') | (false, [], '`') => {
                self.vt.wrap_next = false;
                let old_c = self.vt.cursor_col;
                self.vt.cursor_col = param_at(params, 0, 1).saturating_sub(1).min(self.cols().saturating_sub(1));
                self.sync_pure_console_col(old_c);
            }
            (false, [], 'd') => {
                self.vt.wrap_next = false;
                let old_r = self.vt.cursor_row;
                let r = param_at(params, 0, 1).saturating_sub(1).min(self.rows().saturating_sub(1));
                self.vt.cursor_row = r;
                self.vt.pending_address |= self.vt.active == 0 && !self.vt.pinned_bottom
                    && self.vt.row_lines.iter().any(Option::is_some);
                if r != old_r {
                    if r <= self.vt.max_touched_row {
                        if r != 0 || self.vt.sync_held() || self.vt.band_rows.is_none() {
                            self.address_above_tail();
                        }
                    } else {
                        let floor = self.vt.chatline_floor(&self.rec.logical, &self.rec.glyphs);
                        self.enter_inline_spatial((r + 1).max(floor));
                    }
                }
            }
            (false, [], 'I') => self.tab(param_at(params, 0, 1), 1, false),
            (false, [], 'Z') => self.tab(param_at(params, 0, 1), -1, false),
            (false, [], 'g') => {
                let ps = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0);
                match ps {
                    0 => {
                        let c = usize::from(self.vt.cursor_col);
                        if c < self.vt.tab_stops.len() { self.vt.tab_stops[c] = false; }
                    }
                    3 | 5 => self.vt.tab_stops.fill(false),
                    _ => {}
                }
            }
            (false, [], 'b') => {
                if let Some(ch) = self.vt.last_printed {
                    let cap = usize::from(self.cols()).saturating_mul(usize::from(self.rows())).max(1);
                    let n = usize::from(param_at(params, 0, 1)).min(cap);
                    for _ in 0..n { self.put_char(ch); }
                }
            }
            (false, [], 'H') | (false, [], 'f') => {
                self.vt.wrap_next = false;
                let (old_r, old_c) = (self.vt.cursor_row, self.vt.cursor_col);
                let r = param_at(params, 0, 1).saturating_sub(1).min(self.rows().saturating_sub(1));
                let c = param_at(params, 1, 1).saturating_sub(1).min(self.cols().saturating_sub(1));
                self.vt.cursor_row = r;
                self.vt.cursor_col = c;
                if self.pure_console() && r==old_r && c==0 && self.vt.tail_line_id.is_some(){
                    self.vt.tail_byte_col=self.vt.row_bytes[r as usize];
                }
                // A CUP preceding ED can be split across PTY reads.
                // Moving over transcript must not withdraw it on read boundaries.
                self.vt.pending_address |= self.vt.active==0 && !self.vt.pinned_bottom
                    && self.vt.row_lines.iter().any(Option::is_some);
                if (r != old_r || (c != old_c && c != 0))
                    && (r != 0
                        || c != 0
                        || self.vt.sync_held()
                        || (self.vt.band_rows.is_some()
                            && !matches!(
                                self.vt.repaint,
                                super::vt_repaint::Repaint::ClearedIdle(_)
                            ))
                        || matches!(self.vt.repaint, super::vt_repaint::Repaint::Ed3Prelude { .. }))
                {
                    if r <= self.vt.max_touched_row {self.address_above_tail();}
                    else {
                        let floor = self.vt.chatline_floor(&self.rec.logical, &self.rec.glyphs);
                        self.enter_inline_spatial((r + 1).max(floor));
                    }
                }
            }
            (false, [], 'K') => {
                let m = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0);
                let (r, c, cols) = (self.vt.cursor_row, self.vt.cursor_col, self.cols());
                match m {
                    0 => self.erase_row_range(r, c, cols),
                    1 => self.erase_row_range(r, 0, c.saturating_add(1)),
                    2 => self.erase_row_range(r, 0, cols),
                    _ => {}
                }
            }
            (false, [], 'J') => {
                let m = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0);
                let (r, c, rows, cols) = (self.vt.cursor_row, self.vt.cursor_col, self.rows(), self.cols());
                let replaces_all = m == 2 || (m == 0 && r == 0 && c == 0) || (m == 1 && r + 1 >= rows && c + 1 >= cols);
                if m == 2 && self.vt.active == 0 { self.vt.repaint.on_ed2(self.vt.band_rows); }
                if replaces_all {
                    self.vt.begin_clear_hold(self.rec);
                    self.enter_spatial_preserving_logical();
                }
                // ED0 changes cells. It says nothing about the widget height.
                match m {
                    0 => { self.erase_row_range(r, c, cols); for rr in (r + 1)..rows { self.erase_row_range(rr, 0, cols); } }
                    1 => { for rr in 0..r { self.erase_row_range(rr, 0, cols); } self.erase_row_range(r, 0, c.saturating_add(1)); }
                    2 => { for rr in 0..rows { self.erase_row_range(rr, 0, cols); } }
                    3 => {
                        // `ED 3` is a non-destructive walk: preserve `LOGICAL_ARENA`
                        // and collect any repopulated lines during this frame to diff
                        // against existing scrollback on close (`0 B` if unchanged or bare `clear`).
                        self.vt.cleared_lines = None;
                        if self.vt.active == 0 && !self.vt.pinned_bottom && !self.rec.logical.lines.is_empty() {
                            self.vt.repaint.on_ed3(self.vt.band_rows);
                            if self.vt.repaint.drawing() {
                                self.vt.walk_lines = Some(Vec::new());
                                self.vt.row_lines.fill(None);
                                self.vt.tail_line_id = None;
                                self.vt.tail_byte_col = 0;
                                self.vt.tail_dirty_cr = false;
                            }
                        }
                        let blank = self.vt.pen.blank();
                        for rr in 0..rows {
                            self.vt.active_screen_mut().fill_row_range(rr, 0, cols, blank);
                            if self.vt.active == 0 {
                                if let Some(w) = self.vt.primary.wraps.get_mut(usize::from(rr)) { *w = false; }
                            }
                        }
                    }
                    _ => {}
                }
            }
            (false, [], 's') if self.vt.lr.is_some() => {
                let left = param_at(params,0,1)-1;
                let right = param_at(params,1,self.cols()).min(self.cols());
                if left.saturating_add(1) < right {
                    self.vt.lr = Some((left,right));
                    self.vt.cursor_row = 0;
                    self.vt.cursor_col = 0;
                    self.vt.wrap_next = false;
                }
            }
            (false, [], 'L' | 'M') => {
                let r = self.vt.cursor_row;
                if (self.vt.scroll_top..=self.vt.scroll_bot).contains(&r) {
                    if self.pure_console() { self.enter_inline_spatial(self.rows()); }
                    let n = i32::from(param_at(params,0,1));
                    self.scroll_region(r,self.vt.scroll_bot,if action=='L' { -n } else { n });
                    self.vt.wrap_next = false;
                }
            }
            (false, [], 'P' | '@') => {
                if self.pure_console() { self.enter_inline_spatial(1); }
                let (r,c) = (self.vt.cursor_row,self.vt.cursor_col);
                let end = self.vt.lr.map_or(self.cols(),|lr|lr.1);
                let n = param_at(params,0,1).min(end.saturating_sub(c));
                if self.vt.active == 0 && !self.vt.primary.contains(r) {
                    self.materialize_text(r, r + 1);
                }
                if self.vt.active == 0 && self.vt.band().is_some_and(|(split, _)| r < split) {
                    self.vt.prefix_dirty = true;
                    self.vt.prefix_edited = true;
                }
                let screen = self.vt.edit(r, c, usize::from(end.saturating_sub(c)));
                if action=='P' {
                    for i in c..end-n { screen.set_cell(r,i,screen.get_cell(r,i+n)); }
                    self.erase_row_range(r,end-n,end);
                } else {
                    for i in (c..end-n).rev() { screen.set_cell(r,i+n,screen.get_cell(r,i)); }
                    self.erase_row_range(r,c,c+n);
                }
                self.vt.wrap_next = false;
            }
            (false, [], 'X') => {
                let n = param_at(params, 0, 1);
                let (r, c, cols) = (self.vt.cursor_row, self.vt.cursor_col, self.cols());
                self.erase_row_range(r, c, c.saturating_add(n).min(cols));
            }
            (false, [], 'S') => {
                if self.pure_console() { self.enter_inline_spatial(self.rows()); }
                self.scroll_region(self.vt.scroll_top, self.vt.scroll_bot, i32::from(param_at(params, 0, 1)));
            }
            (false, [], 'T') => {
                if self.pure_console() { self.enter_inline_spatial(self.rows()); }
                self.scroll_region(self.vt.scroll_top, self.vt.scroll_bot, -i32::from(param_at(params, 0, 1)));
            }
            (false, [], 'r') => {
                let top = param_at(params, 0, 1).saturating_sub(1).min(self.rows().saturating_sub(1));
                let bot = param_at(params, 1, self.rows()).saturating_sub(1).min(self.rows().saturating_sub(1));
                if top < bot {
                    self.vt.synced = None;
                    self.vt.scroll_top = top;
                    self.vt.scroll_bot = bot;
                    if self.vt.active==0 && top!=0 {
                        // Scrolling a middle rectangle can edit any line in
                        // that interval while leaving the prefix untouched.
                        self.materialize_text(top,bot+1);
                    }
                    if self.vt.active == 0 && top == 0 {
                        let rows = self.rows();
                        let h_sp = rows.saturating_sub(bot + 1);
                        if h_sp > 0 {
                            self.materialize_text(bot+1,rows);
                            self.vt.prefix_dirty = true;
                            self.vt.pinned_bottom = true;
                            self.vt.band_rows = Some(h_sp);
                            self.vt.tail_line_id = None;
                            self.rec.resize_spatial(self.cols(), h_sp, rows, spatial_flags::PINNED_BOTTOM, false);
                        } else {
                            self.vt.pinned_bottom = false;
                            self.vt.band_rows = None;
                            self.rec.resize_spatial(self.cols(), 0, rows, 0, false);
                        }
                    }
                }
                self.vt.cursor_row = 0;
                self.vt.cursor_col = 0;
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let Some(cmd) = params.first().and_then(|p| std::str::from_utf8(p).ok()) else { return; };
        match cmd {
            "0" | "2" => if let Some(t) = params.get(1).and_then(|b| std::str::from_utf8(b).ok()) { self.vt.modes.title = t.to_owned(); },
            "7" => if let Some(u) = params.get(1).and_then(|b| std::str::from_utf8(b).ok()) { self.vt.modes.cwd_uri = u.to_owned(); },
            "8" => {
                let uri = params.get(2).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("");
                self.vt.pen.link = self.rec.logical.osc8.intern(uri);
            }
            "10" => if params.get(1).is_some_and(|p| *p == b"?") { self.vt.query_replies.push(self.vt.modes.osc_color_reply(10, false)); },
            "11" => if params.get(1).is_some_and(|p| *p == b"?") { self.vt.query_replies.push(self.vt.modes.osc_color_reply(11, true)); },
            "52" => if let Some(data) = params.get(2) { if *data != b"?" { self.vt.modes.pending_osc52 = Some(data.to_vec()); } },
            _ => {}
        }
    }
}

impl Performer<'_> {
    pub(super) fn erase_row_range(&mut self, row: u16, c0: u16, c1: u16) {
        let cols = self.cols();
        self.rec.initial_order.clear();
        if self.pure_console() && row==self.vt.cursor_row && self.vt.tail_line_id.is_some_and(|id|
            self.vt.tail_byte_col<self.rec.logical.lines[id as usize].text.len() || c0<self.vt.cursor_col) {
            self.begin_overwrite();
        }
        let blank = self.vt.pen.blank();
        self.vt.edit(row,c0,usize::from(c1.saturating_sub(c0))).fill_row_range(row, c0, c1, blank);
        if self.vt.active == 0 && self.vt.band().is_some_and(|(top, _)| row < top) {
            self.vt.prefix_dirty = true;
            self.vt.prefix_edited = true;
        }
        if self.vt.active == 0 && c1 >= cols {
            if let Some(w) = self.vt.primary.wraps.get_mut(usize::from(row)) {
                *w = false;
            }
        }
    }

    fn sync_pure_console_col(&mut self, old_c: u16) {
        if !self.pure_console() { return; }
        if self.vt.cursor_col == 0 && self.vt.tail_line_id.is_some() {
            self.vt.tail_byte_col = self.vt.row_bytes[self.vt.cursor_row as usize];
        } else if self.vt.cursor_col != old_c {
            self.enter_inline_spatial(1);
        }
    }

    fn tab(&mut self, mut count: u16, dir: i8, materialize_ht: bool) {
        self.vt.wrap_next = false;
        let old_c = self.vt.cursor_col;
        let max_c = self.cols().saturating_sub(1);
        while count > 0 {
            if dir > 0 {
                if self.vt.cursor_col >= max_c { break; }
                self.vt.cursor_col += 1;
            } else {
                if self.vt.cursor_col == 0 { break; }
                self.vt.cursor_col -= 1;
            }
            let is_stop = self.vt.tab_stops.get(usize::from(self.vt.cursor_col))
                .copied().unwrap_or(self.vt.cursor_col.is_multiple_of(8));
            if is_stop { count -= 1; }
        }
        if !self.pure_console() || self.vt.cursor_col == old_c { return; }
        if materialize_ht && dir > 0 {
            let tid = self.ensure_tail_line();
            if self.vt.tail_byte_col == self.rec.logical.lines[tid as usize].text.len() {
                let pad = " ".repeat(usize::from(self.vt.cursor_col - old_c));
                self.rec.logical.lines[tid as usize].push_styled(&pad, self.vt.pen.as_style());
                self.vt.tail_byte_col += pad.len();
                self.vt.row_lines[self.vt.cursor_row as usize] = Some(tid);
            } else {
                self.enter_inline_spatial(1);
            }
        } else {
            self.sync_pure_console_col(old_c);
        }
    }
}

impl PinotVt {
    pub(super) fn is_pure_console(&self) -> bool {
        self.active == 0 && self.band_rows.is_none()
    }
}
