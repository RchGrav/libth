//! Pointer trajectory sampling helper split out of `ffi_rec/native.rs`.

use super::mouse::th_play_mouse_sample;
use super::native::Native;
use crate::pinot::mouse_spline::project_y;

impl Native {
    pub(super) fn mouse(&self, time: u64) -> th_play_mouse_sample {
        if self.position.is_some()
            && ((self.player.mouse_mode & 7) == 0 || self.player.scroll_up > 0)
        {
            return th_play_mouse_sample::default();
        }
        let s = self.mouse.sample(time.saturating_sub(self.origin));
        if !s.valid {
            return th_play_mouse_sample::default();
        }
        let (p, sp) = (&self.player, &self.player.spatial);
        let (view_rows, y_sp, sp_src_top, r_wrapped) = if let Some(f) = &self.picture {
            let h = self.geometry(self.dims).map_or(f.screen.rows, |(r, _)| r);
            if p.scroll_up > 0 {
                let total = self.offsets.last().copied().unwrap_or(f.r_wrapped) + self.trailing_row();
                if sp.pinned_bottom() {
                    (h, h.saturating_sub(sp.h_spatial), sp.h_spatial.saturating_sub(h), total)
                } else {
                    let col_total = total + usize::from(sp.h_spatial);
                    let v_end = col_total.saturating_sub(p.scroll_up.min(self.limit));
                    let v_start = if col_total <= usize::from(h) {
                        0
                    } else {
                        v_end.saturating_sub(usize::from(h))
                    };
                    (
                        h,
                        v_end.min(total).saturating_sub(v_start.min(total)) as u16,
                        v_start.saturating_sub(total) as u16,
                        total,
                    )
                }
            } else if h == f.screen.rows {
                (h, f.y_spatial, if sp.alt_screen() { 0 } else { sp.h_spatial.saturating_sub(h) }, f.r_wrapped)
            } else if sp.pinned_bottom() {
                (h, h.saturating_sub(sp.h_spatial), sp.h_spatial.saturating_sub(h), f.r_wrapped)
            } else {
                let v_start = (f.r_wrapped + usize::from(sp.h_spatial)).saturating_sub(usize::from(h));
                (h, f.r_wrapped.saturating_sub(v_start) as u16, v_start.saturating_sub(f.r_wrapped) as u16, f.r_wrapped)
            }
        } else {
            (sp.term_rows, sp.term_rows.saturating_sub(sp.h_spatial), 0, 0)
        };
        let py = project_y(
            s.y,
            sp.flags,
            sp.h_spatial,
            sp.term_rows,
            view_rows,
            y_sp,
            sp_src_top,
            r_wrapped,
            p.scroll_up,
        );
        let in_view = py >= 0.0 && (view_rows == 0 || py < f64::from(view_rows));
        th_play_mouse_sample {
            x: s.x,
            y: py,
            since_discrete_sec: s.since_discrete_sec,
            col: s.col,
            row: if py <= 0.0 {
                0
            } else {
                py.floor().min(65535.0) as u16
            },
            valid: u8::from(in_view),
            held: s.held,
            mods: s.mods,
            last_ctrl: s.last_ctrl,
        }
    }
}
