//! SGR attribute & extended color parser and private mode handler for `PinotVt` v2.

use super::color::{attr, encode_indexed, encode_rgb};
use super::layers::{spatial_flags, CELL_FIELDS};
use super::logical::StyleSpan;
use super::recorder::PinotRecorder;
use super::vt::PinotVt;
use super::vt_modes::mode;
use vte::Params;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Pen {
    pub fg: u32,
    pub bg: u32,
    pub attrs: u32,
    pub ul_color: u32,
    pub link: u32,
}

impl Pen {
    #[inline]
    pub fn blank(self) -> [u32; CELL_FIELDS] {
        [0, 0, self.bg, 0, 0, 0]
    }

    #[inline]
    pub fn with_glyph(self, gid: u32, extra_attr: u32) -> [u32; CELL_FIELDS] {
        [gid, self.fg, self.bg, self.attrs | extra_attr, self.ul_color, self.link]
    }

    #[inline]
    pub fn as_style(self) -> StyleSpan {
        StyleSpan {
            offset: 0,
            byte_len: 0,
            fg: self.fg,
            bg: self.bg,
            attrs: (self.attrs & 0x07ff) as u16,
            ul_color: self.ul_color,
            link_id: self.link,
        }
    }
}

pub(super) fn apply_sgr(pen: &mut Pen, params: &Params) {
    if params.is_empty() {
        *pen = Pen::default();
        return;
    }
    let mut iter = params.iter();
    while let Some(sub) = iter.next() {
        let code = sub.first().copied().unwrap_or(0);
        match code {
            0 => *pen = Pen::default(),
            1 => pen.attrs |= attr::BOLD,
            2 => pen.attrs |= attr::DIM,
            3 => pen.attrs |= attr::ITALIC,
            4 => {
                pen.attrs &= !attr::UL_STYLE_MASK;
                let style = sub.get(1).copied().unwrap_or(1);
                if style == 0 {
                    pen.attrs &= !attr::UNDERLINE;
                } else {
                    pen.attrs |= attr::UNDERLINE;
                    pen.attrs |= match style {
                        2 => attr::UL_DOUBLE,
                        3 => attr::UL_CURLY,
                        4 => attr::UL_DOTTED,
                        5 => attr::UL_DASHED,
                        _ => attr::UL_SINGLE,
                    };
                }
            }
            5 | 6 => pen.attrs |= attr::BLINK,
            7 => pen.attrs |= attr::REVERSE,
            8 => pen.attrs |= attr::HIDDEN,
            9 => pen.attrs |= attr::STRIKE,
            22 => pen.attrs &= !(attr::BOLD | attr::DIM),
            23 => pen.attrs &= !attr::ITALIC,
            24 => pen.attrs &= !(attr::UNDERLINE | attr::UL_STYLE_MASK),
            25 => pen.attrs &= !attr::BLINK,
            27 => pen.attrs &= !attr::REVERSE,
            28 => pen.attrs &= !attr::HIDDEN,
            29 => pen.attrs &= !attr::STRIKE,
            30..=37 => pen.fg = encode_indexed((code - 30) as u8),
            38 => pen.fg = parse_ext_color(sub, &mut iter).unwrap_or(pen.fg),
            39 => pen.fg = 0,
            40..=47 => pen.bg = encode_indexed((code - 40) as u8),
            48 => pen.bg = parse_ext_color(sub, &mut iter).unwrap_or(pen.bg),
            49 => pen.bg = 0,
            58 => pen.ul_color = parse_ext_color(sub, &mut iter).unwrap_or(pen.ul_color),
            59 => pen.ul_color = 0,
            90..=97 => pen.fg = encode_indexed((code - 90 + 8) as u8),
            100..=107 => pen.bg = encode_indexed((code - 100 + 8) as u8),
            _ => {}
        }
    }
}

fn parse_ext_color<'a>(sub: &[u16], iter: &mut impl Iterator<Item = &'a [u16]>) -> Option<u32> {
    if sub.len() >= 3 && sub[1] == 5 {
        return Some(encode_indexed((sub[2] & 0xff) as u8));
    }
    if sub.len() >= 5 && sub[1] == 2 {
        let base = if sub.len() >= 6 { 3 } else { 2 };
        return Some(encode_rgb(sub[base] as u8, sub[base + 1] as u8, sub[base + 2] as u8));
    }
    let kind = iter.next()?.first().copied()?;
    match kind {
        5 => Some(encode_indexed((iter.next()?.first().copied()? & 0xff) as u8)),
        2 => {
            let r = iter.next()?.first().copied()? as u8;
            let g = iter.next()?.first().copied()? as u8;
            let b = iter.next()?.first().copied()? as u8;
            Some(encode_rgb(r, g, b))
        }
        _ => None,
    }
}

impl PinotVt {
    fn restore_saved_primary_glyphs(&mut self, glyphs: &mut super::glyphs::GlyphTable) {
        use super::glyphs::GLYPH_FIRST_NON_ASCII;
        use super::layers::L_GLYPH;
        if self.saved_primary_glyphs.is_empty() {
            return;
        }
        let saved = std::mem::take(&mut self.saved_primary_glyphs);
        let mut cache = vec![u32::MAX; saved.len()];
        for cell in &mut self.primary.data {
            let id = cell[L_GLYPH];
            if id >= GLYPH_FIRST_NON_ASCII {
                let idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
                if let Some(text) = saved.get(idx) {
                    if cache[idx] == u32::MAX {
                        cache[idx] = glyphs.intern(text);
                    }
                    cell[L_GLYPH] = cache[idx];
                }
            }
        }
    }

    pub(super) fn apply_private_mode(
        &mut self,
        rec: &mut PinotRecorder,
        param: u16,
        on: bool,
        rows: u16,
        cols: u16,
    ) {
        match param {
            1 => self.modes.set(mode::DECCKM, on),
            6 => {
                self.modes.set(mode::ORIGIN, on);
                self.cursor_row = if on { self.scroll_top } else { 0 };
                self.cursor_col = 0;
            }
            69 => self.lr = on.then_some((0,cols)),
            7 => self.modes.set(mode::AUTOWRAP, on),
            12 => self.cursor_flags = (self.cursor_flags & !2) | (u8::from(on)<<1),
            25 => {
                if on { self.cursor_flags |= 1; } else { self.cursor_flags &= !1; }
            }
            47 | 1047 | 1049 => {
                self.synced=None;
                if on && self.active == 0 {
                    self.resolve_before_barrier(rec);
                    if !self.hold_active() {
                        if let Some((top, _)) = self.band() {
                            self.publish_prefix(rec, top);
                        }
                    }
                    if param == 1049 {
                        self.saved[0] = (self.cursor_row, self.cursor_col, self.pen);
                    }
                    self.saved_primary_spatial = (self.band_rows, self.pinned_bottom, self.max_touched_row);
                    self.saved_primary_glyphs = rec.glyphs.entries().to_vec();
                    self.active = 1;
                    self.modes.set(mode::ALT_SCREEN, true);
                    self.alt=super::layers::Screen::new(rows,cols);
                    self.screen_epoch[1] = rec.glyphs.epoch;
                    self.scroll_top = 0;
                    self.scroll_bot = rows.saturating_sub(1);
                    rec.resize_spatial(cols, rows, rows, spatial_flags::ALT_SCREEN, true);
                    rec.sync_spatial_from(&self.alt, 0, rows);
                } else if !on && self.active != 0 {
                    self.resolve_before_barrier(rec);
                    self.alt=super::layers::Screen::empty(rows,cols);
                    self.active = 0;
                    self.modes.set(mode::ALT_SCREEN, false);
                    let (depth, pinned, max_t) = self.saved_primary_spatial;
                    self.band_rows = depth;
                    self.pinned_bottom = pinned;
                    self.max_touched_row = max_t;
                    if param == 1049 {
                        let (r, c, p) = self.saved[0];
                        self.cursor_row = r.min(rows.saturating_sub(1));
                        self.cursor_col = c.min(cols.saturating_sub(1));
                        self.pen = p;
                    }
                    self.scroll_top = 0;
                    self.scroll_bot = rows.saturating_sub(1);
                    let (h_sp, fl) = match self.band() {
                        Some((_, h)) => (h, if pinned { spatial_flags::PINNED_BOTTOM } else { 0 }),
                        None => (0, 0),
                    };
                    rec.resize_spatial(cols, h_sp, rows, fl, true);
                    self.restore_saved_primary_glyphs(&mut rec.glyphs);
                    self.screen_epoch[0] = rec.glyphs.epoch;
                    if let Some((t, _)) = self.band() {
                        rec.sync_spatial_from(&self.primary, t, h_sp);
                    }
                }
            }
            1000 => {
                self.modes.set(mode::MOUSE_1000, on);
                rec.mouse_mode = self.modes.mouse_mode_byte();
            }
            1002 => {
                self.modes.set(mode::MOUSE_1002, on);
                rec.mouse_mode = self.modes.mouse_mode_byte();
            }
            1003 => {
                self.modes.set(mode::MOUSE_1003, on);
                rec.mouse_mode = self.modes.mouse_mode_byte();
            }
            1004 => self.modes.set(mode::FOCUS_1004, on),
            1006 => {
                self.modes.set(mode::MOUSE_SGR_1006, on);
                rec.mouse_mode = self.modes.mouse_mode_byte();
            }
            2004 => self.modes.set(mode::BRACKETED_PASTE, on),
            2026 => self.on_sync_mode(rec, on),
            _ => {}
        }
    }
}
