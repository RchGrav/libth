//! Section 3 lazy bit-sliced byte-plane layers, screens, and frames.

pub const L_GLYPH: usize = 0;
pub const L_FG: usize = 1;
pub const L_BG: usize = 2;
pub const L_ATTR: usize = 3;
pub const L_UL_COLOR: usize = 4;
pub const L_LINK: usize = 5;
pub const NUM_LAYERS: usize = 6;
pub const MAX_PLANES: usize = 4;

/// A single cell layer stored as lazy little-endian 8-bit byte planes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layer {
    pub planes: Vec<Vec<u8>>,
}

impl Layer {
    #[inline]
    pub fn plane_count(&self) -> usize {
        self.planes.len()
    }

    #[inline]
    pub fn allocated_bytes(&self) -> usize {
        self.planes.iter().map(Vec::len).sum()
    }

    #[inline]
    pub fn get(&self, idx: usize) -> u32 {
        let mut val = 0u32;
        for (p, plane) in self.planes.iter().enumerate() {
            if let Some(&b) = plane.get(idx) {
                val |= u32::from(b) << (p * 8);
            }
        }
        val
    }

    /// Write `value` at `idx` across `cells` total cells, allocating planes lazily.
    #[inline]
    pub fn set(&mut self, cells: usize, idx: usize, value: u32) {
        let needed = if value == 0 {
            0
        } else {
            ((32 - value.leading_zeros()) as usize).div_ceil(8)
        };
        if needed > self.planes.len() {
            self.planes.resize_with(needed, || vec![0u8; cells]);
        }
        for (p, plane) in self.planes.iter_mut().enumerate() {
            if plane.len() < cells {
                plane.resize(cells, 0);
            }
            plane[idx] = ((value >> (p * 8)) & 0xff) as u8;
        }
    }

    /// Drop trailing all-zero planes (including plane 0 if entire layer is zero).
    pub fn reclaim_zero_planes(&mut self) {
        while let Some(last) = self.planes.last() {
            if last.iter().all(|&b| b == 0) {
                self.planes.pop();
            } else {
                break;
            }
        }
    }

    /// Drop trailing all-zero upper planes (`p >= 1`), keeping plane 0 if allocated.
    pub fn reclaim_upper_planes(&mut self) {
        while self.planes.len() > 1 {
            if self.planes.last().is_some_and(|p| p.iter().all(|&b| b == 0)) {
                self.planes.pop();
            } else {
                break;
            }
        }
    }

    pub fn fill_range(&mut self, cells: usize, start: usize, end: usize, value: u32) {
        if value == 0 && self.planes.is_empty() {
            return;
        }
        if value != 0 {
            let needed = ((32 - value.leading_zeros()) as usize).div_ceil(8);
            if needed > self.planes.len() {
                self.planes.resize_with(needed, || vec![0u8; cells]);
            }
        }
        let hi = end.min(cells);
        for (p, plane) in self.planes.iter_mut().enumerate() {
            if plane.len() < cells {
                plane.resize(cells, 0);
            }
            let b = ((value >> (p * 8)) & 0xff) as u8;
            if start < hi {
                plane[start..hi].fill(b);
            }
        }
    }

    /// Shift rows `top..=bot` by `k` (`k > 0` upward, `k < 0` downward), zeroing vacated rows.
    pub fn shift_rows(&mut self, cols: usize, top: usize, bot: usize, k: i32) {
        if k == 0 || cols == 0 || self.planes.is_empty() {
            return;
        }
        let span = bot - top + 1;
        let abs_k = (k.unsigned_abs() as usize).min(span);
        let start = top * cols;
        let end = (bot + 1) * cols;
        let dist = abs_k * cols;
        for plane in &mut self.planes {
            if plane.len() < end {
                continue;
            }
            if k > 0 {
                plane.copy_within(start + dist..end, start);
                plane[end - dist..end].fill(0);
            } else {
                plane.copy_within(start..end - dist, start + dist);
                plane[start..start + dist].fill(0);
            }
        }
    }

    /// Max encoded value currently stored in this layer.
    pub fn max_value(&self) -> u32 {
        let Some(top) = self.planes.len().checked_sub(1) else {
            return 0;
        };
        let mut max_v = 0u32;
        for i in 0..self.planes[0].len() {
            let v = self.get(i);
            if v > max_v {
                max_v = v;
            }
            let _ = top;
        }
        max_v
    }
}

/// One screen grid (primary or alternate) with 6 lazy layers and wrap flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub rows: u16,
    pub cols: u16,
    pub layers: [Layer; NUM_LAYERS],
    pub wraps: Vec<bool>,
}

impl Screen {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows,
            cols,
            layers: std::array::from_fn(|_| Layer::default()),
            wraps: vec![false; usize::from(rows)],
        }
    }

    #[inline]
    pub fn cells(&self) -> usize {
        usize::from(self.rows) * usize::from(self.cols)
    }

    #[inline]
    pub fn idx(&self, row: u16, col: u16) -> usize {
        usize::from(row) * usize::from(self.cols) + usize::from(col)
    }

    #[inline]
    pub fn get_cell(&self, row: u16, col: u16) -> [u32; NUM_LAYERS] {
        let i = self.idx(row, col);
        std::array::from_fn(|l| self.layers[l].get(i))
    }

    #[inline]
    pub fn set_cell(&mut self, row: u16, col: u16, vals: [u32; NUM_LAYERS]) {
        let cells = self.cells();
        let i = self.idx(row, col);
        for (layer, &val) in self.layers.iter_mut().zip(&vals) {
            if val != 0 || !layer.planes.is_empty() {
                layer.set(cells, i, val);
            }
        }
    }

    pub fn fill_row_range(&mut self, row: u16, c0: u16, c1: u16, vals: [u32; NUM_LAYERS]) {
        let cells = self.cells();
        let start = self.idx(row, c0);
        let end = self.idx(row, c1.min(self.cols));
        for (layer, &val) in self.layers.iter_mut().zip(&vals) {
            layer.fill_range(cells, start, end, val);
        }
    }

    pub fn clear(&mut self) {
        self.layers = std::array::from_fn(|_| Layer::default());
        self.wraps.fill(false);
    }

    pub fn clear_with_bg(&mut self, bg: u32) {
        let cells = self.cells();
        self.layers = std::array::from_fn(|_| Layer::default());
        if bg != 0 {
            self.layers[L_BG].fill_range(cells, 0, cells, bg);
        }
        self.wraps.fill(false);
    }

    pub fn reclaim_upper_planes(&mut self) {
        for layer in &mut self.layers {
            layer.reclaim_upper_planes();
        }
    }

    pub fn reclaim_zero_planes(&mut self) {
        for layer in &mut self.layers {
            layer.reclaim_zero_planes();
        }
    }

    /// Shift rows `top..=bot` by `k` (`k > 0` up, `k < 0` down).
    pub fn shift_rows(&mut self, top: u16, bot: u16, k: i32) {
        let cols = usize::from(self.cols);
        let (t, b) = (usize::from(top), usize::from(bot));
        if k == 0 || t > b || b >= usize::from(self.rows) {
            return;
        }
        for layer in &mut self.layers {
            layer.shift_rows(cols, t, b, k);
        }
        let span = b - t + 1;
        let abs_k = (k.unsigned_abs() as usize).min(span);
        if abs_k >= span {
            self.wraps[t..=b].fill(false);
        } else if k > 0 {
            self.wraps.copy_within(t + abs_k..=b, t);
            self.wraps[b + 1 - abs_k..=b].fill(false);
        } else {
            self.wraps.copy_within(t..=b - abs_k, t + abs_k);
            self.wraps[t..t + abs_k].fill(false);
        }
    }

    /// FNV-1a 64-bit fingerprint of all 6 layers on `row` (for Hybrid-Composer correlation).
    pub fn row_hash64(&self, row: u16) -> u64 {
        let cols = usize::from(self.cols);
        let start = usize::from(row) * cols;
        let end = start + cols;
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for (li, layer) in self.layers.iter().enumerate() {
            if layer.planes.is_empty() {
                continue;
            }
            h ^= li as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
            for (pi, plane) in layer.planes.iter().enumerate() {
                if plane.len() < end {
                    continue;
                }
                let slice = &plane[start..end];
                if slice.iter().all(|&b| b == 0) {
                    continue;
                }
                h ^= pi as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
                for &b in slice {
                    h ^= u64::from(b);
                    h = h.wrapping_mul(0x0100_0000_01b3);
                }
            }
        }
        h
    }

    /// True if every cell on `row` is completely blank across all 6 layers.
    pub fn row_is_blank(&self, row: u16) -> bool {
        let cols = usize::from(self.cols);
        let start = usize::from(row) * cols;
        let end = start + cols;
        for layer in &self.layers {
            for plane in &layer.planes {
                if plane.len() >= end && plane[start..end].iter().any(|&b| b != 0) {
                    return false;
                }
            }
        }
        true
    }

    /// Ensure plane `p` exists in `layer` and return a mutable slice of length `cells`.
    pub fn plane_mut(&mut self, layer: usize, plane: usize) -> &mut [u8] {
        let cells = self.cells();
        if self.layers[layer].planes.len() <= plane {
            self.layers[layer].planes.resize_with(plane + 1, || vec![0u8; cells]);
        }
        if self.layers[layer].planes[plane].len() < cells {
            self.layers[layer].planes[plane].resize(cells, 0);
        }
        &mut self.layers[layer].planes[plane][..cells]
    }

    /// Read plane `p` if allocated.
    pub fn plane(&self, layer: usize, plane: usize) -> Option<&[u8]> {
        self.layers[layer].planes.get(plane).map(Vec::as_slice)
    }

    /// Extract one row as compact per-layer vectors.
    pub fn extract_row(&self, row: u16) -> RowData {
        let cols = usize::from(self.cols);
        let start = usize::from(row) * cols;
        let end = start + cols;
        let layers = std::array::from_fn(|l| {
            let mut vals = Vec::new();
            if !self.layers[l].planes.is_empty() {
                vals.reserve(cols);
                for idx in start..end {
                    vals.push(self.layers[l].get(idx));
                }
                if vals.iter().all(|&v| v == 0) {
                    vals.clear();
                }
            }
            vals
        });
        RowData {
            cols: self.cols,
            layers,
            wrapped: self.wraps.get(usize::from(row)).copied().unwrap_or(false),
        }
    }

    /// Write a `RowData` back into `row`.
    pub fn write_row(&mut self, row: u16, data: &RowData) {
        let cols = usize::from(self.cols);
        let cells = self.cells();
        let copy_cols = cols.min(usize::from(data.cols));
        let start = usize::from(row) * cols;
        for l in 0..NUM_LAYERS {
            let src = &data.layers[l];
            if src.is_empty() && self.layers[l].planes.is_empty() {
                continue;
            }
            for c in 0..cols {
                let v = if c < copy_cols {
                    src.get(c).copied().unwrap_or(0)
                } else {
                    0
                };
                if v != 0 || !self.layers[l].planes.is_empty() {
                    self.layers[l].set(cells, start + c, v);
                }
            }
        }
        if let Some(w) = self.wraps.get_mut(usize::from(row)) {
            *w = data.wrapped;
        }
    }
}

/// Extracted row snapshot used by `PRIMARY_HISTORY`, `REGION_EVICT`, and backward `Unshift`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowData {
    pub cols: u16,
    pub layers: [Vec<u32>; NUM_LAYERS],
    pub wrapped: bool,
}

impl RowData {
    pub fn blank(cols: u16) -> Self {
        Self {
            cols,
            layers: std::array::from_fn(|_| Vec::new()),
            wrapped: false,
        }
    }

    pub fn glyph_at(&self, col: usize) -> u32 {
        self.layers[L_GLYPH].get(col).copied().unwrap_or(0)
    }
}

/// Dual-screen terminal frame state (primary + alternate + cursor).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameState {
    pub screens: [Screen; 2],
    pub active: u8,
    pub cursor_row: u16,
    pub cursor_col: u16,
    /// bit 0: visible, bit 1: blink, bits 2..=3: shape.
    pub cursor_flags: u8,
}

impl FrameState {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            screens: [Screen::new(rows, cols), Screen::new(rows, cols)],
            active: 0,
            cursor_row: 0,
            cursor_col: 0,
            cursor_flags: 1,
        }
    }

    #[inline]
    pub fn rows(&self) -> u16 {
        self.screens[0].rows
    }

    #[inline]
    pub fn cols(&self) -> u16 {
        self.screens[0].cols
    }

    #[inline]
    pub fn current(&self) -> &Screen {
        &self.screens[usize::from(self.active & 1)]
    }

    #[inline]
    pub fn current_mut(&mut self) -> &mut Screen {
        &mut self.screens[usize::from(self.active & 1)]
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.screens = [Screen::new(rows, cols), Screen::new(rows, cols)];
        self.cursor_row = self.cursor_row.min(rows.saturating_sub(1));
        self.cursor_col = self.cursor_col.min(cols.saturating_sub(1));
    }

    pub fn reclaim_upper_planes(&mut self) {
        self.screens[0].reclaim_upper_planes();
        self.screens[1].reclaim_upper_planes();
    }
}
