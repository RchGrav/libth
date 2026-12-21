//! `PINOT001` archive container with `PNSB` compressed scrollback section,
//! `PNIX` footer index, and codec 0/1/2 support.

use super::block::PinotBlock;
use super::scrollback::ScrollbackStream;
use super::{Codec, MAGIC_ARCHIVE, MAGIC_INDEX};
use crate::{Error, Result};

/// Compressed scrollback section magic (`PNSB`).
pub const MAGIC_SCROLLBACK: &[u8; 4] = b"PNSB";

/// One `PNIX` footer index entry mapping `block_index` to file offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub block_index: u32,
    pub file_offset: u64,
    pub active_keyframe_block_offset: u64,
}

/// Complete decoded or assembled `PINOT001` archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinotArchive {
    pub codec: Codec,
    pub initial_rows: u16,
    pub initial_cols: u16,
    pub total_beats: u64,
    pub blocks: Vec<PinotBlock>,
    pub scrollback: ScrollbackStream,
    pub index: Vec<IndexEntry>,
}

impl PinotArchive {
    pub fn new(rows: u16, cols: u16, codec: Codec) -> Self {
        Self {
            codec,
            initial_rows: rows,
            initial_cols: cols,
            total_beats: 0,
            blocks: Vec::new(),
            scrollback: ScrollbackStream::default(),
            index: Vec::new(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_with_dict(&[])
    }

    pub fn encode_with_dict(&self, dict: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_ARCHIVE);
        out.push(1); // format version
        out.push(self.codec as u8);
        out.extend_from_slice(&self.initial_rows.to_le_bytes());
        out.extend_from_slice(&self.initial_cols.to_le_bytes());
        out.extend_from_slice(&self.total_beats.to_le_bytes());

        let mut index = Vec::with_capacity(self.blocks.len());
        let mut last_kf_offset = 0u64;
        for blk in &self.blocks {
            let file_offset = out.len() as u64;
            if blk.records.iter().any(|r| r.is_keyframe()) {
                last_kf_offset = file_offset;
            }
            index.push(IndexEntry {
                block_index: blk.block_index,
                file_offset,
                active_keyframe_block_offset: last_kf_offset,
            });
            let raw = blk.encode();
            let raw_len = raw.len() as u32;
            let (stored_codec, payload) = compress_block(&raw, self.codec, dict)?;
            out.push(stored_codec as u8);
            out.extend_from_slice(&raw_len.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&payload);
        }

        // Write `PNSB` compressed scrollback section.
        let scrollback_offset = out.len() as u64;
        let sb_raw = self.scrollback.encode();
        let (sb_codec, sb_payload) = compress_block(&sb_raw, self.codec, dict)?;
        out.extend_from_slice(MAGIC_SCROLLBACK);
        out.push(sb_codec as u8);
        out.extend_from_slice(&(sb_raw.len() as u32).to_le_bytes());
        out.extend_from_slice(&(sb_payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&sb_payload);

        // Write `PNIX` footer index.
        let index_offset = out.len() as u64;
        out.extend_from_slice(MAGIC_INDEX);
        out.extend_from_slice(&(index.len() as u32).to_le_bytes());
        for e in &index {
            out.extend_from_slice(&e.block_index.to_le_bytes());
            out.extend_from_slice(&e.file_offset.to_le_bytes());
            out.extend_from_slice(&e.active_keyframe_block_offset.to_le_bytes());
        }
        // Trailer (20B): scrollback_offset: u64 | index_offset: u64 | "PNIX"
        out.extend_from_slice(&scrollback_offset.to_le_bytes());
        out.extend_from_slice(&index_offset.to_le_bytes());
        out.extend_from_slice(MAGIC_INDEX);
        Ok(out)
    }

    pub fn decode(src: &[u8]) -> Result<Self> {
        Self::decode_with_dict(src, &[])
    }

    pub fn decode_with_dict(src: &[u8], dict: &[u8]) -> Result<Self> {
        // Header (22B) + footer trailer (20B: u64 sb_off + u64 idx_off + "PNIX")
        if src.len() < 42 || &src[..8] != MAGIC_ARCHIVE {
            return Err(Error::Corrupt);
        }
        if src[8] != 1 {
            return Err(Error::Unsupported);
        }
        let codec = Codec::from_u8(src[9]).ok_or(Error::Corrupt)?;
        let initial_rows = u16::from_le_bytes([src[10], src[11]]);
        let initial_cols = u16::from_le_bytes([src[12], src[13]]);
        let total_beats = u64::from_le_bytes(src[14..22].try_into().unwrap());

        if &src[src.len() - 4..] != MAGIC_INDEX {
            return Err(Error::Corrupt);
        }
        let sb_offset = u64::from_le_bytes(src[src.len() - 20..src.len() - 12].try_into().unwrap()) as usize;
        let index_offset = u64::from_le_bytes(src[src.len() - 12..src.len() - 4].try_into().unwrap()) as usize;
        if sb_offset < 22 || sb_offset > index_offset || index_offset + 8 > src.len() - 20 {
            return Err(Error::Corrupt);
        }
        if &src[sb_offset..sb_offset + 4] != MAGIC_SCROLLBACK
            || &src[index_offset..index_offset + 4] != MAGIC_INDEX
        {
            return Err(Error::Corrupt);
        }

        // Decode `PNSB` scrollback section.
        if sb_offset + 13 > index_offset {
            return Err(Error::Corrupt);
        }
        let sb_codec = Codec::from_u8(src[sb_offset + 4]).ok_or(Error::Corrupt)?;
        let sb_raw_len = u32::from_le_bytes(src[sb_offset + 5..sb_offset + 9].try_into().unwrap()) as usize;
        let sb_comp_len = u32::from_le_bytes(src[sb_offset + 9..sb_offset + 13].try_into().unwrap()) as usize;
        if sb_offset + 13 + sb_comp_len > index_offset {
            return Err(Error::Corrupt);
        }
        let sb_raw = decompress_block(&src[sb_offset + 13..sb_offset + 13 + sb_comp_len], sb_raw_len, sb_codec, dict)?;
        let scrollback = ScrollbackStream::decode(&sb_raw)?;

        let count = u32::from_le_bytes(src[index_offset + 4..index_offset + 8].try_into().unwrap()) as usize;
        let mut ipos = index_offset + 8;
        let mut index = Vec::with_capacity(count);
        for _ in 0..count {
            if ipos + 20 > src.len() - 20 {
                return Err(Error::Corrupt);
            }
            index.push(IndexEntry {
                block_index: u32::from_le_bytes(src[ipos..ipos + 4].try_into().unwrap()),
                file_offset: u64::from_le_bytes(src[ipos + 4..ipos + 12].try_into().unwrap()),
                active_keyframe_block_offset: u64::from_le_bytes(src[ipos + 12..ipos + 20].try_into().unwrap()),
            });
            ipos += 20;
        }

        let mut blocks = Vec::with_capacity(count);
        for e in &index {
            let mut pos = e.file_offset as usize;
            if pos + 9 > sb_offset {
                return Err(Error::Corrupt);
            }
            let bc = Codec::from_u8(src[pos]).ok_or(Error::Corrupt)?;
            let raw_len = u32::from_le_bytes(src[pos + 1..pos + 5].try_into().unwrap()) as usize;
            let comp_len = u32::from_le_bytes(src[pos + 5..pos + 9].try_into().unwrap()) as usize;
            pos += 9;
            if pos + comp_len > sb_offset {
                return Err(Error::Corrupt);
            }
            let raw = decompress_block(&src[pos..pos + comp_len], raw_len, bc, dict)?;
            blocks.push(PinotBlock::decode(&raw)?);
        }

        Ok(Self {
            codec,
            initial_rows,
            initial_cols,
            total_beats,
            blocks,
            scrollback,
            index,
        })
    }

    /// Look up a block position in O(log N) via binary search.
    pub fn find_block_pos(&self, block_index: u32) -> Option<usize> {
        self.blocks
            .binary_search_by_key(&block_index, |b| b.block_index)
            .ok()
    }

    /// Look up a block in O(log N).
    pub fn find_block(&self, block_index: u32) -> Option<&PinotBlock> {
        self.find_block_pos(block_index).map(|i| &self.blocks[i])
    }

    /// Look up a block position in O(log N) by its `PNIX` `file_offset`.
    pub fn block_pos_by_offset(&self, file_offset: u64) -> Option<usize> {
        self.index
            .binary_search_by_key(&file_offset, |e| e.file_offset)
            .ok()
    }

    /// Build `index` entries in-memory if constructed directly without `encode`.
    pub fn active_kf_block_pos(&self, block_pos: usize) -> Option<usize> {
        if let Some(entry) = self.index.get(block_pos) {
            if let Some(p) = self.block_pos_by_offset(entry.active_keyframe_block_offset) {
                return Some(p);
            }
        }
        (0..=block_pos)
            .rev()
            .find(|&i| self.blocks[i].records.iter().any(|r| r.is_keyframe()))
    }
}

fn compress_block(raw: &[u8], codec: Codec, dict: &[u8]) -> Result<(Codec, Vec<u8>)> {
    match codec {
        Codec::Stored => Ok((Codec::Stored, raw.to_vec())),
        #[cfg(not(target_arch = "wasm32"))]
        Codec::Zstd => match crate::zstd_native::compress(raw, 3)? {
            Some(c) => Ok((Codec::Zstd, c)),
            None => Ok((Codec::Stored, raw.to_vec())),
        },
        #[cfg(not(target_arch = "wasm32"))]
        Codec::ZstdDict => match crate::zstd_native::compress_with_seed(raw, 3, dict)? {
            Some(c) => Ok((Codec::ZstdDict, c)),
            None => Ok((Codec::Stored, raw.to_vec())),
        },
        #[cfg(target_arch = "wasm32")]
        Codec::Zstd | Codec::ZstdDict => {
            let _ = dict;
            Ok((Codec::Stored, raw.to_vec()))
        }
    }
}

fn decompress_block(data: &[u8], raw_len: usize, codec: Codec, dict: &[u8]) -> Result<Vec<u8>> {
    match codec {
        Codec::Stored => {
            if data.len() != raw_len {
                return Err(Error::Corrupt);
            }
            Ok(data.to_vec())
        }
        #[cfg(not(target_arch = "wasm32"))]
        Codec::Zstd => {
            let _ = dict;
            crate::zstd_native::decompress(data, raw_len)
        }
        #[cfg(not(target_arch = "wasm32"))]
        Codec::ZstdDict => {
            let mut out = Vec::with_capacity(raw_len);
            let mut dctx = zstd_safe::DCtx::create();
            let got = dctx
                .decompress_using_dict(&mut out, data, dict)
                .map_err(|_| Error::Corrupt)?;
            if got != raw_len {
                return Err(Error::Corrupt);
            }
            Ok(out)
        }
        #[cfg(target_arch = "wasm32")]
        Codec::Zstd | Codec::ZstdDict => {
            let _ = dict;
            crate::zstd_web::decompress(data, raw_len)
        }
    }
}
