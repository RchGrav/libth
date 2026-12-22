use super::layers::{Screen, SpatialState};
impl Screen {
    pub fn copy_from(&mut self, src: &Screen) {
        self.origin = src.origin;
        self.rows = src.rows;
        self.cols = src.cols;
        self.data.clone_from(&src.data);
        self.wraps.clone_from(&src.wraps);
    }
    pub fn copy_rows_window(&mut self, src: &Screen, src_start: u16, dst_r0: u16, count: u16) {
        let width = usize::from(self.cols.min(src.cols));
        for row in 0..count
            .min(self.rows.saturating_sub(dst_r0))
            .min(src.rows.saturating_sub(src_start))
        {
            let a = self.idx(dst_r0 + row, 0);
            if !src.contains(src_start + row) {
                self.data[a..a + width].fill([0; 6]);
                continue;
            }
            let b = src.idx(src_start + row, 0);
            self.data[a..a + width].copy_from_slice(&src.data[b..b + width]);
            self.wraps[usize::from(dst_r0 + row)] = src.wraps[usize::from(src_start + row)];
        }
    }
    /// Compare one cell at a time and report the half-open extent of real edits.
    pub(super) fn sync_band(
        &mut self,
        src: &Screen,
        top: u16,
        height: u16,
        range: std::ops::Range<usize>,
    ) -> Option<(usize, usize)> {
        if self.cols != src.cols || self.rows != height || height > src.rows.saturating_sub(top) {
            self.copy_rows_from(src, top, height);
            return Some((0, self.cells()));
        }
        if src.origin > top || src.end() < top + height {
            let mut span = None;
            for r in 0..height {
                for c in 0..self.cols {
                    let new = src.get_cell(top + r, c);
                    let i = self.idx(r, c);
                    if self.data[i] != new {
                        self.data[i] = new;
                        span.get_or_insert((i, i + 1)).1 = i + 1;
                    }
                }
            }
            return span;
        }
        let off = src.idx(top, 0);
        let (mut low, mut high) = (self.cells(), 0);
        for i in range {
            let dst = &mut self.data[i];
            let new = &src.data[off + i];
            if *dst != *new {
                low = low.min(i);
                high = i + 1;
                *dst = *new;
            }
        }
        (high > 0).then_some((low, high))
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

// The primary VT has addressable terminal rows but only its editable
// interval needs cells. Recorded spatial grids always start at zero.
impl Screen {
    pub(super) fn empty(rows: u16, cols: u16) -> Self {
        Self {
            rows,
            cols,
            origin: 0,
            data: vec![],
            wraps: vec![false; usize::from(rows)],
        }
    }
    pub(super) fn end(&self) -> u16 {
        self.origin + (self.data.len() / usize::from(self.cols.max(1))) as u16
    }
    pub(super) fn contains(&self, row: u16) -> bool {
        row >= self.origin && row < self.end()
    }
    pub(super) fn retain_band(&mut self, top: u16, end: u16) {
        if top == self.origin && end == self.end() {
            return;
        }
        let width = usize::from(self.cols);
        let old_end = self.end();
        let a = top.max(self.origin);
        let b = end.min(old_end);
        let n = usize::from(end - top) * width;
        if n == 0 {
            self.data = Vec::new();
        } else if self.origin == top && end > old_end {
            // A clear/redraw may grow one physical line at a time. Preserve
            // the existing prefix in the same allocation as the band grows.
            self.data.resize(n, [0; 6]);
        } else if n == self.data.len() {
            if a < b {
                let src = usize::from(a - self.origin) * width;
                let dst = usize::from(a - top) * width;
                let count = usize::from(b - a) * width;
                self.data.copy_within(src..src + count, dst);
                self.data[..dst].fill([0; 6]);
                self.data[dst + count..].fill([0; 6]);
            } else {
                self.data.fill([0; 6]);
            }
        } else {
            let mut next = vec![[0; 6]; n];
            if a < b {
                let src = usize::from(a - self.origin) * width;
                let dst = usize::from(a - top) * width;
                let count = usize::from(b - a) * width;
                next[dst..dst + count].copy_from_slice(&self.data[src..src + count]);
            }
            self.data = next;
        }
        self.origin = top;
    }
    pub(super) fn include(&mut self, top: u16, end: u16) {
        if self.data.is_empty() {
            self.retain_band(top, end)
        } else if top < self.origin || end > self.end() {
            self.retain_band(top.min(self.origin), end.max(self.end()));
        }
    }
}
