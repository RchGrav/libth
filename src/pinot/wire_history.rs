//! Handshake and `DN_HISTORY` slice codecs for `PNSTRM02`.

use super::logical::{LineRecord, Osc8Table};
use super::{get_varint, put_varint, MAGIC_STREAM};
use crate::{Error, Result};

pub fn encode_handshake(cap_bits: u8) -> [u8; 9] {
    let mut out = [0u8; 9];
    out[..8].copy_from_slice(MAGIC_STREAM);
    out[8] = cap_bits;
    out
}

pub fn decode_handshake(src: &[u8]) -> Result<Option<u8>> {
    if src.len() < 9 {
        if !src.is_empty() && src[..src.len().min(8)] != MAGIC_STREAM[..src.len().min(8)] {
            return Err(Error::Corrupt);
        }
        return Ok(None);
    }
    if &src[..8] != MAGIC_STREAM {
        return Err(Error::Corrupt);
    }
    Ok(Some(src[8]))
}

/// Encode a `DN_HISTORY` unwrapped `LOGICAL_ARENA` slice response for `thalt_slot`.
/// Concealed canonical tails ride automatically inside each compact `LineRecord`.
pub fn encode_history_slice(
    thalt_slot: u32,
    start_line: u64,
    osc8: &Osc8Table,
    lines: &[LineRecord],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&thalt_slot.to_le_bytes());
    out.extend_from_slice(&start_line.to_le_bytes());
    osc8.encode(&mut out);
    put_varint(&mut out, lines.len() as u64);
    for l in lines {
        l.encode_compact(&mut out);
    }
    out
}

pub type HistorySlice = (u32, u64, Osc8Table, Vec<LineRecord>);

pub fn decode_history_slice(src: &[u8]) -> Result<HistorySlice> {
    if src.len() < 14 {
        return Err(Error::Corrupt);
    }
    let thalt_slot = u32::from_le_bytes(src[0..4].try_into().unwrap());
    let start_line = u64::from_le_bytes(src[4..12].try_into().unwrap());
    let (osc8, mut off) = Osc8Table::decode(&src[12..])?;
    off += 12;
    let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
    off += n;
    let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
    let mut lines = Vec::with_capacity(cnt);
    for _ in 0..cnt {
        let (l, m) = LineRecord::decode_compact(&src[off..])?;
        off += m;
        lines.push(l);
    }
    Ok((thalt_slot, start_line, osc8, lines))
}
