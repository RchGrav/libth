//! Section 2.3 lazy 6-layer bit-sliced byte-plane `Screen`, `CursorState`,
//! and `SpatialState` sized strictly to `(W_rec, H_spatial)` (`0 B` when `H_spatial == 0`).

pub const L_GLYPH: usize = 0;
pub const L_FG: usize = 1;
pub const L_BG: usize = 2;
pub const L_ATTR: usize = 3;
pub const L_UL_COLOR: usize = 4;
pub const L_LINK: usize = 5;
pub const NUM_LAYERS: usize = 6;
pub const MAX_PLANES: usize = 4;

/// Bitflags for `SpatialState::flags` and `SPATIAL_RESIZE`.
pub mod spatial_flags {
    /// Pure spatial mode (`?1049h` / `?47h` / `?1047h`): `LOGICAL_ARENA` frozen.
    pub const ALT_SCREEN: u8 = 1 << 0;
    /// Explicit `DECSTBM` (`CSI 1 ; H r`): `R_spatial` pinned to viewport bottom.
    pub const PINNED_BOTTOM: u8 = 1 << 1;
}

/// Reflow-safe cursor state carrying a 1-bit domain tag (`0` = logical, `1` = spatial).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorState {
    Logical { byte_offset: u32, flags: u8 },
    Spatial { row: u16, col: u16, flags: u8 },
}

impl Default for CursorState {
    fn default() -> Self {
        Self::Logical { byte_offset: 0, flags: 1 }
    }
}

impl CursorState {
    /// Low 32 bits hold a logical byte offset or row:column (16 bits each).
    /// The high byte is the same domain and flags as the keyframe cursor.
    pub fn packed(self) -> u64 {
        let value = match self {
            Self::Logical { byte_offset, .. } => u64::from(byte_offset),
            Self::Spatial { row, col, .. } => (1 << 39) | (u64::from(row) << 16) | u64::from(col),
        };
        value | (u64::from(self.flags() & 0x7f) << 32)
    }

    pub fn apply_delta(&mut self, delta: u64) {
        let value = self.packed() ^ delta;
        let flags = ((value >> 32) & 0x7f) as u8;
        *self = if value & (1 << 39) == 0 {
            Self::Logical { byte_offset: value as u32, flags }
        } else {
            Self::Spatial { row: (value >> 16) as u16, col: value as u16, flags }
        };
    }

    #[inline]
    pub const fn flags(self) -> u8 {
        match self {
            Self::Logical { flags, .. } | Self::Spatial { flags, .. } => flags,
        }
    }

    #[inline]
    pub fn set_flags(&mut self, new_flags: u8) {
        match self {
            Self::Logical { flags, .. } | Self::Spatial { flags, .. } => *flags = new_flags,
        }
    }

    #[inline]
    pub const fn same_position(self, other: Self) -> bool {
        match (self, other) {
            (Self::Logical { byte_offset: a, .. }, Self::Logical { byte_offset: b, .. }) => a == b,
            (
                Self::Spatial { row: r1, col: c1, .. },
                Self::Spatial { row: r2, col: c2, .. },
            ) => r1 == r2 && c1 == c2,
            _ => false,
        }
    }
}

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

    pub fn reclaim_zero_planes(&mut self) {
        while let Some(last) = self.planes.last() {
            if last.iter().all(|&b| b == 0) {
                self.planes.pop();
            } else {
                break;
            }
        }
    }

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

    pub fn rotate_rows(&mut self, cols: usize, top: usize, bot: usize, k: i32) {
        if k == 0 || cols == 0 || top >= bot || self.planes.is_empty() {
            return;
        }
        let span = bot - top + 1;
        let abs_k = (k.unsigned_abs() as usize) % span;
        if abs_k == 0 {
            return;
        }
        let start = top * cols;
        let end = (bot + 1) * cols;
        let dist = abs_k * cols;
        for plane in &mut self.planes {
            if plane.len() < end {
                continue;
            }
            if k > 0 {
                plane[start..end].rotate_left(dist);
            } else {
                plane[start..end].rotate_right(dist);
            }
        }
    }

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
}

/// One 2D cell grid with 6 lazy layers and row soft-wrap flags.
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
        if cells == 0 || row >= self.rows || col >= self.cols {
            return;
        }
        let i = self.idx(row, col);
        for (layer, &val) in self.layers.iter_mut().zip(&vals) {
            if val != 0 || !layer.planes.is_empty() {
                layer.set(cells, i, val);
            }
        }
    }

    pub fn fill_row_range(&mut self, row: u16, c0: u16, c1: u16, vals: [u32; NUM_LAYERS]) {
        let cells = self.cells();
        if cells == 0 || row >= self.rows {
            return;
        }
        let start = self.idx(row, c0.min(self.cols));
        let end = self.idx(row, c1.min(self.cols));
        for (layer, &val) in self.layers.iter_mut().zip(&vals) {
            layer.fill_range(cells, start, end, val);
        }
    }

    pub fn clear(&mut self) {
        self.layers = std::array::from_fn(|_| Layer::default());
        self.wraps.fill(false);
    }

    pub fn allocated_bytes(&self) -> usize {
        self.layers.iter().map(Layer::allocated_bytes).sum()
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

    /// Bijectively rotate rows `top..=bot` by `k` (`k > 0` up, `k < 0` down).
    /// Self-inverting via `rotate_rows(top, bot, -k)` for `O(1)` reverse without UNDO storage.
    pub fn rotate_rows(&mut self, top: u16, bot: u16, k: i32) {
        let cols = usize::from(self.cols);
        let (t, b) = (usize::from(top), usize::from(bot));
        if k == 0 || t >= b || b >= usize::from(self.rows) {
            return;
        }
        for layer in &mut self.layers {
            layer.rotate_rows(cols, t, b, k);
        }
        let span = b - t + 1;
        let abs_k = (k.unsigned_abs() as usize) % span;
        if abs_k != 0 {
            if k > 0 {
                self.wraps[t..=b].rotate_left(abs_k);
            } else {
                self.wraps[t..=b].rotate_right(abs_k);
            }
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

    /// Zero-heap FNV-1a 64-bit fingerprint of all 6 layers on `row`.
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

    pub fn plane(&self, layer: usize, plane: usize) -> Option<&[u8]> {
        self.layers[layer].planes.get(plane).map(Vec::as_slice)
    }

    /// Copy rows `src_start .. src_start + count` from `src` into `self[0..count]`.
    pub fn copy_rows_from(&mut self, src: &Screen, src_start: u16, count: u16) {
        let copy_r = count.min(self.rows).min(src.rows.saturating_sub(src_start));
        let copy_c = self.cols.min(src.cols);
        self.clear();
        // VT synchronization copies full-width rows on every active beat.
        // Keep sparse high bytes and omit unused trailing planes as set_cell does.
        if src.cols == self.cols {
            let start = src.idx(src_start, 0);
            let len = self.idx(copy_r, 0);
            for (li, layer) in src.layers.iter().enumerate() {
                for (pi, plane) in layer.planes.iter().enumerate() {
                    let end = (start + len).min(plane.len());
                    if start >= end {
                        continue;
                    }
                    let bytes = &plane[start..end];
                    if bytes.iter().any(|&b| b != 0) {
                        self.plane_mut(li, pi)[..bytes.len()].copy_from_slice(bytes);
                    }
                }
            }
            return;
        }
        for r in 0..copy_r {
            let sr = src_start + r;
            for c in 0..copy_c {
                let vals = src.get_cell(sr, c);
                if vals.iter().any(|&v| v != 0) {
                    self.set_cell(r, c, vals);
                }
            }
        }
    }

}

/// Active Stream 2 (`SPATIAL_ARENA`) state sized strictly to `(term_cols, h_spatial)`.
/// Allocates `0 B` when `h_spatial == 0` (pure console beats).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatialState {
    pub term_rows: u16,
    pub term_cols: u16,
    pub h_spatial: u16,
    pub flags: u8,
    pub grid: Screen,
    pub cursor: CursorState,
}

impl SpatialState {

    pub fn new(term_rows: u16, term_cols: u16) -> Self {
        Self {
            term_rows,
            term_cols,
            h_spatial: 0,
            flags: 0,
            grid: Screen::new(0, term_cols),
            cursor: CursorState::default(),
        }
    }

    #[inline]
    pub const fn alt_screen(&self) -> bool {
        (self.flags & spatial_flags::ALT_SCREEN) != 0
    }

    #[inline]
    pub const fn pinned_bottom(&self) -> bool {
        (self.flags & spatial_flags::PINNED_BOTTOM) != 0
    }

    pub fn resize_spatial(&mut self, new_w: u16, new_h_spatial: u16, new_term_rows: u16, new_flags: u8) {
        let h = new_h_spatial.min(new_term_rows);
        self.term_rows = new_term_rows;
        self.term_cols = new_w;
        self.h_spatial = h;
        self.flags = new_flags;
        self.grid = Screen::new(h, new_w);
    }

    pub fn reclaim_upper_planes(&mut self) {
        self.grid.reclaim_upper_planes();
    }
}
