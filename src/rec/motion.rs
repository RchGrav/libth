//! Incremental row fingerprints and vertical motion search for Format 5.
//!
//! Each row's 64-bit fingerprint is the XOR of positional cell hashes across
//! all six cell layers, with an empty cell (`[0; 6]`) hashing to 0. Updating
//! a single cell is O(1); scrolling a region shifts fingerprints in O(rows).
//! Every candidate fingerprint match is verified by complete 6-layer cell
//! equality before emitting `OP_SCROLL`.

use std::collections::HashMap;

use super::frame::{Frame, Screen};
use super::{Cell, LAYERS};

/// A candidate vertical scroll inside `[top..=bottom]` by `k` rows
/// (`k > 0` scrolls up, `k < 0` scrolls down; matches `OP_SCROLL` semantics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollCandidate {
    pub top: u16,
    pub bottom: u16,
    pub k: i32,
    pub matched_rows: u16,
    pub saved_cells: usize,
}

/// Counters collected during motion-compensated recording.
#[derive(Clone, Copy, Debug, Default)]
pub struct MotionStats {
    pub changes_seen: u64,
    pub changes_searched: u64,
    pub candidates_found: u64,
    pub scrolls_emitted: u64,
    pub scrolls_rejected_bytes: u64,
    pub displaced_rows: u64,
    pub search_ns: u64,
    pub verify_ns: u64,
    pub hash_update_ns: u64,
}

/// Positional 64-bit hash of one cell across all 6 layers.
/// Returns 0 for an empty cell (`[0; 6]`) so zero-initialized and scroll-vacated
/// rows have fingerprint 0 without scanning.
#[inline]
pub fn cell_hash(col: u16, c: &Cell) -> u64 {
    if *c == [0; LAYERS] {
        return 0;
    }
    let mut h = u64::from(col).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0xbf58_476d_1ce4_e5b9;
    h = mix64(h ^ (u64::from(c[0]) | (u64::from(c[1]) << 32)));
    h = mix64(h ^ (u64::from(c[2]) | (u64::from(c[3]) << 32)));
    h = mix64(h ^ (u64::from(c[4]) | (u64::from(c[5]) << 32)));
    // Ensure a non-empty cell never collapses to 0 accidentally.
    if h == 0 { 1 } else { h }
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Incremental per-row fingerprints for both screens of a `Frame`.
#[derive(Clone, Debug)]
pub struct RowHashes {
    pub rows: u16,
    pub cols: u16,
    pub hashes: [Vec<u64>; 2],
}

impl RowHashes {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows,
            cols,
            hashes: [vec![0; usize::from(rows)], vec![0; usize::from(rows)]],
        }
    }

    pub fn recompute_from_frame(&mut self, f: &Frame) {
        self.rows = f.rows;
        self.cols = f.cols;
        let rows = usize::from(f.rows);
        let cols = usize::from(f.cols);
        for s in 0..2 {
            self.hashes[s].clear();
            self.hashes[s].resize(rows, 0);
            for (r, hash) in self.hashes[s].iter_mut().enumerate() {
                let base = r * cols;
                let mut h = 0u64;
                for c in 0..cols {
                    let cell = f.screens[s].cell(base + c);
                    h ^= cell_hash(c as u16, &cell);
                }
                *hash = h;
            }
        }
    }

    #[inline]
    pub fn update_cell(&mut self, screen: u8, row: u16, col: u16, old: &Cell, new: &Cell) {
        if old != new {
            let delta = cell_hash(col, old) ^ cell_hash(col, new);
            self.hashes[usize::from(screen)][usize::from(row)] ^= delta;
        }
    }

    pub fn apply_scroll(&mut self, screen: u8, top: u16, bottom: u16, k: i32) {
        let region = &mut self.hashes[usize::from(screen)][usize::from(top)..=usize::from(bottom)];
        let len = region.len();
        let n = k.unsigned_abs() as usize;
        if k > 0 {
            region.copy_within(n.., 0);
            region[len - n..].fill(0);
        } else {
            region.copy_within(..len - n, n);
            region[..n].fill(0);
        }
    }

    pub fn memory_bytes(&self) -> usize {
        (self.hashes[0].capacity() + self.hashes[1].capacity()) * std::mem::size_of::<u64>()
    }
}

/// Complete 6-layer equality between `before_screen` row `rb` and `after_row`.
#[inline]
pub fn row_equals_slice(before: &Screen, cols: usize, rb: usize, after_row: &[Cell]) -> bool {
    let base = rb * cols;
    for (l, plane) in before.layers.iter().enumerate() {
        let layer = &plane[base..base + cols];
        for (c, &v) in layer.iter().enumerate() {
            if v != after_row[c][l] {
                return false;
            }
        }
    }
    true
}

/// Complete 6-layer equality between two rows in `before`.
#[inline]
fn before_rows_equal(before: &Screen, cols: usize, r1: usize, r2: usize) -> bool {
    let (b1, b2) = (r1 * cols, r2 * cols);
    for layer in &before.layers {
        if layer[b1..b1 + cols] != layer[b2..b2 + cols] {
            return false;
        }
    }
    true
}

/// Number of cells differing between `before` row `rb` and `after_row`.
#[inline]
fn diff_cells_slice(before: &Screen, cols: usize, rb: usize, after_row: &[Cell]) -> usize {
    let base = rb * cols;
    let mut diff = 0usize;
    for (c, &cell) in after_row[..cols].iter().enumerate() {
        if before.cell(base + c) != cell {
            diff += 1;
        }
    }
    diff
}

/// Number of cells differing between two rows in `before`.
#[inline]
fn diff_cells_before(before: &Screen, cols: usize, r1: usize, r2: usize) -> usize {
    let (b1, b2) = (r1 * cols, r2 * cols);
    let mut diff = 0usize;
    for c in 0..cols {
        if before.cell(b1 + c) != before.cell(b2 + c) {
            diff += 1;
        }
    }
    diff
}

/// Number of non-empty cells in `row`.
#[inline]
fn non_empty_slice(row: &[Cell]) -> usize {
    row.iter().filter(|c| **c != [0; LAYERS]).count()
}

/// Number of non-empty cells in `before` row `r`.
#[inline]
fn non_empty_before(before: &Screen, cols: usize, r: usize) -> usize {
    let base = r * cols;
    let mut n = 0usize;
    for c in 0..cols {
        if before.cell(base + c) != [0; LAYERS] {
            n += 1;
        }
    }
    n
}

/// Searches for the best single vertical scroll `(top, bottom, k)` transforming
/// `before` (with fingerprints `before_hashes`) into `after` (represented by
/// `staged_rows[r]` when `Some`, or `before` row `r` when `None`, with
/// fingerprints `after_hashes`).
///
/// Only verified complete 6-layer cell matches count as zero-cost shifted rows.
pub fn find_best_scroll(
    before: &Screen,
    rows: u16,
    cols: u16,
    before_hashes: &[u64],
    after_hashes: &[u64],
    staged_rows: &[Option<Vec<Cell>>],
    dirty: &[bool],
) -> Option<ScrollCandidate> {
    let nrows = usize::from(rows);
    let ncols = usize::from(cols);
    if nrows < 2 || ncols == 0 {
        return None;
    }

    let changed_count = dirty.iter().filter(|&&d| d).count();
    if changed_count < 2 {
        return None;
    }

    // Vote for candidate displacements k = src - dst (k > 0 is scroll up).
    // Include both unique-hash votes and non-empty changed-row matches.
    let mut before_pos: HashMap<u64, (u32, usize)> = HashMap::with_capacity(nrows * 2);
    for (r, &h) in before_hashes.iter().enumerate() {
        if h == 0 {
            continue;
        }
        before_pos
            .entry(h)
            .and_modify(|e| {
                e.0 += 1;
                e.1 = r;
            })
            .or_insert((1, r));
    }

    let mut votes: HashMap<i32, u32> = HashMap::new();
    for (dst, &h) in after_hashes.iter().enumerate() {
        if !dirty[dst] || h == 0 {
            continue;
        }
        if let Some(&(cnt, src)) = before_pos.get(&h) {
            if cnt == 1 && src != dst {
                let k = src as i32 - dst as i32;
                *votes.entry(k).or_insert(0) += 1;
            }
        }
    }

    // Fallback when repeated non-empty lines exist: scan small displacements if no unique votes.
    if votes.is_empty() {
        for (dst, &h) in after_hashes.iter().enumerate() {
            if !dirty[dst] || h == 0 {
                continue;
            }
            for (src, &bh) in before_hashes.iter().enumerate() {
                if bh == h && src != dst {
                    let k = src as i32 - dst as i32;
                    *votes.entry(k).or_insert(0) += 1;
                }
            }
        }
    }

    // Evaluate up to top 6 displacements by vote count (requiring >= 2 votes).
    let mut cand_ks: Vec<(i32, u32)> = votes.into_iter().filter(|&(_, v)| v >= 2).collect();
    if cand_ks.is_empty() {
        return None;
    }
    cand_ks.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.abs().cmp(&b.0.abs()))
            .then_with(|| b.0.cmp(&a.0))
    });
    cand_ks.truncate(6);

    // Precompute in-place cost and from-empty cost for each row.
    let mut in_place = vec![0usize; nrows];
    let mut from_empty = vec![0usize; nrows];
    for r in 0..nrows {
        if dirty[r] {
            if let Some(ref row) = staged_rows[r] {
                in_place[r] = diff_cells_slice(before, ncols, r, row);
                from_empty[r] = non_empty_slice(row);
            }
        } else {
            in_place[r] = 0;
            from_empty[r] = non_empty_before(before, ncols, r);
        }
    }

    // Minimum cell savings to beat OP_SCROLL (4-5 bytes) + cursor reposition.
    const MIN_CELL_SAVINGS: usize = 6;
    let mut best: Option<ScrollCandidate> = None;

    for (k, _) in cand_ks {
        let m = k.unsigned_abs() as usize;
        if m == 0 || m >= nrows {
            continue;
        }
        if let Some(cand) = best_region_for_k(
            before,
            nrows,
            ncols,
            before_hashes,
            after_hashes,
            staged_rows,
            dirty,
            &in_place,
            &from_empty,
            k,
        ) {
            if cand.saved_cells >= MIN_CELL_SAVINGS
                && cand.matched_rows >= 2
                && best.is_none_or(|b| {
                    cand.saved_cells > b.saved_cells
                        || (cand.saved_cells == b.saved_cells && cand.k.abs() < b.k.abs())
                })
            {
                best = Some(cand);
            }
        }
    }

    best
}

#[allow(clippy::too_many_arguments)]
fn best_region_for_k(
    before: &Screen,
    nrows: usize,
    ncols: usize,
    before_hashes: &[u64],
    after_hashes: &[u64],
    staged_rows: &[Option<Vec<Cell>>],
    dirty: &[bool],
    in_place: &[usize],
    from_empty: &[usize],
    k: i32,
) -> Option<ScrollCandidate> {
    let m = k.unsigned_abs() as usize;

    // For each row r, gain when r is vacated by OP_SCROLL: in_place[r] - from_empty[r].
    let mut vac_prefix = vec![0i64; nrows + 1];
    for r in 0..nrows {
        vac_prefix[r + 1] = vac_prefix[r] + in_place[r] as i64 - from_empty[r] as i64;
    }

    // Helper: compute shift residual cost and whether (src -> dst) is an exact verified match.
    let shift_eval = |src: usize, dst: usize| -> (usize, bool) {
        if before_hashes[src] == after_hashes[dst] {
            let exact = match &staged_rows[dst] {
                Some(row) => row_equals_slice(before, ncols, src, row),
                None => before_rows_equal(before, ncols, src, dst),
            };
            if exact {
                return (0, true);
            }
        }
        let cost = match &staged_rows[dst] {
            Some(row) => diff_cells_slice(before, ncols, src, row),
            None => diff_cells_before(before, ncols, src, dst),
        };
        (cost, false)
    };

    let mut best_gain = 0i64;
    let mut best_span: Option<(usize, usize, u16)> = None;

    if k > 0 {
        // Scroll up: shifted dst in [top ..= bottom - m], vacated in [bottom - m + 1 ..= bottom].
        // Track best prefix ending at `split = bottom - m` using Kadane's algorithm.
        let mut cur_gain = 0i64;
        let mut cur_top = 0usize;
        let mut cur_matched = 0u16;
        for dst in 0..(nrows - m) {
            let src = dst + m;
            let (rcost, exact) = shift_eval(src, dst);
            let g = in_place[dst] as i64 - rcost as i64;
            let is_match = exact && dirty[dst];
            if cur_gain <= 0 {
                cur_gain = g;
                cur_top = dst;
                cur_matched = u16::from(is_match);
            } else {
                cur_gain += g;
                cur_matched += u16::from(is_match);
            }
            let bottom = dst + m;
            let vac_gain = vac_prefix[bottom + 1] - vac_prefix[dst + 1];
            let total = cur_gain + vac_gain;
            if total > best_gain && cur_matched >= 2 {
                best_gain = total;
                best_span = Some((cur_top, bottom, cur_matched));
            }
        }
    } else {
        // Scroll down (k < 0, m = -k): vacated in [top .. top + m - 1], shifted dst in [top + m ..= bottom].
        // Sweep dst backward from nrows - 1 down to m using Kadane's algorithm.
        let mut cur_gain = 0i64;
        let mut cur_bottom = nrows - 1;
        let mut cur_matched = 0u16;
        for dst in (m..nrows).rev() {
            let src = dst - m;
            let (rcost, exact) = shift_eval(src, dst);
            let g = in_place[dst] as i64 - rcost as i64;
            let is_match = exact && dirty[dst];
            if cur_gain <= 0 {
                cur_gain = g;
                cur_bottom = dst;
                cur_matched = u16::from(is_match);
            } else {
                cur_gain += g;
                cur_matched += u16::from(is_match);
            }
            let top = dst - m;
            let vac_gain = vac_prefix[dst] - vac_prefix[top];
            let total = cur_gain + vac_gain;
            if total > best_gain && cur_matched >= 2 {
                best_gain = total;
                best_span = Some((top, cur_bottom, cur_matched));
            }
        }
    }

    best_span.map(|(top, bottom, matched_rows)| ScrollCandidate {
        top: top as u16,
        bottom: bottom as u16,
        k,
        matched_rows,
        saved_cells: best_gain as usize,
    })
}
