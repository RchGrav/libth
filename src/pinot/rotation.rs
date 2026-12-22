//! A direct difference may begin with F4. Apply its permutation before
//! the residual and undo the residual before reversing the permutation.
use super::{
    block::{opcode, BeatOp},
    layers::Screen,
    rle::{apply_spatial_xor, detect_spatial_rotate, encode_cell_xor},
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

pub(super) fn direct(
    base: &mut Screen,
    current: &Screen,
    bounds: Option<(usize, usize)>,
    shifted: bool,
    previous: Option<&[u8]>,
) -> Vec<u8> {
    // A small edit after a scroll usually preserves its permutation.
    // Reprice the residual first. Stop encoding the unshifted candidate
    // as soon as it cannot win. A fresh scroll still gets a fresh fit.
    if !shifted {
        if let Some(bytes) = previous.filter(|b| b.first() == Some(&opcode::SPATIAL_ROTATE)) {
            if let Ok((BeatOp::SpatialRotate { top, bot, k, .. }, _)) = BeatOp::decode(bytes) {
                base.rotate_rows(top, bot, k.into());
                let xor_payload = encode_cell_xor(base, current, None);
                base.rotate_rows(top, bot, -i32::from(k));
                let price = cost(top, bot, k, xor_payload.len());
                let raw = super::rle::encode_until(base, current, bounds, price);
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
    let mut bytes = encode_cell_xor(base, current, bounds);
    if shifted {
        if let Some((top, bot, k, xor_payload)) = detect_spatial_rotate(base, current, bytes.len())
        {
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
