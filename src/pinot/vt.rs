//! Authoritative pure-Rust VT parser & screen model built on `vte` + `unicode-width`.
//!
//! Writes directly into `PinotRecorder::b_curr` with NO per-escape `EL`/`ED` damage
//! hooks (eliminating old A -> B -> A erase noise), holds commits across
//! `CSI ? 2026 h..l`, detects Hybrid-Composer `footer_rows`, and queues zero-RTT
//! local VT query replies (`CSI 5 n`, `CSI 6 n`, `DA1`, `DA2`, `DECRQM`, `OSC 10/11`).

use super::color::attr;
use super::recorder::PinotRecorder;
use super::vt_modes::{cpr_reply, da1_reply, da2_reply, dsr_ok_reply, mode, VtModes};
use super::vt_sgr::{apply_sgr, Pen};
use super::{RecordMode, ScrollKind};
use unicode_width::UnicodeWidthChar;
use vte::{Params, Parser, Perform};

/// Complete VT terminal state driving a `PinotRecorder`.
pub struct PinotVt {
    parser: Parser,
    pub modes: VtModes,
    pub(super) pen: Pen,
    pub(super) scroll_top: u16,
    pub(super) scroll_bot: u16,
    pub(super) saved: [(u16, u16, Pen); 2],
    wrap_next: bool,
    last_glyph: Option<char>,
    /// Local query replies (`DSR`/`CPR`/`DA1`/`DA2`/`DECRQM`/`OSC 10/11`).
    pub query_replies: Vec<Vec<u8>>,
    /// Tracks inline `CUU`/`CUP` + `ED 0` ceiling before `\n` scroll (Sec 4.2(b)).
    pub(super) inline_cut_row: Option<u16>,
    osc8_links: Vec<String>,
    kitty_stack: [Vec<u8>; 2],
}

impl PinotVt {
    pub fn new(rows: u16, _cols: u16) -> Self {
        Self {
            parser: Parser::new(),
            modes: VtModes::default(),
            pen: Pen::default(),
            scroll_top: 0,
            scroll_bot: rows.saturating_sub(1),
            saved: [(0, 0, Pen::default()); 2],
            wrap_next: false,
            last_glyph: None,
            query_replies: Vec::new(),
            inline_cut_row: None,
            osc8_links: Vec::new(),
            kitty_stack: [Vec::new(), Vec::new()],
        }
    }

    /// Feed a batch of PTY output bytes into `rec.b_curr` (drain-before-diff).
    pub fn feed(&mut self, rec: &mut PinotRecorder, bytes: &[u8]) {
        let mut parser = std::mem::take(&mut self.parser);
        let mut perf = Performer { vt: self, rec };
        parser.advance(&mut perf, bytes);
        self.parser = parser;
    }

    /// Drain all queued zero-RTT local VT query replies.
    pub fn take_query_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.query_replies)
    }

    /// Sync scroll region after resize.
    pub fn on_resize(&mut self, rec: &mut PinotRecorder, rows: u16, cols: u16) {
        self.scroll_top = 0;
        self.scroll_bot = rows.saturating_sub(1);
        self.wrap_next = false;
        self.inline_cut_row = None;
        rec.resize(rows, cols);
    }

    /// True if the child requested synchronized update hold (`CSI ? 2026 h`).
    #[inline]
    pub fn sync_held(&self) -> bool {
        self.modes.has(mode::SYNC_UPDATE)
    }
}

struct Performer<'a> {
    vt: &'a mut PinotVt,
    rec: &'a mut PinotRecorder,
}

impl Performer<'_> {
    #[inline]
    fn rows(&self) -> u16 {
        self.rec.b_curr.rows()
    }

    #[inline]
    fn cols(&self) -> u16 {
        self.rec.b_curr.cols()
    }

    fn erase_row_range(&mut self, row: u16, c0: u16, c1: u16) {
        let blank = self.vt.pen.blank();
        self.rec.b_curr.current_mut().fill_row_range(row, c0, c1, blank);
        if self.rec.b_curr.active == 0 && c1 >= self.cols() {
            if let Some(w) = self.rec.b_curr.current_mut().wraps.get_mut(usize::from(row)) {
                *w = false;
            }
        }
        self.rec.mark_dirty_rows(row, row);
    }

    fn scroll_region(&mut self, top: u16, bot: u16, k: i32) {
        if k == 0 || top > bot || bot >= self.rows() {
            return;
        }
        let kind = if self.rec.b_curr.active == 0 && top == 0 && k > 0 {
            ScrollKind::PrimaryHistory
        } else {
            ScrollKind::RegionEvict
        };
        // Record scroll from b_curr directly so b_curr shifts and evicted rows are kept.
        self.rec.record_scroll_from_curr(top, bot, k, kind);
        let bg = self.vt.pen.bg;
        if bg != 0 {
            let cols = self.cols();
            let span = bot - top + 1;
            let count = (k.unsigned_abs() as u16).min(span);
            let blank = [0, 0, bg, 0, 0, 0];
            if k > 0 {
                for r in (bot + 1 - count)..=bot {
                    self.rec.b_curr.current_mut().fill_row_range(r, 0, cols, blank);
                }
            } else {
                for r in top..(top + count) {
                    self.rec.b_curr.current_mut().fill_row_range(r, 0, cols, blank);
                }
            }
        }
    }

    fn line_feed(&mut self) {
        let bot = self.vt.scroll_bot.min(self.rows().saturating_sub(1));
        if self.rec.b_curr.cursor_row == bot {
            // Section 4.2(b): honor inline ED 0 cut ceiling above footer on primary screen.
            if self.rec.b_curr.active == 0 && self.vt.scroll_top == 0 {
                if let Some(cut) = self.vt.inline_cut_row {
                    if cut > 0 && cut < self.rows() && self.rec.footer_override.is_none() {
                        let n = self.rows() - cut;
                        self.rec.footer_rows = n;
                        self.rec.mode = RecordMode::HybridComposer;
                        self.scroll_region(0, cut - 1, 1);
                        return;
                    }
                }
            }
            self.scroll_region(self.vt.scroll_top, bot, 1);
        } else if self.rec.b_curr.cursor_row + 1 < self.rows() {
            self.rec.b_curr.cursor_row += 1;
        }
    }

    fn put_char(&mut self, ch: char) {
        let w = ch.width().unwrap_or(0);
        if w == 0 {
            return;
        }
        let cols = self.cols();
        if cols == 0 || self.rows() == 0 {
            return;
        }
        if self.vt.wrap_next || (w == 2 && self.rec.b_curr.cursor_col + 1 >= cols) {
            if self.vt.modes.has(mode::AUTOWRAP) {
                if self.rec.b_curr.active == 0 {
                    let r = usize::from(self.rec.b_curr.cursor_row);
                    if let Some(wf) = self.rec.b_curr.current_mut().wraps.get_mut(r) {
                        *wf = true;
                    }
                }
                self.rec.b_curr.cursor_col = 0;
                self.line_feed();
            } else {
                self.rec.b_curr.cursor_col = cols.saturating_sub(w as u16);
            }
            self.vt.wrap_next = false;
        }
        let r = self.rec.b_curr.cursor_row;
        let c = self.rec.b_curr.cursor_col;
        let gid = if ch == ' ' && self.vt.pen.bg == 0 && self.vt.pen.attrs == 0 && self.vt.pen.link == 0 {
            0
        } else {
            let mut buf = [0u8; 4];
            self.rec.glyphs.intern(ch.encode_utf8(&mut buf))
        };
        if w == 2 {
            self.rec.b_curr.current_mut().set_cell(r, c, self.vt.pen.with_glyph(gid, attr::WIDE_LEAD));
            if c + 1 < cols {
                self.rec.b_curr.current_mut().set_cell(r, c + 1, self.vt.pen.with_glyph(0, attr::WIDE_TRAIL));
            }
        } else {
            self.rec.b_curr.current_mut().set_cell(r, c, self.vt.pen.with_glyph(gid, 0));
        }
        self.rec.mark_dirty_rows(r, r);
        self.vt.last_glyph = Some(ch);
        if c + (w as u16) >= cols {
            self.rec.b_curr.cursor_col = cols - 1;
            self.vt.wrap_next = true;
        } else {
            self.rec.b_curr.cursor_col = c + (w as u16);
        }
    }

    fn apply_sgr(&mut self, params: &Params) {
        apply_sgr(&mut self.vt.pen, params);
    }

    fn set_private_mode(&mut self, param: u16, on: bool) {
        let r = self.rows();
        let c = self.cols();
        self.vt.apply_private_mode(self.rec, param, on, r, c);
    }
}

fn param_at(params: &Params, idx: usize, default: u16) -> u16 {
    params
        .iter()
        .nth(idx)
        .and_then(|s| s.first().copied())
        .filter(|&v| v != 0)
        .unwrap_or(default)
}

impl Perform for Performer<'_> {
    fn print(&mut self, c: char) {
        self.put_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.vt.modes.pending_bell = true,
            0x08 => {
                self.vt.wrap_next = false;
                self.rec.b_curr.cursor_col = self.rec.b_curr.cursor_col.saturating_sub(1);
            }
            0x09 => {
                self.vt.wrap_next = false;
                let next = ((self.rec.b_curr.cursor_col / 8) + 1) * 8;
                self.rec.b_curr.cursor_col = next.min(self.cols().saturating_sub(1));
            }
            0x0a..=0x0c => {
                self.vt.wrap_next = false;
                self.line_feed();
            }
            0x0d => {
                self.vt.wrap_next = false;
                self.rec.b_curr.cursor_col = 0;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        match (intermediates, byte) {
            ([], b'=') => self.vt.modes.set(mode::DECKPAM, true),
            ([], b'>') => self.vt.modes.set(mode::DECKPAM, false),
            ([], b'D') => self.line_feed(),
            ([], b'E') => {
                self.rec.b_curr.cursor_col = 0;
                self.line_feed();
            }
            ([], b'M') => {
                if self.rec.b_curr.cursor_row == self.vt.scroll_top {
                    self.scroll_region(self.vt.scroll_top, self.vt.scroll_bot, -1);
                } else {
                    self.rec.b_curr.cursor_row = self.rec.b_curr.cursor_row.saturating_sub(1);
                }
            }
            ([], b'7') => {
                let s = usize::from(self.rec.b_curr.active & 1);
                self.vt.saved[s] = (self.rec.b_curr.cursor_row, self.rec.b_curr.cursor_col, self.vt.pen);
            }
            ([], b'8') => {
                let s = usize::from(self.rec.b_curr.active & 1);
                let (r, c, p) = self.vt.saved[s];
                self.rec.b_curr.cursor_row = r.min(self.rows().saturating_sub(1));
                self.rec.b_curr.cursor_col = c.min(self.cols().saturating_sub(1));
                self.vt.pen = p;
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let priv_q = intermediates == b"?";
        match (priv_q, intermediates, action) {
            (true, _, 'h') => { for s in params.iter() { self.set_private_mode(s[0], true); } }
            (true, _, 'l') => { for s in params.iter() { self.set_private_mode(s[0], false); } }
            _ if intermediates == b"?$" && action == 'p' => {
                let ps = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0);
                let vis = (self.rec.b_curr.cursor_flags & 1) != 0;
                self.vt.query_replies.push(self.vt.modes.decrqm_reply(ps, vis));
            }
            (false, b">", 'm') => {
                let p = params.iter().nth(1).and_then(|s| s.first().copied()).unwrap_or(0);
                self.vt.modes.modify_other_keys = p as u8;
            }
            (false, b">", 'u') => {
                let f = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0) as u8;
                let s = usize::from(self.rec.b_curr.active & 1);
                self.vt.kitty_stack[s].push(self.vt.modes.kitty_flags);
                self.vt.modes.kitty_flags = f;
                self.vt.modes.set(mode::KITTY_KBD, f != 0);
            }
            (false, b"<", 'u') => {
                let s = usize::from(self.rec.b_curr.active & 1);
                let prev = self.vt.kitty_stack[s].pop().unwrap_or(0);
                self.vt.modes.kitty_flags = prev;
                self.vt.modes.set(mode::KITTY_KBD, prev != 0);
            }
            (false, b">", 'c') => self.vt.query_replies.push(da2_reply()),
            (false, [], 'c') => self.vt.query_replies.push(da1_reply()),
            (false, [], 'n') => {
                match params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0) {
                    5 => self.vt.query_replies.push(dsr_ok_reply()),
                    6 => self.vt.query_replies.push(cpr_reply(self.rec.b_curr.cursor_row, self.rec.b_curr.cursor_col)),
                    _ => {}
                }
            }
            (false, [], 'm') => self.apply_sgr(params),
            (false, [], 'A') => {
                self.vt.wrap_next = false;
                let n = param_at(params, 0, 1);
                self.rec.b_curr.cursor_row = self.rec.b_curr.cursor_row.saturating_sub(n).max(self.vt.scroll_top);
            }
            (false, [], 'B') => {
                self.vt.wrap_next = false;
                let n = param_at(params, 0, 1);
                self.rec.b_curr.cursor_row = self.rec.b_curr.cursor_row.saturating_add(n).min(self.vt.scroll_bot);
            }
            (false, [], 'C') => {
                self.vt.wrap_next = false;
                let n = param_at(params, 0, 1);
                self.rec.b_curr.cursor_col = self.rec.b_curr.cursor_col.saturating_add(n).min(self.cols().saturating_sub(1));
            }
            (false, [], 'D') => {
                self.vt.wrap_next = false;
                let n = param_at(params, 0, 1);
                self.rec.b_curr.cursor_col = self.rec.b_curr.cursor_col.saturating_sub(n);
            }
            (false, [], 'G') => {
                self.vt.wrap_next = false;
                self.rec.b_curr.cursor_col = param_at(params, 0, 1).saturating_sub(1).min(self.cols().saturating_sub(1));
            }
            (false, [], 'H') | (false, [], 'f') => {
                self.vt.wrap_next = false;
                let r = param_at(params, 0, 1).saturating_sub(1).min(self.rows().saturating_sub(1));
                let c = param_at(params, 1, 1).saturating_sub(1).min(self.cols().saturating_sub(1));
                self.rec.b_curr.cursor_row = r;
                self.rec.b_curr.cursor_col = c;
            }
            (false, [], 'K') => {
                let mode = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0);
                let (r, c, cols) = (self.rec.b_curr.cursor_row, self.rec.b_curr.cursor_col, self.cols());
                match mode {
                    0 => self.erase_row_range(r, c, cols),
                    1 => self.erase_row_range(r, 0, c.saturating_add(1)),
                    2 => self.erase_row_range(r, 0, cols),
                    _ => {}
                }
            }
            (false, [], 'J') => {
                let mode = params.iter().next().and_then(|s| s.first().copied()).unwrap_or(0);
                let (r, c, rows, cols) = (self.rec.b_curr.cursor_row, self.rec.b_curr.cursor_col, self.rows(), self.cols());
                match mode {
                    0 => {
                        if self.rec.b_curr.active == 0 && r > 0 && r < rows {
                            self.vt.inline_cut_row = Some(r);
                        }
                        self.erase_row_range(r, c, cols);
                        for rr in (r + 1)..rows {
                            self.erase_row_range(rr, 0, cols);
                        }
                    }
                    1 => {
                        for rr in 0..r {
                            self.erase_row_range(rr, 0, cols);
                        }
                        self.erase_row_range(r, 0, c.saturating_add(1));
                    }
                    2 | 3 => {
                        for rr in 0..rows {
                            self.erase_row_range(rr, 0, cols);
                        }
                    }
                    _ => {}
                }
            }
            (false, [], 'S') => self.scroll_region(self.vt.scroll_top, self.vt.scroll_bot, i32::from(param_at(params, 0, 1))),
            (false, [], 'T') => self.scroll_region(self.vt.scroll_top, self.vt.scroll_bot, -i32::from(param_at(params, 0, 1))),
            (false, [], 'r') => {
                let top = param_at(params, 0, 1).saturating_sub(1).min(self.rows().saturating_sub(1));
                let bot = param_at(params, 1, self.rows()).saturating_sub(1).min(self.rows().saturating_sub(1));
                if top < bot {
                    self.vt.scroll_top = top;
                    self.vt.scroll_bot = bot;
                    // Section 4.2(a): explicit top-anchored DECSTBM sets footer_rows = rows - H.
                    if self.rec.b_curr.active == 0 && top == 0 && self.rec.footer_override.is_none() {
                        let n = self.rows().saturating_sub(bot + 1);
                        self.rec.footer_rows = n;
                        self.rec.mode = if n > 0 { RecordMode::HybridComposer } else { RecordMode::ScrollbackSplit };
                    }
                }
                self.rec.b_curr.cursor_row = 0;
                self.rec.b_curr.cursor_col = 0;
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let Some(cmd) = params.first().and_then(|p| std::str::from_utf8(p).ok()) else {
            return;
        };
        match cmd {
            "0" | "2" => {
                if let Some(t) = params.get(1).and_then(|b| std::str::from_utf8(b).ok()) {
                    self.vt.modes.title = t.to_owned();
                }
            }
            "7" => {
                if let Some(u) = params.get(1).and_then(|b| std::str::from_utf8(b).ok()) {
                    self.vt.modes.cwd_uri = u.to_owned();
                }
            }
            "8" => {
                let uri = params.get(2).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("");
                if uri.is_empty() {
                    self.vt.pen.link = 0;
                } else {
                    self.vt.osc8_links.push(uri.to_owned());
                    self.vt.pen.link = self.vt.osc8_links.len() as u32;
                }
            }
            "10" => {
                if params.get(1).is_some_and(|p| *p == b"?") {
                    self.vt.query_replies.push(self.vt.modes.osc_color_reply(10, false));
                }
            }
            "11" => {
                if params.get(1).is_some_and(|p| *p == b"?") {
                    self.vt.query_replies.push(self.vt.modes.osc_color_reply(11, true));
                }
            }
            "52" => {
                if let Some(data) = params.get(2) {
                    if *data != b"?" {
                        self.vt.modes.pending_osc52 = Some(data.to_vec());
                    }
                }
            }
            "1337" | "777" => {
                // Optional explicit metadata hint: footer_rows=<N> (Sec 4.2(d)).
                if let Some(val) = params.get(1).and_then(|b| std::str::from_utf8(b).ok()) {
                    if let Some(n_str) = val.strip_prefix("pinot_footer=") {
                        if let Ok(n) = n_str.parse::<u16>() {
                            self.rec.set_footer_override((n > 0).then_some(n));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
