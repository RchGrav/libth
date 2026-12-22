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

/// Compare equal-size byte planes. Skip equal blocks before locating the
/// exact first and last changed cell. No scratch plane for a no-op.
pub(super) fn changed_span(a: &[u8], b: &[u8]) -> Option<std::ops::Range<usize>> {
    debug_assert_eq!(a.len(), b.len());
    if a == b { return None; }
    let mut lo = 0;
    let mut hi = a.len();
    while lo + 256 <= hi && a[lo..lo + 256] == b[lo..lo + 256] { lo += 256; }
    while hi >= lo + 256 && a[hi - 256..hi] == b[hi - 256..hi] { hi -= 256; }
    while a[lo] == b[lo] { lo += 1; }
    while a[hi - 1] == b[hi - 1] { hi -= 1; }
    Some(lo..hi)
}

impl Screen {
    /// Apply a full-width VT band. Missing planes are zero, including
    /// when the last colored or high-glyph cell has just been erased.
    pub(super) fn sync_band(&mut self, src: &Screen, top: u16, height: u16) -> Option<(usize, usize)> {
        if self.cols != src.cols || self.rows != height || top.saturating_add(height) > src.rows
            || src.layers.iter().flat_map(|l| &l.planes).any(|p| p.len() < src.cells())
            || self.layers.iter().flat_map(|l| &l.planes).any(|p| p.len() < self.cells())
        {
            self.copy_rows_from(src, top, height);
            return Some((0, self.cells()));
        }
        let n = self.cells();
        let off = src.idx(top, 0);
        let (mut low, mut high) = (n, 0);
        for (dst, from) in self.layers.iter_mut().zip(&src.layers) {
            for p in 0..from.planes.len().max(dst.planes.len()) {
                let old = dst.planes.get(p).map(|v| &v[..n]);
                let new = from.planes.get(p).map(|v| &v[off..off+n]);
                let span = match (old, new) {
                    (Some(a), Some(b)) => changed_span(a, b),
                    (Some(v), None) | (None, Some(v)) => v.iter().position(|&b| b != 0)
                        .map(|i| i..v.iter().rposition(|&b| b != 0).unwrap() + 1),
                    _ => None,
                };
                let Some(span) = span else { continue };
                low = low.min(span.start);
                high = high.max(span.end);
                if p >= dst.planes.len() { dst.planes.resize_with(p + 1, || vec![0; n]); }
                let out = &mut dst.planes[p][span.clone()];
                if let Some(bytes) = new { out.copy_from_slice(&bytes[span]); }
                else { out.fill(0); }
            }
            dst.planes.truncate(from.planes.len());
        }
        (low < high).then_some((low, high))
    }
}
