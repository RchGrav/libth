//! `PINOT002` archive container with `PNLG` (`LOGICAL_ARENA`), `PNUN`
//! (`UNDO_ARENA`), `PNIX` footer index, and codec 0/1/2 support.

use super::block::PinotBlock;
use super::logical::LogicalArena;
use super::undo::UndoArena;
use super::{
    get_varint,
    glyphs::{decode_string_list, encode_string_list},
    put_varint, Codec, MAGIC_ARCHIVE, MAGIC_GLYPHS, MAGIC_INDEX, MAGIC_LOGICAL, MAGIC_THALT,
    MAGIC_UNDO,
};
use crate::{Error, Result};

/// PINOT002 header byte at offset 8. Version 7 adds orthogonal relative
/// spatial moves (`Up`/`Down`/`Left`/`Right`), fixed round-robin style slots,
/// exact palette color 255 (`TRUECOLOR_BASE = 257`), compact concealed-tail
/// `LineRecord`s, `PNCH007` 1-hour Zstd sidecars, and `PNSTRM02` `active_thalt`
/// synchronization; readers reject every other version.
pub const ARCHIVE_VERSION: u8 = 7;

/// One `PNIX` footer index entry mapping `block_index` to file offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub block_index: u32,
    pub file_offset: u64,
    pub active_keyframe_block_offset: u64,
}

/// Complete decoded or assembled `PINOT002` Quad-Stream archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinotArchive {
    pub version: u8,
    pub codec: Codec,
    pub initial_rows: u16,
    pub initial_cols: u16,
    pub total_beats: u64,
    pub blocks: Vec<PinotBlock>,
    pub logical: LogicalArena,
    pub undo: UndoArena,
    /// Per-Full-Keyframe post-keyframe newcomer glyph lists (`PNGL` section).
    pub kf_newcomers: Vec<Vec<String>>,
    /// Active resident `thalt` buffer index (`0` = primary `logical`, `1+` = `alts[i-1]`).
    pub active_thalt: u32,
    /// Inactive/alternate resident scrollback buffers persisted in optional `PNTH`.
    pub alts: Vec<LogicalArena>,
    pub index: Vec<IndexEntry>,
}

impl PinotArchive {
    pub fn new(rows: u16, cols: u16, codec: Codec) -> Self {
        Self {
            version: ARCHIVE_VERSION,
            codec,
            initial_rows: rows,
            initial_cols: cols,
            total_beats: 0,
            blocks: Vec::new(),
            logical: LogicalArena::default(),
            undo: UndoArena::new(),
            kf_newcomers: Vec::new(),
            active_thalt: 0,
            alts: Vec::new(),
            index: Vec::new(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_with_dict(&[])
    }

    pub fn encode_with_dict(&self, dict: &[u8]) -> Result<Vec<u8>> {
        self.encode_sections(dict, None)
    }

    pub fn encode_with_level(&self, dict: &[u8], zstd_level: i32) -> Result<Vec<u8>> {
        self.encode_sections(dict, Some(zstd_level))
    }

    fn encode_sections(&self, dict: &[u8], level: Option<i32>) -> Result<Vec<u8>> {
        let zstd_level = level.unwrap_or(PINOT_ZSTD_LEVEL);
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_ARCHIVE);
        out.push(ARCHIVE_VERSION);
        out.push(self.codec as u8);
        out.extend_from_slice(&self.initial_rows.to_le_bytes());
        out.extend_from_slice(&self.initial_cols.to_le_bytes());
        out.extend_from_slice(&self.total_beats.to_le_bytes());

        let mut index = Vec::with_capacity(self.blocks.len());
        let mut last_kf_offset = 0u64;
        for blk in &self.blocks {
            let file_offset = out.len() as u64;
            let keyframes = blk.records.iter().filter(|r| r.is_keyframe()).count();
            if keyframes > 0 {
                last_kf_offset = file_offset;
            }
            index.push(IndexEntry {
                block_index: blk.block_index,
                file_offset,
                active_keyframe_block_offset: last_kf_offset,
            });
            let raw = blk.encode();
            // Spend the deeper match search on large, snapshot-heavy blocks.
            let block_level = if level.is_none() && raw.len() >= 256 * 1024
                && keyframes * 2 >= blk.records.len()
            {
                18
            } else {
                zstd_level
            };
            let (stored_codec, payload) = compress_section(&raw, self.codec, dict, block_level)?;
            out.push(stored_codec as u8);
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&payload);
        }

        // Write `PNLG` logical arena section.
        let logical_offset = out.len() as u64;
        let lg_raw = self.logical.encode();
        let (lg_codec, lg_payload) = compress_section(&lg_raw, self.codec, dict, zstd_level)?;
        out.extend_from_slice(MAGIC_LOGICAL);
        out.push(lg_codec as u8);
        out.extend_from_slice(&(lg_raw.len() as u32).to_le_bytes());
        out.extend_from_slice(&(lg_payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&lg_payload);

        // Write `PNUN` undo arena section.
        let undo_offset = out.len() as u64;
        let un_raw = self.undo.encode();
        let (un_codec, un_payload) = compress_section(&un_raw, self.codec, dict, zstd_level)?;
        out.extend_from_slice(MAGIC_UNDO);
        out.push(un_codec as u8);
        out.extend_from_slice(&(un_raw.len() as u32).to_le_bytes());
        out.extend_from_slice(&(un_payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&un_payload);

        // Write optional `PNGL` per-keyframe newcomer glyph array before `PNTH`/`PNIX`.
        if self.kf_newcomers.iter().any(|v| !v.is_empty()) {
            let mut gl_raw = Vec::new();
            put_varint(&mut gl_raw, self.kf_newcomers.len() as u64);
            for list in &self.kf_newcomers {
                encode_string_list(list, &mut gl_raw);
            }
            let (gl_codec, gl_payload) = compress_section(&gl_raw, self.codec, dict, zstd_level)?;
            out.extend_from_slice(MAGIC_GLYPHS);
            out.push(gl_codec as u8);
            out.extend_from_slice(&(gl_raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(gl_payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&gl_payload);
        }

        // Write optional `PNTH` section when alternate `thalt` buffers or concealed tails exist.
        if super::thalt::needs_pnth(self.active_thalt, &self.logical, &self.alts) {
            let th_raw = super::thalt::encode_pnth(self.active_thalt, &self.logical, &self.alts);
            let (th_codec, th_payload) = compress_section(&th_raw, self.codec, dict, zstd_level)?;
            out.extend_from_slice(MAGIC_THALT);
            out.push(th_codec as u8);
            out.extend_from_slice(&(th_raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(th_payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&th_payload);
        }

        // Write `PNIX` footer index.
        let index_offset = out.len() as u64;
        out.extend_from_slice(MAGIC_INDEX);
        out.extend_from_slice(&(index.len() as u32).to_le_bytes());
        for e in &index {
            out.extend_from_slice(&e.block_index.to_le_bytes());
            out.extend_from_slice(&e.file_offset.to_le_bytes());
            out.extend_from_slice(&e.active_keyframe_block_offset.to_le_bytes());
        }
        // Trailer (28B): logical_off | undo_off | index_off | "PNIX"
        out.extend_from_slice(&logical_offset.to_le_bytes());
        out.extend_from_slice(&undo_offset.to_le_bytes());
        out.extend_from_slice(&index_offset.to_le_bytes());
        out.extend_from_slice(MAGIC_INDEX);
        Ok(out)
    }

    pub fn decode(src: &[u8]) -> Result<Self> {
        Self::decode_with_dict(src, &[])
    }

    pub fn decode_with_dict(src: &[u8], dict: &[u8]) -> Result<Self> {
        // Header (22B) + trailer (28B)
        if src.len() < 50 || &src[..8] != MAGIC_ARCHIVE {
            return Err(Error::Corrupt);
        }
        if src[8] != ARCHIVE_VERSION {
            return Err(Error::Unsupported);
        }
        let codec = Codec::from_u8(src[9]).ok_or(Error::Corrupt)?;
        let initial_rows = u16::from_le_bytes([src[10], src[11]]);
        let initial_cols = u16::from_le_bytes([src[12], src[13]]);
        let total_beats = u64::from_le_bytes(src[14..22].try_into().unwrap());

        if &src[src.len() - 4..] != MAGIC_INDEX {
            return Err(Error::Corrupt);
        }
        let lg_off = u64::from_le_bytes(src[src.len() - 28..src.len() - 20].try_into().unwrap()) as usize;
        let un_off = u64::from_le_bytes(src[src.len() - 20..src.len() - 12].try_into().unwrap()) as usize;
        let idx_off = u64::from_le_bytes(src[src.len() - 12..src.len() - 4].try_into().unwrap()) as usize;
        if lg_off < 22 || lg_off > un_off || un_off > idx_off || idx_off + 8 > src.len() - 28 {
            return Err(Error::Corrupt);
        }
        let lg_raw = decode_tagged_section(&src[lg_off..un_off], MAGIC_LOGICAL, dict)?;
        let mut logical = LogicalArena::decode(&lg_raw)?;
        if un_off + 13 > idx_off {
            return Err(Error::Corrupt);
        }
        let un_comp = u32::from_le_bytes(src[un_off + 9..un_off + 13].try_into().unwrap()) as usize;
        let un_end = un_off.checked_add(13 + un_comp).ok_or(Error::Corrupt)?;
        if un_end > idx_off {
            return Err(Error::Corrupt);
        }
        let un_raw = decode_tagged_section(&src[un_off..un_end], MAGIC_UNDO, dict)?;
        let undo = UndoArena::decode(&un_raw)?;
        let mut kf_newcomers = Vec::new();
        let mut active_thalt = 0u32;
        let mut alts = Vec::new();
        let mut sec_pos = un_end;
        if sec_pos < idx_off && src.get(sec_pos..sec_pos + 4) == Some(MAGIC_GLYPHS) {
            if sec_pos + 13 > idx_off { return Err(Error::Corrupt); }
            let comp = u32::from_le_bytes(src[sec_pos + 9..sec_pos + 13].try_into().unwrap()) as usize;
            let end = sec_pos.checked_add(13 + comp).ok_or(Error::Corrupt)?;
            if end > idx_off { return Err(Error::Corrupt); }
            let gl_raw = decode_tagged_section(&src[sec_pos..end], MAGIC_GLYPHS, dict)?;
            let (kcnt, mut goff) = get_varint(&gl_raw).ok_or(Error::Corrupt)?;
            let kcnt = usize::try_from(kcnt).map_err(|_| Error::Corrupt)?;
            kf_newcomers.reserve(kcnt.min(1024));
            for _ in 0..kcnt {
                let (list, n) = decode_string_list(&gl_raw[goff..]).ok_or(Error::Corrupt)?;
                goff += n;
                kf_newcomers.push(list);
            }
            if goff != gl_raw.len() { return Err(Error::Corrupt); }
            sec_pos = end;
        }
        if sec_pos < idx_off && src.get(sec_pos..sec_pos + 4) == Some(MAGIC_THALT) {
            if sec_pos + 13 > idx_off { return Err(Error::Corrupt); }
            let comp = u32::from_le_bytes(src[sec_pos + 9..sec_pos + 13].try_into().unwrap()) as usize;
            let end = sec_pos.checked_add(13 + comp).ok_or(Error::Corrupt)?;
            if end > idx_off { return Err(Error::Corrupt); }
            let th_raw = decode_tagged_section(&src[sec_pos..end], MAGIC_THALT, dict)?;
            let (act, decoded_alts) = super::thalt::decode_pnth(&th_raw, &mut logical)?;
            active_thalt = act;
            alts = decoded_alts;
            sec_pos = end;
        }
        if sec_pos != idx_off { return Err(Error::Corrupt); }

        if &src[idx_off..idx_off + 4] != MAGIC_INDEX {
            return Err(Error::Corrupt);
        }
        let count = u32::from_le_bytes(src[idx_off + 4..idx_off + 8].try_into().unwrap()) as usize;
        let mut ipos = idx_off + 8;
        let mut index = Vec::with_capacity(count);
        for _ in 0..count {
            if ipos + 20 > src.len() - 28 {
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
            if pos + 9 > lg_off {
                return Err(Error::Corrupt);
            }
            let bc = Codec::from_u8(src[pos]).ok_or(Error::Corrupt)?;
            let raw_len = u32::from_le_bytes(src[pos + 1..pos + 5].try_into().unwrap()) as usize;
            let comp_len = u32::from_le_bytes(src[pos + 5..pos + 9].try_into().unwrap()) as usize;
            pos += 9;
            if pos + comp_len > lg_off {
                return Err(Error::Corrupt);
            }
            let raw = decompress_section(&src[pos..pos + comp_len], raw_len, bc, dict)?;
            blocks.push(PinotBlock::decode(&raw)?);
        }

        Ok(Self {
            version: src[8],
            codec,
            initial_rows,
            initial_cols,
            total_beats,
            blocks,
            logical,
            undo,
            kf_newcomers,
            active_thalt,
            alts,
            index,
        })
    }

    pub fn find_block_pos(&self, block_index: u32) -> Option<usize> {
        self.blocks.binary_search_by_key(&block_index, |b| b.block_index).ok()
    }

    pub fn find_block(&self, block_index: u32) -> Option<&PinotBlock> {
        self.find_block_pos(block_index).map(|i| &self.blocks[i])
    }

    pub fn block_pos_by_offset(&self, file_offset: u64) -> Option<usize> {
        self.index.binary_search_by_key(&file_offset, |e| e.file_offset).ok()
    }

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

    /// Reconstruct or top up `kf_newcomers` from `blocks` (`0xF5` inline counts + `glyph_adds`).
    pub fn rebuild_kf_newcomers(&mut self) {
        use super::glyphs::GLYPH_FIRST_NON_ASCII;
        let prev = std::mem::take(&mut self.kf_newcomers);
        let mut ord = 0usize;
        let mut inline_base = 0usize;
        for blk in &self.blocks {
            for rec in &blk.records {
                if let Some(kf) = &rec.keyframe {
                    inline_base = super::rle_decode::count_inline_glyphs(&kf.spatial_snapshot);
                    let seed = prev.get(ord).cloned().unwrap_or_default();
                    self.kf_newcomers.push(seed);
                    ord += 1;
                } else if !rec.glyph_adds.is_empty() {
                    if let Some(list) = self.kf_newcomers.last_mut() {
                        for (id, text) in &rec.glyph_adds {
                            let Some(slot) = id.checked_sub(GLYPH_FIRST_NON_ASCII) else {
                                continue;
                            };
                            let Some(rel) = (slot as usize).checked_sub(inline_base) else {
                                continue;
                            };
                            if rel == list.len() {
                                list.push(text.clone());
                            } else if rel < list.len() && list[rel].is_empty() {
                                list[rel].clone_from(text);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn decode_tagged_section(slice: &[u8], magic: &[u8; 4], dict: &[u8]) -> Result<Vec<u8>> {
    if slice.len() < 13 || &slice[..4] != magic {
        return Err(Error::Corrupt);
    }
    let codec = Codec::from_u8(slice[4]).ok_or(Error::Corrupt)?;
    let raw_len = u32::from_le_bytes(slice[5..9].try_into().unwrap()) as usize;
    let comp_len = u32::from_le_bytes(slice[9..13].try_into().unwrap()) as usize;
    if 13 + comp_len > slice.len() {
        return Err(Error::Corrupt);
    }
    decompress_section(&slice[13..13 + comp_len], raw_len, codec, dict)
}

const PINOT_ZSTD_LEVEL: i32 = 12;

fn compress_section(raw: &[u8], codec: Codec, dict: &[u8], zstd_level: i32) -> Result<(Codec, Vec<u8>)> {
    match codec {
        Codec::Stored => Ok((Codec::Stored, raw.to_vec())),
        #[cfg(not(target_arch = "wasm32"))]
        Codec::Zstd => match crate::zstd_native::compress(raw, zstd_level)? {
            Some(c) => Ok((Codec::Zstd, c)),
            None => Ok((Codec::Stored, raw.to_vec())),
        },
        #[cfg(not(target_arch = "wasm32"))]
        Codec::ZstdDict => match crate::zstd_native::compress_with_seed(raw, zstd_level, dict)? {
            Some(c) => Ok((Codec::ZstdDict, c)),
            None => Ok((Codec::Stored, raw.to_vec())),
        },
        #[cfg(target_arch = "wasm32")]
        Codec::Zstd | Codec::ZstdDict => {
            let _ = (dict, zstd_level);
            Ok((Codec::Stored, raw.to_vec()))
        }
    }
}

fn decompress_section(data: &[u8], raw_len: usize, codec: Codec, dict: &[u8]) -> Result<Vec<u8>> {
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
