//! A direct difference may begin with F4. Apply its permutation before
//! the residual and undo the residual before reversing the permutation.
use super::{
    block::{opcode, BeatOp},
    layers::Screen,
    rle::{apply_spatial_xor, encode_cell_xor, encode_spatial_xor},
};
use crate::{Error, Result};

pub(super) fn apply(grid: &mut Screen, payload: &[u8], reverse: bool) -> Result<()> {
    if payload.first() != Some(&opcode::SPATIAL_ROTATE) {
        return apply_spatial_xor(grid, payload);
    }
    let (
        BeatOp::SpatialRotate {
            top,
            bot,
            k,
            xor_payload,
        },
        n,
    ) = BeatOp::decode(payload)?
    else {
        return Err(Error::Corrupt);
    };
    if n != payload.len() || top >= bot || bot >= grid.rows || k == 0 {
        return Err(Error::Corrupt);
    }
    if reverse {
        apply_spatial_xor(grid, &xor_payload)?;
        grid.rotate_rows(top, bot, -i32::from(k));
    } else {
        grid.rotate_rows(top, bot, i32::from(k));
        apply_spatial_xor(grid, &xor_payload)?;
    }
    Ok(())
}

fn var_len(n: usize) -> usize {
    (usize::BITS - n.leading_zeros()).max(1).div_ceil(7) as usize
}

pub(super) fn cost(top: u16, bot: u16, k: i16, bytes: usize) -> usize {
    let zz = ((i32::from(k) << 1) ^ (i32::from(k) >> 31)) as usize;
    1 + var_len(top.into()) + var_len(bot.into()) + var_len(zz) + var_len(bytes) + bytes
}

/// Detect a vertical scroll in `prev -> curr` and encode as a bijective circular
/// row rotation `[top..=bot]` by `k` plus a residual cell XOR delta.
/// Returns `Some((top, bot, k, xor_payload))` only when strictly smaller than `raw_xor_len`.
pub fn detect_spatial_rotate(
    prev: &mut Screen,
    curr: &Screen,
    raw_xor_len: usize,
) -> Option<(u16, u16, i16, Vec<u8>)> {
    if raw_xor_len <= 5 || prev.rows != curr.rows || prev.cols != curr.cols || prev.rows < 4 {
        return None;
    }
    let rows = usize::from(prev.rows);
    let cols = usize::from(prev.cols);
    let same = |p: usize, c: usize| {
        let (a, b) = (p * cols, c * cols);
        prev.data[a..a + cols]
            .iter()
            .zip(&curr.data[b..b + cols])
            .all(|(l, r)| l == r)
    };
    let mut top = 0usize;
    while top < rows && same(top, top) {
        top += 1;
    }
    if top >= rows {
        return None;
    }
    let mut bot = rows - 1;
    while bot > top && same(bot, bot) {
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
            if same(pr, cr) && !prev.row_is_blank(pr as u16) {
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
    prev.rotate_rows(rt as u16, rb as u16, best_k);
    let delta = encode_spatial_xor(prev, curr, None);
    prev.rotate_rows(rt as u16, rb as u16, -best_k);
    if cost(rt as u16, rb as u16, best_k as i16, delta.len()) < raw_xor_len {
        Some((rt as u16, rb as u16, best_k as i16, delta))
    } else {
        None
    }
}

pub(super) fn direct(
    kf: &mut Screen,
    current: &Screen,
    bounds: Option<(usize, usize)>,
    shifted: bool,
    previous: Option<&[u8]>,
) -> Vec<u8> {
    if !shifted {
        if let Some(bytes) = previous.filter(|b| b.first() == Some(&opcode::SPATIAL_ROTATE)) {
            if let Ok((BeatOp::SpatialRotate { top, bot, k, .. }, _)) = BeatOp::decode(bytes) {
                kf.rotate_rows(top, bot, k.into());
                let xor_payload = encode_cell_xor(kf, current, None);
                kf.rotate_rows(top, bot, -i32::from(k));
                let price = cost(top, bot, k, xor_payload.len());
                let raw = super::rle::encode_until(kf, current, bounds, price);
                if raw.len() <= price {
                    return raw;
                }
                let mut result = Vec::with_capacity(price);
                BeatOp::SpatialRotate {
                    top,
                    bot,
                    k,
                    xor_payload,
                }
                .encode(&mut result);
                return result;
            }
        }
    }
    let mut bytes = encode_cell_xor(kf, current, bounds);
    if shifted {
        if let Some((top, bot, k, xor_payload)) = detect_spatial_rotate(kf, current, bytes.len()) {
            bytes.clear();
            BeatOp::SpatialRotate {
                top,
                bot,
                k,
                xor_payload,
            }
            .encode(&mut bytes);
        }
    }
    bytes
}
