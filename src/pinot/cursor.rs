//! Resting cursor, independent of the damage stream write offset.
//! The grid dimensions select the width, so there is no length byte.
use super::layers::CursorState;
use super::{get_varint, put_varint};
use crate::{Error, Result};

fn widths(rows: u16, cols: u16) -> (usize, u32) {
    if rows <= 128 && cols <= 512 {
        (2, 9)
    } else if rows <= 2048 && cols <= 8192 {
        (3, 13)
    } else {
        (4, 16)
    }
}

impl CursorState {
    pub(super) fn write(self, out: &mut Vec<u8>, (rows, cols): (u16, u16)) {
        match self {
            Self::Logical { byte_offset, flags } => {
                out.push(flags & 127);
                put_varint(out, u64::from(byte_offset));
            }
            Self::Spatial { row, col, flags } => {
                let (n, shift) = widths(rows, cols);
                out.push(128 | flags);
                let address = (u32::from(row) << shift) | u32::from(col);
                out.extend_from_slice(&address.to_le_bytes()[..n]);
            }
        }
    }
    pub(super) fn read(src: &[u8], (rows, cols): (u16, u16)) -> Result<(Self, usize)> {
        let (&tag, src) = src.split_first().ok_or(Error::Corrupt)?;
        let flags = tag & 127;
        if tag < 128 {
            let (value, n) = get_varint(src).ok_or(Error::Corrupt)?;
            let byte_offset = u32::try_from(value).map_err(|_| Error::Corrupt)?;
            return Ok((Self::Logical { byte_offset, flags }, 1 + n));
        }
        let (n, shift) = widths(rows, cols);
        let mut data = [0; 4];
        data[..n].copy_from_slice(src.get(..n).ok_or(Error::Corrupt)?);
        let value = u32::from_le_bytes(data);
        let row = (value >> shift) as u16;
        let col = (value & ((1 << shift) - 1)) as u16;
        if row >= rows || col >= cols {
            return Err(Error::Corrupt);
        }
        Ok((Self::Spatial { row, col, flags }, 1 + n))
    }
}
