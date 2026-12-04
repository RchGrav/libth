//! Motion search (A15): a scroll found by comparing two screens.
//!
//! Many programs scroll by drawing every row again a few rows higher, not
//! with the terminal's scroll, and compared cell by cell that is the whole
//! region changed. Each row is hashed. Rows whose hash appears once on each
//! screen vote for the distance they moved; the rows beside them that moved
//! the same distance join them. The scroll is recorded when it, with what
//! still differs after it, takes fewer cells than the changes in place.

use std::collections::HashMap;

use crate::change::{diff_outside, Change};
use crate::key::Key;
use crate::shift::RowShift;
use crate::state::State;

/// `count` rows of the active buffer move from row `source` to row `dest`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Move {
    pub source: u32,
    pub dest: u32,
    pub count: u32,
}

/// The changes from `before` to `after`, beginning with a scroll when one
/// saves cells. `hint` is a move the host saw, such as the terminal's own
/// scroll; it is weighed with the one the search finds.
pub(crate) fn diff(before: &State, after: &State, hint: Option<Move>) -> Vec<Change> {
    match choose(before, after, hint).and_then(|m| RowShift::between(before, after, m.source, m.dest, m.count)) {
        Some(shift) => shifted(before, after, shift),
        None => crate::change::diff(before, after),
    }
}

/// The scroll, then every change outside what it moves, then the changes
/// of the moved rows at their new places.
fn shifted(before: &State, after: &State, shift: RowShift) -> Vec<Change> {
    let mut out = diff_outside(before, after, Some(&shift));
    let (k, d) = (shift.delta_rows.unsigned_abs(), shift.delta_rows);
    let kept = if d < 0 { shift.top_row + k..=shift.bottom_row } else { shift.top_row..=shift.bottom_row - k };
    for row in kept {
        let to = row.wrapping_add_signed(d);
        for ((_, was), (key, now)) in row_entries(before, shift.buffer, row).zip(row_entries(after, shift.buffer, to)) {
            if was != now {
                out.push(Change::between(*key, Some(was.clone()), Some(now.clone())));
            }
        }
    }
    out.sort_by_key(|c| match c {
        Change::Xor { key, .. } | Change::Replace { key, .. } => *key,
        Change::RowShift(_) => Key { kind: 0, buffer: 0, index: 0 },
    });
    out.insert(0, Change::RowShift(shift));
    out
}

/// The move that saves the most cells, if any saves one.
fn choose(before: &State, after: &State, hint: Option<Move>) -> Option<Move> {
    let (cols, rows) = before.dims();
    let buffer = after.active_buffer();
    if after.dims() != (cols, rows) || before.active_buffer() != buffer || rows < 2 {
        return None;
    }
    // A row is its metadata and its cells; a scroll stores at least two.
    let row_cost = cols as usize + 1;
    if !differs_by(before, after, buffer, 2 * row_cost) {
        return None;
    }
    let (hb, ha) = (hashes(before, buffer, rows), hashes(after, buffer, rows));
    let cost = |rb: u32, ra: u32| {
        if hb[rb as usize] == ha[ra as usize] {
            return 0;
        }
        row_entries(before, buffer, rb).zip(row_entries(after, buffer, ra)).filter(|((_, b), (_, a))| b != a).count()
    };
    let mut best: Option<(usize, Move)> = None;
    for m in hint.into_iter().chain(search(&hb, &ha)) {
        let (top, end) = (m.source.min(m.dest), m.source.max(m.dest).saturating_add(m.count));
        if m.source == m.dest || m.count == 0 || end > rows {
            continue;
        }
        let in_place: usize = (top..end).map(|row| cost(row, row)).sum();
        let distance = m.source.abs_diff(m.dest) as usize;
        let moved = 2 * distance * row_cost + (0..m.count).map(|i| cost(m.source + i, m.dest + i)).sum::<usize>();
        if moved < in_place && best.is_none_or(|(saved, _)| in_place - moved > saved) {
            best = Some((in_place - moved, m));
        }
    }
    best.map(|(_, m)| m)
}

/// Whether at least `limit` rows' metadata and cells of `buffer` differ. It
/// stops at `limit`, so a small change costs one pass over equal bytes.
fn differs_by(before: &State, after: &State, buffer: u8, limit: usize) -> bool {
    let rows = before.dims().1;
    rows_of(before, buffer, rows).zip(rows_of(after, buffer, rows)).filter(|((_, b), (_, a))| b != a).take(limit).count() >= limit
}

/// Every row's metadata, then every cell, of `buffer`.
fn rows_of(s: &State, buffer: u8, rows: u32) -> impl Iterator<Item = (&Key, &Vec<u8>)> {
    let metas = s.map.range(Key::row(buffer, 0)..Key::row(buffer, rows));
    metas.chain(s.map.range(Key::cell(buffer, 0, 0)..Key::cell(buffer, rows, 0)))
}

/// A row's metadata, then its cells.
fn row_entries(s: &State, buffer: u8, row: u32) -> impl Iterator<Item = (&Key, &Vec<u8>)> {
    let meta = s.map.range(Key::row(buffer, row)..=Key::row(buffer, row));
    meta.chain(s.map.range(Key::cell(buffer, row, 0)..Key::cell(buffer, row + 1, 0)))
}

/// A 64-bit hash of each row of `buffer`: of its metadata, then its cells.
fn hashes(s: &State, buffer: u8, rows: u32) -> Vec<u64> {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mix = |h: u64, v: &[u8]| {
        let mut h = (h.rotate_left(5) ^ v.len() as u64).wrapping_mul(K);
        let (words, rest) = v.as_chunks::<8>();
        for w in words {
            h = (h.rotate_left(5) ^ u64::from_le_bytes(*w)).wrapping_mul(K);
        }
        for &b in rest {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        h
    };
    let mut out = vec![0u64; rows as usize];
    for (key, value) in rows_of(s, buffer, rows) {
        let row = key.row_of().unwrap_or_default() as usize;
        out[row] = mix(out[row], value);
    }
    out
}

/// The move most rows agree on. A row votes when its hash appears once on
/// each screen, at different rows; blank rows and repeated rules do not
/// vote. The block then grows over the rows beside it that moved the same
/// distance. Ties go to the shorter distance, then to moving up.
fn search(hb: &[u64], ha: &[u64]) -> Option<Move> {
    // For each hash: how often, and the last row, before and after.
    let mut seen: HashMap<u64, [u32; 4]> = HashMap::with_capacity(hb.len() * 2);
    for (row, h) in hb.iter().enumerate() {
        let e = seen.entry(*h).or_default();
        e[0] += 1;
        e[1] = row as u32;
    }
    for (row, h) in ha.iter().enumerate() {
        let e = seen.entry(*h).or_default();
        e[2] += 1;
        e[3] = row as u32;
    }
    // For each distance: its votes, and the first and last row voting.
    let mut votes: HashMap<i64, (u32, u32, u32)> = HashMap::new();
    for &[nb, rb, na, ra] in seen.values() {
        if nb == 1 && na == 1 && rb != ra {
            let v = votes.entry(i64::from(ra) - i64::from(rb)).or_insert((0, rb, rb));
            *v = (v.0 + 1, v.1.min(rb), v.2.max(rb));
        }
    }
    let (&d, &(_, mut lo, mut hi)) = votes.iter().max_by_key(|(d, (n, _, _))| (*n, std::cmp::Reverse(d.abs()), std::cmp::Reverse(**d)))?;
    let rows = hb.len() as i64;
    let same = |r: i64| r >= 0 && r < rows && r + d >= 0 && r + d < rows && hb[r as usize] == ha[(r + d) as usize];
    while same(i64::from(lo) - 1) {
        lo -= 1;
    }
    while same(i64::from(hi) + 1) {
        hi += 1;
    }
    Some(Move { source: lo, dest: (i64::from(lo) + d) as u32, count: hi - lo + 1 })
}
