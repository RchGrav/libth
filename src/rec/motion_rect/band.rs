//! Vertical band scroll search and endpoint-anchored Kadane span evaluation.

use std::collections::HashMap;

use super::super::frame::Screen;
use super::super::motion::cell_hash;
use super::super::{Cell, LAYERS, L_GLYPH};
use super::{after_cell, RectScroll};

#[inline]
fn band_equals(
    before: &Screen,
    ncols: usize,
    staged: &[Option<Vec<Cell>>],
    src: usize,
    dst: usize,
    left: usize,
    right: usize,
) -> bool {
    let b_src = src * ncols;
    match &staged[dst] {
        Some(row) => {
            for (l, plane) in before.layers.iter().enumerate() {
                for (c, cell) in row.iter().enumerate().take(right + 1).skip(left) {
                    if plane[b_src + c] != cell[l] {
                        return false;
                    }
                }
            }
            true
        }
        None => {
            let b_dst = dst * ncols;
            for plane in &before.layers {
                if plane[b_src + left..=b_src + right] != plane[b_dst + left..=b_dst + right] {
                    return false;
                }
            }
            true
        }
    }
}

#[inline]
fn band_diff_cells(
    before: &Screen,
    ncols: usize,
    staged: &[Option<Vec<Cell>>],
    src: usize,
    dst: usize,
    left: usize,
    right: usize,
) -> usize {
    let b_src = src * ncols;
    let mut diff = 0usize;
    match &staged[dst] {
        Some(row) => {
            for (c, cell) in row.iter().enumerate().take(right + 1).skip(left) {
                if before.cell(b_src + c) != *cell {
                    diff += 1;
                }
            }
        }
        None => {
            let b_dst = dst * ncols;
            for c in left..=right {
                if before.cell(b_src + c) != before.cell(b_dst + c) {
                    diff += 1;
                }
            }
        }
    }
    diff
}

#[allow(clippy::too_many_arguments)]
pub(super) fn find_scrolls_in_band(
    before: &Screen,
    nrows: usize,
    ncols: usize,
    staged: &[Option<Vec<Cell>>],
    left: usize,
    right: usize,
    initial_blocked: Option<&[bool]>,
    accepted: &mut Vec<RectScroll>,
) {
    let mut bh = vec![0u64; nrows];
    let mut ah = vec![0u64; nrows];
    let mut has_glyph = vec![false; nrows];
    let mut band_dirty = vec![false; nrows];
    let mut in_place = vec![0usize; nrows];
    let mut from_empty = vec![0usize; nrows];

    for r in 0..nrows {
        let base = r * ncols;
        let mut h_b = 0u64;
        let mut h_a = 0u64;
        let mut diff = 0usize;
        let mut ne = 0usize;
        for c in left..=right {
            let bc = before.cell(base + c);
            let ac = after_cell(before, ncols, staged, r, c);
            let rel_c = (c - left) as u16;
            h_b ^= cell_hash(rel_c, &bc);
            h_a ^= cell_hash(rel_c, &ac);
            if bc != ac {
                diff += 1;
            }
            if ac != [0; LAYERS] {
                ne += 1;
            }
            if ac[L_GLYPH] != 0 {
                has_glyph[r] = true;
            }
        }
        bh[r] = h_b;
        ah[r] = h_a;
        band_dirty[r] = diff > 0;
        in_place[r] = diff;
        from_empty[r] = ne;
    }

    for _pass in 0..4 {
        let mut row_blocked = initial_blocked.map_or_else(|| vec![false; nrows], <[bool]>::to_vec);
        for s in accepted.iter() {
            if usize::from(s.left) <= right && left <= usize::from(s.right) {
                for b in &mut row_blocked[usize::from(s.top)..=usize::from(s.bottom)] {
                    *b = true;
                }
            }
        }
        let active_dirty = (0..nrows).filter(|&r| band_dirty[r] && !row_blocked[r]).count();
        if active_dirty < 2 {
            break;
        }

        let Some(cand) = best_scroll_for_band(
            before,
            nrows,
            ncols,
            staged,
            left,
            right,
            &bh,
            &ah,
            &has_glyph,
            &band_dirty,
            &row_blocked,
            &in_place,
            &from_empty,
        ) else {
            break;
        };
        if accepted.iter().any(|s| s.overlaps(cand)) {
            break;
        }
        accepted.push(cand);
    }
}

#[allow(clippy::too_many_arguments)]
fn best_scroll_for_band(
    before: &Screen,
    nrows: usize,
    ncols: usize,
    staged: &[Option<Vec<Cell>>],
    left: usize,
    right: usize,
    bh: &[u64],
    ah: &[u64],
    has_glyph: &[bool],
    band_dirty: &[bool],
    row_blocked: &[bool],
    in_place: &[usize],
    from_empty: &[usize],
) -> Option<RectScroll> {
    let mut before_pos: HashMap<u64, (u32, usize)> = HashMap::with_capacity(nrows * 2);
    for (r, &h) in bh.iter().enumerate() {
        if h == 0 || row_blocked[r] {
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
    for (dst, &h) in ah.iter().enumerate() {
        if !band_dirty[dst] || !has_glyph[dst] || row_blocked[dst] || h == 0 {
            continue;
        }
        if let Some(&(cnt, src)) = before_pos.get(&h) {
            if cnt == 1 && src != dst && !row_blocked[src] {
                *votes.entry(src as i32 - dst as i32).or_insert(0) += 1;
            }
        }
    }
    if votes.is_empty() {
        for (dst, &h) in ah.iter().enumerate() {
            if !band_dirty[dst] || row_blocked[dst] || h == 0 {
                continue;
            }
            for (src, &b_h) in bh.iter().enumerate() {
                if b_h == h && src != dst && !row_blocked[src] {
                    *votes.entry(src as i32 - dst as i32).or_insert(0) += 1;
                }
            }
        }
    }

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

    let mut vac_prefix = vec![0i64; nrows + 1];
    for r in 0..nrows {
        vac_prefix[r + 1] = vac_prefix[r] + in_place[r] as i64 - from_empty[r] as i64;
    }

    const MIN_SAVED: usize = 4;
    let mut best: Option<RectScroll> = None;

    for (k, _) in cand_ks {
        let m = k.unsigned_abs() as usize;
        if m == 0 || m >= nrows {
            continue;
        }
        if let Some(cand) = span_for_k(
            before,
            nrows,
            ncols,
            staged,
            left,
            right,
            bh,
            ah,
            has_glyph,
            band_dirty,
            row_blocked,
            in_place,
            &vac_prefix,
            k,
        ) {
            if cand.saved_cells >= MIN_SAVED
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

fn is_rule_row(before: &Screen, ncols: usize, src: usize, left: usize, right: usize) -> bool {
    let base = src * ncols;
    let first = before.cell(base + left)[0];
    if first < 96 {
        return false;
    }
    let same = (left..=right).filter(|&c| before.cell(base + c)[0] == first).count();
    same * 4 >= (right - left + 1) * 3
}

#[allow(clippy::too_many_arguments)]
fn span_for_k(
    before: &Screen,
    nrows: usize,
    ncols: usize,
    staged: &[Option<Vec<Cell>>],
    left: usize,
    right: usize,
    bh: &[u64],
    ah: &[u64],
    has_glyph: &[bool],
    band_dirty: &[bool],
    row_blocked: &[bool],
    in_place: &[usize],
    vac_prefix: &[i64],
    k: i32,
) -> Option<RectScroll> {
    let m = k.unsigned_abs() as usize;
    let width = right - left + 1;
    let eval = |src: usize, dst: usize| -> (usize, bool) {
        if bh[src] == ah[dst] && band_equals(before, ncols, staged, src, dst, left, right) {
            return (0, true);
        }
        (band_diff_cells(before, ncols, staged, src, dst, left, right), false)
    };

    let mut best_gain = 0i64;
    let mut best_span: Option<(usize, usize, u16)> = None;

    if k > 0 {
        let mut cur_gain = 0i64;
        let mut cur_top = 0usize;
        let mut cur_matched = 0u16;
        let mut active_span = false;
        for dst in 0..(nrows - m) {
            let src = dst + m;
            let bottom = dst + m;
            let vac_blocked = (dst + 1..=bottom).any(|r| row_blocked[r]);
            if row_blocked[dst] || row_blocked[src] || vac_blocked {
                active_span = false;
                cur_gain = 0;
                cur_matched = 0;
                continue;
            }
            let (rcost, exact) = eval(src, dst);
            // Never bridge across a stationary horizontal divider/border row.
            if !band_dirty[dst] && !exact && rcost * 2 > width {
                active_span = false;
                cur_gain = 0;
                cur_matched = 0;
                continue;
            }
            let g = in_place[dst] as i64 - rcost as i64;
            let is_match = exact && band_dirty[dst] && has_glyph[dst];
            let content_match = is_match && !is_rule_row(before, ncols, src, left, right);
            if !active_span || cur_gain <= 0 {
                if !content_match {
                    active_span = false;
                    cur_gain = 0;
                    cur_matched = 0;
                    continue;
                }
                active_span = true;
                cur_gain = g;
                cur_top = dst;
                cur_matched = 1;
            } else {
                cur_gain += g;
                cur_matched += u16::from(content_match);
            }
            let shifted_rows = dst - cur_top + 1;
            if content_match && usize::from(cur_matched) * 2 >= shifted_rows {
                let full_width = left == 0 && right + 1 == ncols;
                let vac_gain = if full_width {
                    (vac_prefix[bottom + 1] - vac_prefix[dst + 1]).max(0)
                } else {
                    0
                };
                let total = cur_gain + vac_gain;
                if total > best_gain && cur_matched >= 2 {
                    best_gain = total;
                    best_span = Some((cur_top, bottom, cur_matched));
                }
            }
        }
    } else {
        let mut cur_gain = 0i64;
        let mut cur_bottom = nrows - 1;
        let mut cur_matched = 0u16;
        let mut active_span = false;
        for dst in (m..nrows).rev() {
            let src = dst - m;
            let top = dst - m;
            let vac_blocked = (top..dst).any(|r| row_blocked[r]);
            if row_blocked[dst] || row_blocked[src] || vac_blocked {
                active_span = false;
                cur_gain = 0;
                cur_matched = 0;
                continue;
            }
            let (rcost, exact) = eval(src, dst);
            // Never bridge across a stationary horizontal divider/border row.
            if !band_dirty[dst] && !exact && rcost * 2 > width {
                active_span = false;
                cur_gain = 0;
                cur_matched = 0;
                continue;
            }
            let g = in_place[dst] as i64 - rcost as i64;
            let is_match = exact && band_dirty[dst] && has_glyph[dst];
            let content_match = is_match && !is_rule_row(before, ncols, src, left, right);
            if !active_span || cur_gain <= 0 {
                if !content_match {
                    active_span = false;
                    cur_gain = 0;
                    cur_matched = 0;
                    continue;
                }
                active_span = true;
                cur_gain = g;
                cur_bottom = dst;
                cur_matched = 1;
            } else {
                cur_gain += g;
                cur_matched += u16::from(content_match);
            }
            let shifted_rows = cur_bottom - dst + 1;
            if content_match && usize::from(cur_matched) * 2 >= shifted_rows {
                let full_width = left == 0 && right + 1 == ncols;
                let vac_gain = if full_width {
                    (vac_prefix[dst] - vac_prefix[top]).max(0)
                } else {
                    0
                };
                let total = cur_gain + vac_gain;
                if total > best_gain && cur_matched >= 2 {
                    best_gain = total;
                    best_span = Some((top, cur_bottom, cur_matched));
                }
            }
        }
    }

    best_span.map(|(top, bottom, matched_rows)| RectScroll {
        top: top as u16,
        bottom: bottom as u16,
        left: left as u16,
        right: right as u16,
        k,
        matched_rows,
        saved_cells: best_gain as usize,
    })
}
