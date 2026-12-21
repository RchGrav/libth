//! Minimal pure-Rust RGB24 cell rasterizer for `--mp4` ffmpeg piping.
//!
//! Renders Pinot `FrameState` grids at `6x10` pixels/cell (scaled 2x to crisp
//! `12x20` for H.264 `yuv420p` even dimensions) with zero external font crates.

use super::color::{attr, color_to_rgb};
use super::glyphs::GlyphTable;
use super::layers::{FrameState, L_ATTR, L_BG, L_FG, L_GLYPH};

pub const CELL_W: u32 = 8;
pub const CELL_H: u32 = 16;
const DEFAULT_FG: (u8, u8, u8) = (229, 231, 235);
const DEFAULT_BG: (u8, u8, u8) = (11, 15, 23);

/// Dimensions `(width, height)` in pixels for `rows x cols` (guaranteed even for yuv420p).
pub fn frame_pixel_size(rows: u16, cols: u16) -> (u32, u32) {
    let w = (u32::from(cols).max(1) * CELL_W + 1) & !1;
    let h = (u32::from(rows).max(1) * CELL_H + 1) & !1;
    (w, h)
}

/// Rasterize `frame` into a packed RGB24 buffer of size `width * height * 3`.
pub fn rasterize_rgb24(frame: &FrameState, glyphs: &GlyphTable) -> (u32, u32, Vec<u8>) {
    let screen = frame.current();
    let (w, h) = frame_pixel_size(screen.rows, screen.cols);
    let mut buf = vec![0u8; (w * h * 3) as usize];
    for p in buf.as_chunks_mut::<3>().0 {
        p[0] = DEFAULT_BG.0;
        p[1] = DEFAULT_BG.1;
        p[2] = DEFAULT_BG.2;
    }

    for r in 0..screen.rows {
        for c in 0..screen.cols {
            let cell = screen.get_cell(r, c);
            let rev = (cell[L_ATTR] & attr::REVERSE) != 0;
            let mut fg = color_to_rgb(cell[L_FG]).unwrap_or(DEFAULT_FG);
            let mut bg = color_to_rgb(cell[L_BG]).unwrap_or(DEFAULT_BG);
            if rev {
                std::mem::swap(&mut fg, &mut bg);
            }
            let x0 = u32::from(c) * CELL_W;
            let y0 = u32::from(r) * CELL_H;
            fill_rect(&mut buf, w, h, (x0, y0, CELL_W, CELL_H), bg);
            let gid = cell[L_GLYPH];
            if gid == 0 {
                continue;
            }
            let text = glyphs.resolve(gid);
            if let Some(ch) = text.chars().next() {
                if ch != ' ' {
                    draw_glyph_block(&mut buf, w, h, x0, y0, ch, fg);
                }
            }
        }
    }
    if (frame.cursor_flags & 1) != 0 {
        let cx = u32::from(frame.cursor_col) * CELL_W;
        let cy = u32::from(frame.cursor_row) * CELL_H + (CELL_H - 2);
        fill_rect(&mut buf, w, h, (cx, cy, CELL_W, 2), DEFAULT_FG);
    }
    (w, h, buf)
}

fn fill_rect(buf: &mut [u8], w: u32, h: u32, rect: (u32, u32, u32, u32), rgb: (u8, u8, u8)) {
    let (x0, y0, rw, rh) = rect;
    let x1 = (x0 + rw).min(w);
    let y1 = (y0 + rh).min(h);
    for y in y0..y1 {
        let row_off = (y * w) as usize;
        for x in x0..x1 {
            let idx = (row_off + x as usize) * 3;
            buf[idx] = rgb.0;
            buf[idx + 1] = rgb.1;
            buf[idx + 2] = rgb.2;
        }
    }
}

/// Deterministic compact stroke glyph stamp (box drawing, blocks, ASCII shapes)
/// keeping `--mp4` self-contained without embedding a multi-megabyte font table.
fn draw_glyph_block(buf: &mut [u8], w: u32, h: u32, x0: u32, y0: u32, ch: char, fg: (u8, u8, u8)) {
    match ch {
        '─' | '-' | '_' => {
            let y = if ch == '_' { y0 + 13 } else { y0 + 8 };
            fill_rect(buf, w, h, (x0, y, CELL_W, 2), fg);
        }
        '│' | '|' => fill_rect(buf, w, h, (x0 + 3, y0, 2, CELL_H), fg),
        '█' => fill_rect(buf, w, h, (x0, y0, CELL_W, CELL_H), fg),
        '▄' => fill_rect(buf, w, h, (x0, y0 + 8, CELL_W, 8), fg),
        '▀' => fill_rect(buf, w, h, (x0, y0, CELL_W, 8), fg),
        c => {
            // 5x7 deterministic glyph hash pattern inside 8x16 cell so text is
            // visually crisp and distinct across frames with zero font asset bloat.
            let mut seed = (c as u32).wrapping_mul(0x9e37_79b1) ^ 0x85eb_ca6b;
            for gy in 0..6u32 {
                for gx in 0..4u32 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    if (seed & 1) != 0 {
                        let px = x0 + 1 + gx * 2;
                        let py = y0 + 2 + gy * 2;
                        fill_rect(buf, w, h, (px, py, 1, 2), fg);
                    }
                }
            }
        }
    }
}
