//! Soft-wrap projection for sized primary-buffer snapshots.
use crate::pinot::{
    color::attr,
    compose::{compose_viewport, ComposedView, LogicalView},
    glyphs::GlyphTable,
    layers::Screen,
    logical::{LineRecord, LogicalArena},
    player::PinotPlayer,
    BEAT_NS,
};
use crate::Result;
use std::collections::HashMap;

struct Overlay<'a> {
    base: &'a LogicalArena,
    lines: &'a HashMap<usize, LineRecord>,
}

impl LogicalView for Overlay<'_> {
    fn line_at(&self, id: usize) -> Option<&LineRecord> {
        self.lines.get(&id).or_else(|| self.base.lines.get(id))
    }
}

impl super::native::Native {
    pub fn seek_step(&mut self, time: u64, op: u64) -> Result<()> {
        if op == 0 {
            return self.seek(time, false);
        }
        self.ensure_time(time)?;
        let beat = time.saturating_sub(self.origin) / BEAT_NS;
        self.reset_for_unwind();
        self.player.seek_beat_step(beat, op)?;
        self.set_native_picture();
        Ok(())
    }

    pub fn focus_line(&mut self, line: u64, d: Option<(u32, u32)>) -> Result<()> {
        let line = line.saturating_sub(self.line_base());
        if line > 0
            && (line as usize) <= self.player.logical_head as usize
            && !self.player.spatial.alt_screen()
        {
            let (vh, vw) = self.geometry(d)?;
            let limit = self.index(vh, vw)?;
            if let Some(&off) = self.offsets.get((line as usize) - 1) {
                if limit > off {
                    self.player.scroll_up = limit
                        .saturating_sub(off.saturating_sub(usize::from(vh) / 2))
                        .min(limit);
                }
            }
        }
        Ok(())
    }
}

pub(super) fn compose_wrapped(
    p: &mut PinotPlayer,
    w: u16,
    h: u16,
    wrapped: &mut [bool],
) -> ComposedView {
    let base = if p.active_thalt == 0 {
        &p.archive.logical
    } else {
        p.archive
            .alts
            .get((p.active_thalt - 1) as usize)
            .unwrap_or(&p.archive.logical)
    };
    let view = Overlay {
        base,
        lines: &p.line_overlay,
    };
    let mut proj = compose_viewport(
        &view,
        p.logical_head,
        p.logical_tail_bytes,
        &p.spatial,
        &mut p.glyphs,
        w,
        h,
        p.scroll_up,
        0,
    );
    let start_y = proj.y_spatial.min(h);
    wrap_spatial_into(&mut proj.screen, &p.spatial.grid, &p.glyphs, start_y, wrapped);
    proj.cursor_row = proj.cursor_row.min(h.saturating_sub(1));
    proj.cursor_col = proj.cursor_col.min(w.saturating_sub(1));
    proj
}

pub(super) fn wrap_spatial_into(
    dst: &mut Screen,
    src: &Screen,
    glyphs: &GlyphTable,
    start_y: u16,
    wrapped: &mut [bool],
) {
    let h = dst.rows;
    let w = dst.cols;
    let mut dst_y = start_y as usize;
    for sy in 0..src.rows {
        if dst_y >= h as usize {
            break;
        }
        // Trim trailing default blank cells so wrapped rows don't emit empty continuations.
        let mut active_end = src.cols as usize;
        while active_end > 0 {
            let cell = src.get_cell(sy, (active_end - 1) as u16);
            let blank = cell[0] == 0
                || (glyphs.resolve(cell[0]) == " " && cell[2] == 0 && cell[3] == 0 && cell[5] == 0);
            if blank {
                active_end -= 1;
            } else {
                break;
            }
        }
        for x in 0..w {
            dst.set_cell(dst_y as u16, x, [0; 6]);
        }
        let mut dst_x = 0usize;
        let mut col = 0usize;
        while col < active_end {
            let cell = src.get_cell(sy, col as u16);
            let is_wide_lead = (cell[3] & attr::WIDE_LEAD) != 0 && col + 1 < active_end;
            let cw = if is_wide_lead { 2 } else { 1 };
            if dst_x > 0 && dst_x + cw > w as usize {
                if dst_y < wrapped.len() {
                    wrapped[dst_y] = true;
                }
                dst_y += 1;
                if dst_y >= h as usize {
                    break;
                }
                for x in 0..w {
                    dst.set_cell(dst_y as u16, x, [0; 6]);
                }
                dst_x = 0;
            }
            if is_wide_lead && w < 2 {
                col += 2;
                continue;
            }
            dst.set_cell(dst_y as u16, dst_x as u16, cell);
            if is_wide_lead {
                let trail = src.get_cell(sy, (col + 1) as u16);
                dst.set_cell(dst_y as u16, (dst_x + 1) as u16, trail);
                dst_x += 2;
                col += 2;
            } else {
                dst_x += 1;
                col += 1;
            }
        }
        dst_y += 1;
    }
    while dst_y < h as usize {
        for x in 0..w {
            dst.set_cell(dst_y as u16, x, [0; 6]);
        }
        dst_y += 1;
    }
}
