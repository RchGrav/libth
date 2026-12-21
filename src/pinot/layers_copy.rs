//! Reusable planar buffer copy helpers for `Screen` and `SpatialState`.

use super::layers::{Screen, SpatialState};

impl Screen {
    /// Copy `src` into `self` reusing existing plane buffers when geometry matches.
    pub fn copy_from(&mut self, src: &Screen) {
        if self.rows != src.rows || self.cols != src.cols {
            *self = src.clone();
            return;
        }
        let cells = self.cells();
        self.wraps.copy_from_slice(&src.wraps);
        for (dl, sl) in self.layers.iter_mut().zip(&src.layers) {
            dl.planes.truncate(sl.planes.len());
            for (p, sp) in sl.planes.iter().enumerate() {
                if let Some(dp) = dl.planes.get_mut(p) {
                    if dp.len() != sp.len() { dp.resize(sp.len(), 0); }
                    dp.copy_from_slice(sp);
                } else {
                    let mut v = vec![0u8; cells.max(sp.len())];
                    v[..sp.len()].copy_from_slice(sp);
                    dl.planes.push(v);
                }
            }
        }
    }

    /// Copy rows `src_start .. src_start + count` into `self[dst_r0 .. dst_r0 + count]`.
    pub fn copy_rows_window(&mut self, src: &Screen, src_start: u16, dst_r0: u16, count: u16) {
        let copy_r = count.min(self.rows.saturating_sub(dst_r0)).min(src.rows.saturating_sub(src_start));
        let (dcols, scols, cells) = (usize::from(self.cols), usize::from(src.cols), self.cells());
        if copy_r == 0 || dcols == 0 || scols == 0 { return; }
        let full_screen = dst_r0 == 0 && copy_r == self.rows;
        let copy_c = dcols.min(scols);
        let (d_off, len) = (usize::from(dst_r0) * dcols, usize::from(copy_r) * dcols);
        for (dl, sl) in self.layers.iter_mut().zip(&src.layers) {
            let sp_len = sl.planes.len();
            if full_screen && dl.planes.len() > sp_len {
                dl.planes.truncate(sp_len);
            } else {
                for dp in dl.planes.iter_mut().skip(sp_len) {
                    if dp.len() >= d_off + len { dp[d_off..d_off + len].fill(0); }
                }
            }
            for (p, sp) in sl.planes.iter().enumerate() {
                let s_off = usize::from(src_start) * scols;
                let s_end = (s_off + usize::from(copy_r) * scols).min(sp.len());
                if s_off >= s_end {
                    if let Some(dp) = dl.planes.get_mut(p) {
                        if dp.len() >= d_off + len { dp[d_off..d_off + len].fill(0); }
                    }
                    continue;
                }
                if dcols == scols {
                    let take = s_end - s_off;
                    let dp = if let Some(d) = dl.planes.get_mut(p) {
                        if d.len() < cells { d.resize(cells, 0); }
                        d
                    } else {
                        dl.planes.push(vec![0u8; cells]);
                        dl.planes.last_mut().unwrap()
                    };
                    dp[d_off..d_off + take].copy_from_slice(&sp[s_off..s_end]);
                    if take < len { dp[d_off + take..d_off + len].fill(0); }
                } else {
                    for r in 0..usize::from(copy_r) {
                        let sr0 = (usize::from(src_start) + r) * scols;
                        let dr0 = (usize::from(dst_r0) + r) * dcols;
                        for c in 0..copy_c {
                            let v = sp.get(sr0 + c).copied().unwrap_or(0);
                            if v != 0 || dl.planes.len() > p {
                                while dl.planes.len() <= p { dl.planes.push(vec![0u8; cells]); }
                                dl.planes[p][dr0 + c] = v;
                            }
                        }
                    }
                }
            }
        }
    }
}

impl SpatialState {
    pub fn copy_from(&mut self, src: &SpatialState) {
        self.term_rows = src.term_rows;
        self.term_cols = src.term_cols;
        self.h_spatial = src.h_spatial;
        self.flags = src.flags;
        self.cursor = src.cursor;
        self.grid.copy_from(&src.grid);
    }
}
