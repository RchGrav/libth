//! Section 4.3 100%-dense 8-bit forward-jump / literal / repeat planar XOR bytecode.
//!
//! Opcodes:
//! - `0x00..=0x7E` `JUMP_SHORT`: skip `op + 1` (`1..=127`) zero bytes in 1 byte.
//! - `0x7F + varint(jump - 128)` `JUMP_LONG`: skip `>= 128` zero bytes (`200` -> `[0x7F, 0x48]`).
//! - `0x80..=0xDF` `LIT_RUN`: XOR-apply `(op - 0x80) + 1` (`1..=96`) literal non-zero bytes.
//! - `0xE0..=0xFE` `REP_SHORT`: repeat 1 non-zero byte `(op - 0xE0) + 3` (`3..=33`) times.
//! - `0xFF + varint(rep - 34) + byte` `REP_LONG`: repeat 1 non-zero byte `>= 34` times.
//! - Implicit end-of-plane skip: trailing zeros emit 0 bytes.

use super::layers::{FrameState, MAX_PLANES, NUM_LAYERS};
use super::{get_varint, put_varint};
use crate::{Error, Result};

/// Encode a single XOR plane slice into Section 4.3 bytecode.
pub fn encode_plane_xor(xor: &[u8], out: &mut Vec<u8>) {
    let n = xor.len();
    let mut i = 0usize;
    while i < n {
        // Count leading zeros.
        let mut z = 0usize;
        while i + z < n && xor[i + z] == 0 {
            z += 1;
        }
        if i + z == n {
            // Implicit end-of-plane skip.
            break;
        }
        if z > 0 {
            if z <= 127 {
                out.push((z - 1) as u8);
            } else {
                out.push(0x7f);
                put_varint(out, (z - 128) as u64);
            }
            i += z;
        }
        // Check for a repeat run of length >= 3 of a non-zero byte.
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
        // Emit a literal run of non-zero bytes stopping before a 0 or >= 3 repeat.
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

/// XOR-decode Section 4.3 bytecode directly onto `dst` in-place.
/// Returns the number of bytes consumed from `src`.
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

/// Bit index inside `changed_planes_mask` (2 screens * 6 layers * 4 planes = 48 bits).
#[inline]
pub const fn plane_bit(screen: usize, layer: usize, plane: usize) -> u64 {
    1u64 << ((screen * NUM_LAYERS + layer) * MAX_PLANES + plane)
}

/// Compute and encode the planar XOR delta `prev ^ curr` across all layers and planes.
/// If `row_range` is provided, only scans rows `r0..=r1` on the active screen.
pub fn encode_frame_xor(
    prev: &FrameState,
    curr: &FrameState,
    row_range: Option<(u16, u16)>,
) -> Vec<u8> {
    let rows = usize::from(curr.rows());
    let cols = usize::from(curr.cols());
    let cells = rows * cols;
    let (scan_lo, scan_hi) = match row_range {
        Some((r0, r1)) => (usize::from(r0) * cols, (usize::from(r1).min(rows.saturating_sub(1)) + 1) * cols),
        None => (0, cells),
    };
    let mut changed: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut mask = 0u64;
    let mut xor_buf = Vec::new();

    for s in 0..2 {
        let sp = &prev.screens[s];
        let sc = &curr.screens[s];
        for l in 0..NUM_LAYERS {
            let max_p = sp.layers[l].plane_count().max(sc.layers[l].plane_count()).min(MAX_PLANES);
            for p in 0..max_p {
                let pa = sp.plane(l, p);
                let pb = sc.plane(l, p);
                let (lo, hi) = if s == usize::from(curr.active & 1) {
                    (scan_lo, scan_hi)
                } else {
                    (0, cells)
                };
                if !plane_differs(pa, pb, lo, hi) {
                    continue;
                }
                xor_buf.clear();
                xor_buf.resize(cells, 0);
                if let Some(a) = pa {
                    let take = a.len().min(cells);
                    xor_buf[..take].copy_from_slice(&a[..take]);
                }
                if let Some(b) = pb {
                    let take = b.len().min(cells);
                    for (x, &bv) in xor_buf[..take].iter_mut().zip(&b[..take]) {
                        *x ^= bv;
                    }
                }
                if xor_buf.iter().all(|&x| x == 0) {
                    continue;
                }
                let mut enc = Vec::new();
                encode_plane_xor(&xor_buf, &mut enc);
                if !enc.is_empty() {
                    let bit = plane_bit(s, l, p);
                    mask |= bit;
                    changed.push((bit, enc));
                }
            }
        }
    }

    let mut out = Vec::new();
    if mask == 0 {
        return out;
    }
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

/// Encode a Full Keyframe `B_K` against an all-zero baseline.
pub fn encode_full_keyframe(frame: &FrameState) -> Vec<u8> {
    let empty = FrameState::new(frame.rows(), frame.cols());
    encode_frame_xor(&empty, frame, None)
}

/// Apply a planar XOR frame payload to `state` in place (symmetric forward & backward!).
pub fn apply_frame_xor(state: &mut FrameState, payload: &[u8]) -> Result<()> {
    if payload.is_empty() {
        return Ok(());
    }
    let (mask, mut off) = get_varint(payload).ok_or(Error::Corrupt)?;
    let single = mask.count_ones() == 1;
    for (s, screen) in state.screens.iter_mut().enumerate() {
        for l in 0..NUM_LAYERS {
            for p in 0..MAX_PLANES {
                if (mask & plane_bit(s, l, p)) == 0 {
                    continue;
                }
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
                let dst = screen.plane_mut(l, p);
                apply_plane_xor(dst, slice)?;
            }
        }
    }
    Ok(())
}

#[inline]
fn plane_differs(pa: Option<&[u8]>, pb: Option<&[u8]>, lo: usize, hi: usize) -> bool {
    match (pa, pb) {
        (None, None) => false,
        (Some(a), None) => a.iter().skip(lo).take(hi.saturating_sub(lo)).any(|&x| x != 0),
        (None, Some(b)) => b.iter().skip(lo).take(hi.saturating_sub(lo)).any(|&x| x != 0),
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
