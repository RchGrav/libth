//! Backwards-compatible `DN_FRAG` (`0x07`) chunking and reassembly for `PNSTRM01`
//! payloads exceeding `MAX_WIRE_PAYLOAD` (e.g., `512x512` 6-plane grids = `1,572,864 B`).
//!
//! - Standard frames (`payload.len() <= MAX_WIRE_PAYLOAD`) encode identically to
//!   single legacy `PNSTRM01` packets with zero overhead.
//! - Oversized downstream frames split into `DN_FRAG` envelopes carrying:
//!   `[orig_tag: u8, transfer_id: u32 LE, total_len: u32 LE, offset: u32 LE, slice...]`.
//! - Every fragment payload is strictly `<= MAX_WIRE_PAYLOAD`, and reassembly
//!   enforces `MAX_REASSEMBLED_PAYLOAD` (`32 MiB`) and contiguous offsets.

use super::wire::{tag, WireFrame};
use super::MAX_WIRE_PAYLOAD;
use crate::{Error, Result};

/// Fixed header length inside a `DN_FRAG` payload (`orig_tag` + 3x `u32 LE`).
pub const FRAG_HEADER_LEN: usize = 13;
/// Maximum raw bytes per `DN_FRAG` slice so `FRAG_HEADER_LEN + slice <= MAX_WIRE_PAYLOAD`.
pub const MAX_FRAG_DATA: usize = MAX_WIRE_PAYLOAD - FRAG_HEADER_LEN;
/// Hard cap on total reassembled frame payload size (`32 MiB`).
pub const MAX_REASSEMBLED_PAYLOAD: usize = 32 * 1024 * 1024;
/// Hard cap on `UP_PASTE` payload bytes (`8 MiB`, safely under `16 MiB` queue caps).
pub const MAX_PASTE_BYTES: usize = 8 * 1024 * 1024;

#[inline]
pub const fn is_chunkable_tag(orig_tag: u8) -> bool {
    matches!(
        orig_tag,
        tag::DN_FRAME
            | tag::DN_DICT
            | tag::DN_HISTORY
            | tag::DN_SPOOL_CHUNK
            | tag::DN_TIMED_FRAME
            | tag::DN_SIDECAR
            | tag::UP_PASTE
    )
}

/// Split an encoded `(tag, payload)` into 1 legacy packet (when `<= MAX_WIRE_PAYLOAD`)
/// or multiple `DN_FRAG` packets (when oversized).
pub fn encode_tag_packets(orig_tag: u8, payload: &[u8], next_transfer_id: &mut u32) -> Vec<Vec<u8>> {
    if payload.len() <= MAX_WIRE_PAYLOAD {
        let mut out = Vec::with_capacity(payload.len() + 10);
        out.push(orig_tag);
        super::put_varint(&mut out, payload.len() as u64);
        out.extend_from_slice(payload);
        return vec![out];
    }
    let tid = *next_transfer_id;
    *next_transfer_id = next_transfer_id.wrapping_add(1);
    let total_len = u32::try_from(payload.len()).expect("wire payload exceeds u32::MAX");
    let mut packets = Vec::with_capacity(payload.len().div_ceil(MAX_FRAG_DATA));
    let mut offset = 0usize;
    while offset < payload.len() {
        let end = (offset + MAX_FRAG_DATA).min(payload.len());
        let frag = WireFrame::Frag {
            orig_tag,
            transfer_id: tid,
            total_len,
            offset: offset as u32,
            data: payload[offset..end].to_vec(),
        };
        packets.push(frag.encode());
        offset = end;
    }
    packets
}

struct ActiveTransfer {
    orig_tag: u8,
    transfer_id: u32,
    total_len: usize,
    buf: Vec<u8>,
}

/// Incremental receiver-side reassembler for `DN_FRAG` envelopes.
/// Non-fragmented frames pass straight through untouched.
#[derive(Default)]
pub struct WireReassembler {
    active: Option<ActiveTransfer>,
}

impl WireReassembler {
    pub const fn new() -> Self {
        Self { active: None }
    }

    pub fn reset(&mut self) {
        self.active = None;
    }

    pub fn has_pending(&self) -> bool {
        self.active.is_some()
    }

    /// Feed a single decoded `WireFrame`, returning `Ok(Some(frame))` once complete.
    pub fn feed_frame(&mut self, frame: WireFrame) -> Result<Option<WireFrame>> {
        let WireFrame::Frag {
            orig_tag,
            transfer_id,
            total_len,
            offset,
            data,
        } = frame
        else {
            return Ok(Some(frame));
        };

        if !is_chunkable_tag(orig_tag) || data.is_empty() {
            self.active = None;
            return Err(Error::Corrupt);
        }
        let total = usize::try_from(total_len).map_err(|_| Error::BudgetExceeded)?;
        if total == 0 || total > MAX_REASSEMBLED_PAYLOAD || (orig_tag == tag::UP_PASTE && total > MAX_PASTE_BYTES) {
            self.active = None;
            return Err(Error::BudgetExceeded);
        }
        let off = usize::try_from(offset).map_err(|_| Error::Corrupt)?;
        if off.checked_add(data.len()).is_none_or(|end| end > total) {
            self.active = None;
            return Err(Error::Corrupt);
        }

        if off == 0 {
            let mut buf = Vec::with_capacity(total.min(MAX_WIRE_PAYLOAD * 2));
            buf.extend_from_slice(&data);
            self.active = Some(ActiveTransfer {
                orig_tag,
                transfer_id,
                total_len: total,
                buf,
            });
        } else {
            let Some(cur) = self.active.as_mut() else {
                return Err(Error::Corrupt);
            };
            if cur.orig_tag != orig_tag
                || cur.transfer_id != transfer_id
                || cur.total_len != total
                || cur.buf.len() != off
            {
                self.active = None;
                return Err(Error::Corrupt);
            }
            cur.buf.extend_from_slice(&data);
        }

        let done = self
            .active
            .as_ref()
            .is_some_and(|c| c.buf.len() == c.total_len);
        if done {
            let finished = self.active.take().unwrap();
            let decoded = WireFrame::decode_payload(finished.orig_tag, &finished.buf)?;
            return Ok(Some(decoded));
        }
        Ok(None)
    }

    /// Decode the next complete `WireFrame` from `rx`, draining consumed wire bytes.
    pub fn decode_next(&mut self, rx: &mut Vec<u8>) -> Result<Option<WireFrame>> {
        loop {
            let Some((raw, used)) = WireFrame::decode(rx)? else {
                return Ok(None);
            };
            rx.drain(..used);
            if let Some(complete) = self.feed_frame(raw)? {
                return Ok(Some(complete));
            }
        }
    }
}
