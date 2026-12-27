//! Spatial state. Each index addresses a single contiguous terminal cell.
pub const L_GLYPH: usize = 0;
pub const L_FG: usize = 1;
pub const L_BG: usize = 2;
pub const L_ATTR: usize = 3;
pub const L_UL_COLOR: usize = 4;
pub const L_LINK: usize = 5;
pub const CELL_FIELDS: usize = 6;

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
        Self::Logical {
            byte_offset: 0,
            flags: 3, // visible + blinking block (DECSCUSR default)
        }
    }
}

impl CursorState {
    // A CR can precede a LF by several beats. PNLG may already have
    // the later hard break when reconstructing the earlier cursor.
    pub const OPEN_AT_START: u8 = 32;
    pub fn after_line(self, tail: Option<&super::logical::LineRecord>, bytes: u32) -> bool {
        matches!(self, Self::Logical { byte_offset: 0, flags } if flags & Self::OPEN_AT_START == 0)
            && tail
                .is_some_and(|l| !l.truncated && l.hard_newline && l.text.len() == bytes as usize)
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
}

pub type Cell = [u32; CELL_FIELDS];
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub rows: u16,
    pub cols: u16,
    pub(super) origin: u16,
    pub data: Vec<Cell>,
    pub wraps: Vec<bool>,
}
impl Screen {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows,
            cols,
            origin: 0,
            data: vec![[0; 6]; usize::from(rows) * usize::from(cols)],
            wraps: vec![false; usize::from(rows)],
        }
    }

    #[inline]
    pub fn cells(&self) -> usize {
        usize::from(self.rows) * usize::from(self.cols)
    }

    #[inline]
    pub fn idx(&self, row: u16, col: u16) -> usize {
        usize::from(row - self.origin) * usize::from(self.cols) + usize::from(col)
    }

    #[inline]
    pub fn get_cell(&self, row: u16, col: u16) -> Cell {
        if col >= self.cols || !self.contains(row) {
            return [0; 6];
        }
        self.data[self.idx(row, col)]
    }
    #[inline]
    pub fn set_cell(&mut self, row: u16, col: u16, v: Cell) {
        if col < self.cols && row < self.rows {
            if !self.contains(row) {
                if v == [0; 6] {
                    return;
                }
                self.include(row, row + 1);
            }
            let i = self.idx(row, col);
            self.data[i] = v;
        }
    }
    pub fn fill_row_range(&mut self, row: u16, c0: u16, c1: u16, v: Cell) {
        if row >= self.rows || c0 >= c1 || c0 >= self.cols {
            return;
        }
        if !self.contains(row) {
            if v == [0; 6] {
                return;
            }
            self.include(row, row + 1);
        }
        let a = self.idx(row, c0);
        let b = self.idx(row, c1.min(self.cols));
        self.data[a..b].fill(v)
    }
    pub fn clear(&mut self) {
        self.data.fill([0; 6]);
        self.wraps.fill(false)
    }
    pub fn allocated_bytes(&self) -> usize {
        self.data.capacity() * std::mem::size_of::<Cell>()
    }
    pub fn rotate_rows(&mut self, top: u16, bot: u16, k: i32) {
        if top >= bot || bot >= self.rows || k == 0 {
            return;
        }
        let n = k.rem_euclid(i32::from(bot - top) + 1) as usize;
        self.include(top, bot + 1);
        let a = self.idx(top, 0);
        let b = self.idx(bot + 1, 0);
        self.data[a..b].rotate_left(n * usize::from(self.cols));
        self.wraps[usize::from(top)..=usize::from(bot)].rotate_left(n);
    }
    pub fn shift_rows(&mut self, top: u16, bot: u16, k: i32) {
        if top > bot || bot >= self.rows || k == 0 {
            return;
        }
        let (a, b) = (usize::from(top), usize::from(bot) + 1);
        let n = (k.unsigned_abs() as usize).min(b - a);
        let w = usize::from(self.cols);
        let (from, to, start) = if k > 0 {
            (a + n, a, b - n)
        } else {
            (a, a + n, a)
        };
        let len = b - a - n;
        if !self.data.is_empty() {
            if top <= self.origin && bot + 1 >= self.end() && self.data.len() != self.cells() {
                // A scroll moves the current band and its logical origin together.
                let old = i32::from(self.origin);
                let count = i32::from(self.end() - self.origin);
                let pos = old - k.clamp(-i32::from(self.rows), i32::from(self.rows));
                let next = pos.clamp(i32::from(top), i32::from(bot) + 1 - count);
                self.origin = next as u16;
                let shift = (pos - next).unsigned_abs() as usize;
                let n = shift.min(count as usize) * w;
                let size = self.data.len();
                if pos < next {
                    self.data.copy_within(n.., 0);
                    self.data[size - n..].fill([0; 6]);
                } else if pos > next {
                    self.data.copy_within(..size - n, n);
                    self.data[..n].fill([0; 6]);
                }
            } else if bot >= self.origin && top < self.end() {
                self.include(top, bot + 1);
                let off = usize::from(self.origin);
                self.data
                    .copy_within((from - off) * w..(from + len - off) * w, (to - off) * w);
                self.data[(start - off) * w..(start + n - off) * w].fill([0; 6]);
            }
        }
        self.wraps.copy_within(from..from + len, to);

        self.wraps[start..start + n].fill(false);
    }
    /// Candidate fingerprint for scrollback matching, always confirmed by equality.
    pub fn row_hash64(&self, row: u16) -> u64 {
        if !self.contains(row) {
            return 0;
        }
        let a = self.idx(row, 0);
        let mut hash = 0xcbf29ce484222325u64;
        for cell in &self.data[a..a + usize::from(self.cols)] {
            for field in cell {
                for byte in field.to_le_bytes() {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                }
            }
        }
        hash
    }
    pub fn row_is_blank(&self, row: u16) -> bool {
        if !self.contains(row) {
            return true;
        }
        let a = self.idx(row, 0);
        self.data[a..a + usize::from(self.cols)]
            .iter()
            .all(|c| *c == [0; 6])
    }
    pub fn copy_rows_from(&mut self, src: &Screen, src_start: u16, count: u16) {
        self.clear();
        self.copy_rows_window(src, src_start, 0, count);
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

    pub fn resize_spatial(
        &mut self,
        new_w: u16,
        new_h_spatial: u16,
        new_term_rows: u16,
        new_flags: u8,
    ) {
        let h = new_h_spatial.min(new_term_rows);
        self.term_rows = new_term_rows;
        self.term_cols = new_w;
        self.h_spatial = h;
        self.flags = new_flags;
        self.grid = Screen::new(h, new_w);
        if let CursorState::Spatial { row, col, flags } = self.cursor {
            self.cursor = if h == 0 || new_w == 0 {
                CursorState::Logical {
                    byte_offset: 0,
                    flags: flags & 0x3f,
                }
            } else {
                CursorState::Spatial {
                    row: row.min(h - 1),
                    col: col.min(new_w - 1),
                    flags,
                }
            };
        }
    }
}
