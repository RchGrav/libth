//! The terminal stores a byte per palette channel. Presence bits
//! distinguish the default from all 256 possible indices.
use super::Feed;
use th::rec::recorder::CellIn;
use vte::Params;

const UNDERLINE_SHIFT: u16 = 8;

fn color_indexed(i: u8) -> u16 {
    1 + u16::from(i)
}
fn color_rgb(r: u8, g: u8, b: u8) -> u16 {
    th::rec::color_rgb(r, g, b) as u16
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Cell {
    pub len: u8,
    pub text: [u8; 15],
    colors: [u8; 3],
    present: u8,
    attr: u16,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Pen {
    pub fg: u16,
    pub bg: u16,
    pub attr: u16,
    pub underline_color: u16,
}

impl Cell {
    pub(super) fn new(pen: Pen, width: u16, text: &[u8]) -> Self {
        let palette = [pen.fg, pen.bg, pen.underline_color];
        let mut cell = Self {
            colors: palette.map(|v| v.saturating_sub(1) as u8),
            present: u8::from(pen.fg != 0)
                | u8::from(pen.bg != 0) << 1
                | u8::from(pen.underline_color != 0) << 2,
            attr: pen.attr | width << 12,
            len: text.len() as u8,
            ..Default::default()
        };
        cell.text[..text.len()].copy_from_slice(text);
        cell
    }
    pub(super) fn input(&self) -> CellIn<'_> {
        let color = |i: usize| {
            if self.present & (1 << i) == 0 {
                0
            } else {
                1 + u32::from(self.colors[i])
            }
        };
        CellIn {
            text: &self.text[..usize::from(self.len)],
            fg: color(0),
            bg: color(1),
            underline_color: color(2),
            attr: u32::from(self.attr),
            link: 0,
        }
    }
}

impl Feed<'_> {
    pub(super) fn style(&mut self, params: &Params) {
        let groups: Vec<&[u16]> = params.iter().collect();
        let pen = &mut self.term.pen;
        let mut i = 0;
        // A color after 38, 48 or 58: `5;n` or `2;r;g;b`, with ; or : between.
        let color = |i: &mut usize| -> Option<u16> {
            let own = groups[*i];
            let rest: Vec<u16> = if own.len() > 1 {
                own[1..].to_vec()
            } else {
                let rest: Vec<u16> = groups[*i + 1..].iter().take(4).map(|g| g[0]).collect();
                *i += match rest.first() {
                    Some(5) => 2,
                    Some(2) => 4,
                    _ => 0,
                };
                rest
            };
            match rest.as_slice() {
                [5, n, ..] => Some(color_indexed(*n as u8)),
                [2, rgb @ ..] if rgb.len() >= 3 => {
                    let rgb = &rgb[rgb.len() - 3..];
                    Some(color_rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8))
                }
                _ => None,
            }
        };
        while i < groups.len() {
            let code = groups[i][0];
            let flag = |n: u16| {
                1u16 << [1, 2, 3, 5, 7, 8, 9]
                    .iter()
                    .position(|&c| c == n)
                    .expect("a flag code")
            };
            match code {
                0 => *pen = Pen::default(),
                1 | 2 | 3 | 5 | 7 | 8 | 9 => pen.attr |= flag(code),
                4 => {
                    let kind = groups[i].get(1).copied().unwrap_or(1).min(5);
                    pen.attr = pen.attr & !(7 << UNDERLINE_SHIFT) | kind << UNDERLINE_SHIFT;
                }
                21 => pen.attr = pen.attr & !(7 << UNDERLINE_SHIFT) | 2 << UNDERLINE_SHIFT,
                22 => pen.attr &= !3,
                23 | 25 | 27 | 28 | 29 => pen.attr &= !flag(code - 20),
                24 => pen.attr &= !(7 << UNDERLINE_SHIFT),
                53 => pen.attr |= 128,
                55 => pen.attr &= !128,
                30..=37 => pen.fg = color_indexed((code - 30) as u8),
                40..=47 => pen.bg = color_indexed((code - 40) as u8),
                90..=97 => pen.fg = color_indexed((code - 90 + 8) as u8),
                100..=107 => pen.bg = color_indexed((code - 100 + 8) as u8),
                38 => pen.fg = color(&mut i).unwrap_or(pen.fg),
                48 => pen.bg = color(&mut i).unwrap_or(pen.bg),
                58 => pen.underline_color = color(&mut i).unwrap_or(pen.underline_color),
                39 => pen.fg = 0,
                49 => pen.bg = 0,
                59 => pen.underline_color = 0,
                _ => {}
            }
            i += 1;
        }
    }
}
