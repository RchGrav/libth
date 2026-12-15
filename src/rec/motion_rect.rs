//! Multi-region and sub-rectangle vertical motion search for Format 6 (`THK6`).
//!
//! Discovers:
//! - Multiple vertically disjoint full-width scrolling regions in one atomic change
//!   (such as stacked top and bottom panes).
//! - Sub-rectangle scrolling regions bounded by left/right sidebars, vertical split
//!   dividers (`│`, `┃`, `║`, `|`), or borderless stationary side columns, including
//!   mixed T-layouts where a full-width pane sits above or below side-by-side panes.
//! - Both upward (`k > 0`) and downward/reverse (`k < 0`) displacements.

mod band;

use std::collections::HashMap;

use super::frame::Screen;
use super::moves::Glyphs;
use super::{Cell, L_GLYPH};
use band::find_scrolls_in_band;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RectScroll {
    pub top: u16,
    pub bottom: u16,
    pub left: u16,
    pub right: u16,
    pub k: i32,
    pub matched_rows: u16,
    pub saved_cells: usize,
}

impl RectScroll {
    pub fn is_full_width(self, cols: u16) -> bool {
        self.left == 0 && self.right + 1 == cols
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.top <= other.bottom
            && other.top <= self.bottom
            && self.left <= other.right
            && other.left <= self.right
    }
}

#[inline]
pub(super) fn after_cell(
    before: &Screen,
    ncols: usize,
    staged: &[Option<Vec<Cell>>],
    r: usize,
    c: usize,
) -> Cell {
    match &staged[r] {
        Some(row) => row[c],
        None => before.cell(r * ncols + c),
    }
}

pub(super) fn is_vertical_divider(glyphs: &Glyphs, gid: u32) -> bool {
    let Some(bytes) = glyphs.text(gid) else { return false };
    let Ok(s) = std::str::from_utf8(bytes) else { return false };
    matches!(
        s,
        "|" | "│" | "┃" | "║" | "▏" | "▕" | "┆" | "┊" | "╎" | "╏" | "┼" | "├" | "┤" | "╂" | "╋"
    )
}

/// Discovers all verified full-width and sub-rectangle vertical scrolls in one
/// staged change. Rows split by a stationary vertical divider (`│`) are searched
/// per sub-pane rather than merged across the divider.
pub fn find_all_scrolls(
    before: &Screen,
    rows: u16,
    cols: u16,
    glyphs: &Glyphs,
    staged_rows: &[Option<Vec<Cell>>],
    dirty: &[bool],
) -> Vec<RectScroll> {
    let nrows = usize::from(rows);
    let ncols = usize::from(cols);
    if nrows < 2 || ncols == 0 || dirty.iter().filter(|&&d| d).count() < 2 {
        return Vec::new();
    }

    // Identify rows that contain at least one stationary vertical divider column
    // (a column holding `│`/`┃`/`║` across >= 3 rows in both `before` and `after`).
    let (div_cols, row_has_vdiv) = detect_vertical_dividers(before, nrows, ncols, glyphs, staged_rows);

    let mut found: Vec<RectScroll> = Vec::new();

    // 1. Multi-band full-width vertical scrolls on rows NOT partitioned by a vertical divider.
    find_scrolls_in_band(
        before,
        nrows,
        ncols,
        staged_rows,
        0,
        ncols - 1,
        Some(&row_has_vdiv),
        &mut found,
    );

    // 2. Sub-width column bands: always check structural vertical-divider panes,
    // and check borderless sidebars when no full-width scroll already explained the frame.
    let has_full = found.iter().any(|s| s.is_full_width(cols));
    let uncovered_dirty = (0..nrows)
        .filter(|&r| {
            dirty[r]
                && !found
                    .iter()
                    .any(|s| s.is_full_width(cols) && (usize::from(s.top)..=usize::from(s.bottom)).contains(&r))
        })
        .count();
    if uncovered_dirty >= 2 && ncols >= 6 && (!has_full || !div_cols.is_empty()) {
        let bands = discover_sub_bands(
            before,
            nrows,
            ncols,
            glyphs,
            staged_rows,
            dirty,
            &div_cols,
            !has_full,
        );
        for (left, right) in bands {
            find_scrolls_in_band(before, nrows, ncols, staged_rows, left, right, None, &mut found);
        }
    }

    found.sort_by_key(|s| (!s.is_full_width(cols), s.top, s.left));
    found
}

fn detect_vertical_dividers(
    before: &Screen,
    nrows: usize,
    ncols: usize,
    glyphs: &Glyphs,
    staged: &[Option<Vec<Cell>>],
) -> (Vec<usize>, Vec<bool>) {
    let mut div_cols = Vec::new();
    let mut row_has_vdiv = vec![false; nrows];
    for c in 1..ncols.saturating_sub(1) {
        let mut rows_with_div = Vec::new();
        for r in 0..nrows {
            let bc = before.cell(r * ncols + c);
            let ac = after_cell(before, ncols, staged, r, c);
            if bc == ac && is_vertical_divider(glyphs, bc[L_GLYPH]) {
                rows_with_div.push(r);
            }
        }
        if rows_with_div.len() >= 3 {
            div_cols.push(c);
            for r in rows_with_div {
                row_has_vdiv[r] = true;
            }
        }
    }
    (div_cols, row_has_vdiv)
}

#[allow(clippy::too_many_arguments)]
fn discover_sub_bands(
    before: &Screen,
    nrows: usize,
    ncols: usize,
    glyphs: &Glyphs,
    staged: &[Option<Vec<Cell>>],
    dirty: &[bool],
    div_cols: &[usize],
    allow_borderless: bool,
) -> Vec<(usize, usize)> {
    let mut bands: Vec<(usize, usize)> = Vec::new();
    let mut push_band = |l: usize, r: usize| {
        if l <= r && r < ncols && (r - l + 1) >= 4 && !(l == 0 && r + 1 == ncols) && !bands.contains(&(l, r)) {
            bands.push((l, r));
        }
    };

    if !div_cols.is_empty() {
        let mut start = 0usize;
        for &dc in div_cols {
            if dc >= start + 4 {
                push_band(start, dc - 1);
            }
            start = dc + 1;
        }
        if ncols >= start + 4 {
            push_band(start, ncols - 1);
        }
    }

    if !allow_borderless {
        return bands;
    }

    // Borderless horizontal match-run discovery for sidebars without divider glyphs.
    let mut span_votes: HashMap<(usize, usize), u32> = HashMap::new();
    for (dst, &is_dirty) in dirty.iter().enumerate().take(nrows) {
        if !is_dirty {
            continue;
        }
        for k in [1i32, -1, 2, -2, 3, -3, 4, -4] {
            let src_i = dst as i32 + k;
            if src_i < 0 || src_i >= nrows as i32 {
                continue;
            }
            let src = src_i as usize;
            let mut c = 0usize;
            while c < ncols {
                let ac = after_cell(before, ncols, staged, dst, c);
                if ac != before.cell(src * ncols + c) {
                    c += 1;
                    continue;
                }
                let start = c;
                let mut non_empty = 0usize;
                let mut changed = 0usize;
                while c < ncols {
                    let a = after_cell(before, ncols, staged, dst, c);
                    if a != before.cell(src * ncols + c) {
                        break;
                    }
                    if a[L_GLYPH] != 0 {
                        non_empty += 1;
                    }
                    if a != before.cell(dst * ncols + c) {
                        changed += 1;
                    }
                    c += 1;
                }
                let mut l = start;
                let mut r = c - 1;
                while l < r
                    && after_cell(before, ncols, staged, dst, l) == before.cell(dst * ncols + l)
                    && is_vertical_divider(glyphs, before.cell(dst * ncols + l)[L_GLYPH])
                {
                    l += 1;
                }
                while r > l
                    && after_cell(before, ncols, staged, dst, r) == before.cell(dst * ncols + r)
                    && is_vertical_divider(glyphs, before.cell(dst * ncols + r)[L_GLYPH])
                {
                    r -= 1;
                }
                if r >= l + 3 && !(l == 0 && r + 1 == ncols) && non_empty >= 2 && changed >= 2 {
                    *span_votes.entry((l, r)).or_insert(0) += 1;
                }
            }
        }
    }
    let mut voted: Vec<((usize, usize), u32)> = span_votes.into_iter().filter(|&(_, v)| v >= 3).collect();
    voted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for ((l, r), _) in voted.into_iter().take(6) {
        push_band(l, r);
    }

    bands
}
