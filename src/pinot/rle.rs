//! Section 2.3 100%-dense 8-bit forward-jump / literal / repeat planar XOR bytecode.
//!
//! - `changed_planes_mask: varint` places plane-0 of `L_GLYPH..L_LINK` in bits `0..=5`
//!   (1-byte varint in the common 8-bit case, scaling cleanly to 24 bits).
//! - `0x00..=0x7E` `JUMP_SHORT`: skip `op + 1` (`1..=127`) zero bytes in 1 byte.
//! - `0x7F + varint(jump - 128)` `JUMP_LONG`: skip `>= 128` zeros (`200` -> `[0x7F, 0x48]`).
//! - `0x80..=0xDF` `LIT_RUN`: XOR-apply `(op - 0x80) + 1` (`1..=96`) non-zero bytes.
//! - `0xE0..=0xFE` `REP_SHORT`: repeat 1 non-zero byte `(op - 0xE0) + 3` (`3..=33`) times.
//! - `0xFF + varint(rep - 34) + byte` `REP_LONG`: repeat 1 non-zero byte `>= 34` times.
//! - Implicit end-of-plane skip: trailing zeros emit 0 bytes.

use super::layers::{Screen, MAX_PLANES, NUM_LAYERS};
use super::{get_varint, put_varint};
use crate::{Error, Result};

/// Encode a single XOR plane slice into forward-jump bytecode.
pub fn encode_plane_xor(xor: &[u8], out: &mut Vec<u8>) {
    encode_plane_after(0, xor, out);
}

// The encoder's position is independent of the terminal cursor. Defer
// the initial jump until there is a literal or repeat to write.
fn encode_plane_after(mut skipped: usize, xor: &[u8], out: &mut Vec<u8>) {
    let n = xor.len();
    let mut i = 0usize;
    while i < n {
        let mut z = std::mem::take(&mut skipped);
        while i + 8 <= n && u64::from_ne_bytes(xor[i..i + 8].try_into().unwrap()) == 0 {
            z += 8;
            i += 8;
        }
        while i < n && xor[i] == 0 {
            z += 1;
            i += 1;
        }
        if i == n {
            break;
        }
        if z > 0 {
            if z <= 127 {
                out.push((z - 1) as u8);
            } else {
                out.push(0x7f);
                put_varint(out, (z - 128) as u64);
            }
        }
        let b = xor[i];
        let mut r = 1usize;
        while i + r < n && xor[i + r] == b {
            r += 1;
        }
        if r >= 3 {
            if r <= 33 {
                out.push(0xe0 + (r - 3) as u8);
            } else {
                out.push(0xff);
                put_varint(out, (r - 34) as u64);
            }
            out.push(b);
            i += r;
            continue;
        }
        let start = i;
        while i < n && (i - start) < 96 && xor[i] != 0 {
            if i + 2 < n && xor[i] == xor[i + 1] && xor[i] == xor[i + 2] {
                break;
            }
            i += 1;
        }
        let len = i - start;
        debug_assert!((1..=96).contains(&len));
        out.push(0x80 + (len - 1) as u8);
        out.extend_from_slice(&xor[start..i]);
    }
}

/// XOR-decode forward-jump bytecode directly onto `dst` in-place.
pub fn apply_plane_xor(dst: &mut [u8], src: &[u8]) -> Result<usize> {
    let mut off = 0usize;
    let mut cur = 0usize;
    while off < src.len() {
        let op = src[off];
        off += 1;
        match op {
            0x00..=0x7e => {
                cur = cur.checked_add(usize::from(op) + 1).ok_or(Error::Corrupt)?;
                if cur > dst.len() {
                    return Err(Error::Corrupt);
                }
            }
            0x7f => {
                let (extra, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let jump = usize::try_from(extra)
                    .ok()
                    .and_then(|v| v.checked_add(128))
                    .ok_or(Error::Corrupt)?;
                cur = cur.checked_add(jump).ok_or(Error::Corrupt)?;
                if cur > dst.len() {
                    return Err(Error::Corrupt);
                }
            }
            0x80..=0xdf => {
                let len = usize::from(op - 0x80) + 1;
                if off + len > src.len() || cur + len > dst.len() {
                    return Err(Error::Corrupt);
                }
                for (d, &s) in dst[cur..cur + len].iter_mut().zip(&src[off..off + len]) {
                    *d ^= s;
                }
                cur += len;
                off += len;
            }
            0xe0..=0xfe => {
                let rep = usize::from(op - 0xe0) + 3;
                if off >= src.len() || cur + rep > dst.len() {
                    return Err(Error::Corrupt);
                }
                let val = src[off];
                off += 1;
                for d in &mut dst[cur..cur + rep] {
                    *d ^= val;
                }
                cur += rep;
            }
            0xff => {
                let (extra, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += n;
                let rep = usize::try_from(extra)
                    .ok()
                    .and_then(|v| v.checked_add(34))
                    .ok_or(Error::Corrupt)?;
                if off >= src.len() || cur + rep > dst.len() {
                    return Err(Error::Corrupt);
                }
                let val = src[off];
                off += 1;
                for d in &mut dst[cur..cur + rep] {
                    *d ^= val;
                }
                cur += rep;
            }
        }
    }
    Ok(off)
}

/// Bit index inside `changed_planes_mask` (plane-0 of layers 0..=5 sit in bits 0..=5).
#[inline]
pub const fn plane_bit(layer: usize, plane: usize) -> u64 {
    1u64 << (plane * NUM_LAYERS + layer)
}

/// Encode planar XOR delta `prev ^ curr` over `(W_rec, H_spatial)`.
/// Returns empty `Vec` immediately when `curr.cells() == 0` (`0 B` on pure console beats).
pub fn encode_spatial_xor(
    prev: &Screen,
    curr: &Screen,
    row_range: Option<(u16, u16)>,
) -> Vec<u8> {
    let rows = usize::from(curr.rows);
    let cols = usize::from(curr.cols);
    let cells = rows * cols;
    if cells == 0 {
        return Vec::new();
    }
    let (lo, hi) = match row_range {
        Some((r0, r1)) => (
            usize::from(r0).min(rows) * cols,
            (usize::from(r1).min(rows.saturating_sub(1)) + 1) * cols,
        ),
        None => (0, cells),
    };
    encode_cell_xor(prev, curr, Some((lo, hi)))
}

pub(super) fn encode_cell_xor(prev: &Screen, curr: &Screen, bounds: Option<(usize, usize)>) -> Vec<u8> {
    let cells = curr.cells();
    let (lo, hi) = bounds.unwrap_or((0, cells));
    let hi = hi.min(cells);
    if lo >= hi { return Vec::new(); }
    let mut changed: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut mask = 0u64;
    let mut xor_buf = Vec::new();

    for p in 0..MAX_PLANES {
        for l in 0..NUM_LAYERS {
            let max_p = prev.layers[l].plane_count().max(curr.layers[l].plane_count()).min(MAX_PLANES);
            if p >= max_p {
                continue;
            }
            let pa = prev.plane(l, p);
            let pb = curr.plane(l, p);
            if !plane_differs(pa, pb, lo, hi) {
                continue;
            }
            let mut enc = Vec::new();
            if let (None, Some(b)) = (pa, pb) {
                // A snapshot has a zero baseline. Trailing zeros are implicit.
                encode_plane_xor(&b[..b.len().min(cells)], &mut enc);
            } else if let Some((a, b)) = pa.zip(pb).filter(|(a, b)| a.len() >= cells && b.len() >= cells)
            {
                let Some(span) = super::layers_copy::changed_span(&a[lo..hi], &b[lo..hi]) else { continue };
                let span = lo + span.start..lo + span.end;
                xor_buf.clear();
                xor_buf.extend(a[span.clone()].iter().zip(&b[span.clone()]).map(|(x, y)| x ^ y));
                encode_plane_after(span.start, &xor_buf, &mut enc);
            } else {
                xor_buf.clear();
                xor_buf.resize(cells, 0);
                if let Some(a) = pa {
                    let take = a.len().min(cells);
                    xor_buf[..take].copy_from_slice(&a[..take]);
                }
                if let Some(b) = pb {
                    for (x, &bv) in xor_buf.iter_mut().zip(b) {
                        *x ^= bv;
                    }
                }
                encode_plane_xor(&xor_buf, &mut enc);
            }
            if !enc.is_empty() {
                let bit = plane_bit(l, p);
                mask |= bit;
                changed.push((bit, enc));
            }
        }
    }

    if mask == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    put_varint(&mut out, mask);
    let single = changed.len() == 1;
    for (_, enc) in changed {
        if !single {
            put_varint(&mut out, enc.len() as u64);
        }
        out.extend_from_slice(&enc);
    }
    out
}

/// Detect a vertical scroll in `prev -> curr` and encode as a bijective circular
/// row rotation `[top..=bot]` by `k` plus a residual planar XOR delta.
/// Returns `Some((top, bot, k, xor_payload))` only when strictly smaller than `raw_xor_len`.
pub fn detect_spatial_rotate(
    prev: &Screen,
    curr: &Screen,
    raw_xor_len: usize,
) -> Option<(u16, u16, i16, Vec<u8>)> {
    if raw_xor_len < 256 || prev.rows != curr.rows || prev.cols != curr.cols || prev.rows < 4 {
        return None;
    }
    let rows = usize::from(prev.rows);
    let mut ph = Vec::with_capacity(rows);
    let mut ch = Vec::with_capacity(rows);
    let mut pb = Vec::with_capacity(rows);
    for r in 0..prev.rows {
        ph.push(prev.row_hash64(r));
        ch.push(curr.row_hash64(r));
        pb.push(prev.row_is_blank(r));
    }
    let mut top = 0usize;
    while top < rows && ph[top] == ch[top] {
        top += 1;
    }
    if top >= rows {
        return None;
    }
    let mut bot = rows - 1;
    while bot > top && ph[bot] == ch[bot] {
        bot -= 1;
    }
    let span = bot - top + 1;
    if span < 4 {
        return None;
    }
    let max_k = (span / 2).min(12) as i32;
    let mut best_k = 0i32;
    let mut best_matches = 0usize;
    let mut best_bounds = (top, bot);
    for k in -max_k..=max_k {
        if k == 0 {
            continue;
        }
        let ak = k.unsigned_abs() as usize;
        let mut matched = 0usize;
        let mut lo = usize::MAX;
        let mut hi = 0usize;
        for r in top..=(bot - ak) {
            let (pr, cr) = if k > 0 { (r + ak, r) } else { (r, r + ak) };
            if !pb[pr] && ph[pr] == ch[cr] {
                matched += 1;
                lo = lo.min(pr.min(cr));
                hi = hi.max(pr.max(cr));
            }
        }
        if matched > best_matches {
            best_matches = matched;
            best_k = k;
            best_bounds = (lo, hi);
        }
    }
    if best_matches < 3 {
        return None;
    }
    let (rt, rb) = best_bounds;
    if rb <= rt {
        return None;
    }
    let mut rot = prev.clone();
    rot.rotate_rows(rt as u16, rb as u16, best_k);
    let delta = encode_spatial_xor(&rot, curr, None);
    if delta.len() + 24 < raw_xor_len {
        Some((rt as u16, rb as u16, best_k as i16, delta))
    } else {
        None
    }
}

/// Dense temporal XOR can destroy the repeated gradients in TrueColor frames.
/// Only pay for a trial snapshot above two encoded bytes per cell. Allow
/// some RLE growth for better matches across snapshots in the same block.
pub(super) fn prefer_snapshot(grid: &Screen, delta: usize) -> bool {
    use super::layers::{L_BG, L_FG};
    grid.cells() >= 256
        && delta / 2 >= grid.cells()
        && (grid.plane(L_FG, 2).is_some() || grid.plane(L_BG, 2).is_some())
        && encode_spatial_keyframe(grid).len() <= delta + delta / 4
}

/// Encode a Full Spatial Keyframe against an all-zero baseline.
pub fn encode_spatial_keyframe(grid: &Screen) -> Vec<u8> {
    if grid.cells() == 0 {
        return Vec::new();
    }
    let empty = Screen::new(grid.rows, grid.cols);
    encode_spatial_xor(&empty, grid, None)
}

/// Apply a planar XOR spatial payload to `grid` in place (symmetric forward & backward!).
pub fn apply_spatial_xor(grid: &mut Screen, payload: &[u8]) -> Result<()> {
    apply_planes(grid, payload, |dst, src| apply_plane_xor(dst, src).map(drop))
}

fn apply_planes(
    grid: &mut Screen,
    payload: &[u8],
    mut apply: impl FnMut(&mut [u8], &[u8]) -> Result<()>,
) -> Result<()> {
    if payload.is_empty() || grid.cells() == 0 {
        return Ok(());
    }
    let (mask, mut off) = get_varint(payload).ok_or(Error::Corrupt)?;
    let single = mask.count_ones() == 1;
    let mut remaining = mask & ((1 << (MAX_PLANES * NUM_LAYERS)) - 1);
    while remaining != 0 {
        let bit = remaining.trailing_zeros() as usize;
        remaining &= remaining - 1;
        let slice = if single {
            let rem = &payload[off..];
            off = payload.len();
            rem
        } else {
            let (len, n) = get_varint(&payload[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
            if off + len > payload.len() {
                return Err(Error::Corrupt);
            }
            let sub = &payload[off..off + len];
            off += len;
            sub
        };
        apply(grid.plane_mut(bit % NUM_LAYERS, bit / NUM_LAYERS), slice)?;
    }
    Ok(())
}

#[inline]
fn plane_differs(pa: Option<&[u8]>, pb: Option<&[u8]>, lo: usize, hi: usize) -> bool {
    match (pa, pb) {
        (None, None) => false,
        (Some(a), None) => a.iter().skip(lo).take(hi.saturating_sub(lo)).any(|&x| x != 0),
        (None, Some(b)) => b.iter().skip(lo).take(hi.saturating_sub(lo)).any(|&x| x != 0),
        (Some(a), Some(b)) if hi <= a.len().min(b.len()) => lo < hi && a[lo..hi] != b[lo..hi],
        (Some(a), Some(b)) => {
            let max_end = hi.min(a.len().max(b.len()));
            for idx in lo..max_end {
                let av = a.get(idx).copied().unwrap_or(0);
                let bv = b.get(idx).copied().unwrap_or(0);
                if av != bv {
                    return true;
                }
            }
            false
        }
    }
}

/// Reuse dense plane decodes across forward playback and random seeks.
/// Sparse runs are cheaper to execute directly. Bound both data and metadata.
#[derive(Default)]
pub(super) struct PlaneCache {
    entries: std::collections::HashMap<(usize, u64), CachedPlane>,
    bytes: usize,
}

struct CachedPlane {
    encoded: Box<[u8]>,
    delta: Box<[u8]>,
}

impl PlaneCache {
    pub(super) fn apply(&mut self, grid: &mut Screen, payload: &[u8]) -> Result<()> {
        apply_planes(grid, payload, |dst, src| self.apply_one(dst, src))
    }

    fn apply_one(&mut self, dst: &mut [u8], src: &[u8]) -> Result<()> {
        const LIMIT: usize = 2 * 1024 * 1024;
        if src.len() < 256 || src.len() < dst.len() / 8 || src.len() + dst.len() > LIMIT {
            return apply_plane_xor(dst, src).map(drop);
        }
        // A sample selects a candidate only. Verify all bytes and geometry
        // since callers can replace records or replay unrelated live streams.
        let mid = src.len() / 2;
        let key = (src.len(), u64::from_le_bytes(src[mid..mid + 8].try_into().unwrap()));
        let hit = self.entries.get(&key).filter(|p| {
            p.delta.len() == dst.len() && &*p.encoded == src
        });
        let plane = if let Some(hit) = hit {
            hit
        } else {
            let mut delta = vec![0; dst.len()];
            apply_plane_xor(&mut delta, src)?;
            let size = src.len() + dst.len();
            if self.bytes + size > LIMIT || self.entries.len() >= 1024 {
                self.entries.clear();
                self.bytes = 0;
            }
            self.bytes += size;
            let plane = CachedPlane { encoded: src.into(), delta: delta.into_boxed_slice() };
            self.entries.insert(key, plane);
            &self.entries[&key]
        };
        for (d, &b) in dst.iter_mut().zip(plane.delta.iter()) {
            *d ^= b;
        }
        Ok(())
    }
}
