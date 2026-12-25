//! 1-hour rotating Zstd-compressed sidecar snapshots (`sidecar_<hour>.zst`).
//!
//! Whenever a 4-minute chunk (`index > 0`) opens on a direct differential
//! rather than a full keyframe, append a non-resetting recovery entry directly
//! into the active hour's Zstd sidecar stream. The entry stores the screen
//! grid (using the running glyph IDs unchanged), the full running non-ASCII
//! glyph array in order, `active_thalt`, slot heads, and concealed tails.

use super::{invalid, unique, BEAT_NS};
use crate::pinot::{
    get_varint,
    glyphs::{decode_string_list, encode_string_list},
    layers::{CursorState, Screen},
    logical::{LineRecord, StyleSpan},
    put_varint,
    rle::encode_spatial_keyframe,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const SIDECAR_HOUR_BEATS: u64 = 57_600;
const ENTRY_MAGIC: &[u8; 4] = b"PNS7";

pub(crate) type ConcealedTailEntry = (u32, u64, u32, String, Vec<StyleSpan>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SidecarEntry {
    pub chunk_index: u32,
    pub beat: u64,
    pub active_thalt: u32,
    pub slot_heads: Vec<(u32, u64, u32)>,
    pub concealed_tails: Vec<ConcealedTailEntry>,
    pub glyph_array: Vec<String>,
    pub term_rows: u16,
    pub term_cols: u16,
    pub spatial_h: u16,
    pub spatial_flags: u8,
    pub mouse_mode: u8,
    pub cursor: CursorState,
    pub spatial_grid_raw: Vec<u8>,
}

impl SidecarEntry {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&self.chunk_index.to_le_bytes());
        body.extend_from_slice(&self.beat.to_le_bytes());
        put_varint(&mut body, u64::from(self.active_thalt));
        put_varint(&mut body, self.slot_heads.len() as u64);
        for &(slot, head, tail_b) in &self.slot_heads {
            put_varint(&mut body, u64::from(slot));
            put_varint(&mut body, head);
            put_varint(&mut body, u64::from(tail_b));
        }
        put_varint(&mut body, self.concealed_tails.len() as u64);
        for (slot, line_id, cut_len, tail, spans) in &self.concealed_tails {
            put_varint(&mut body, u64::from(*slot));
            put_varint(&mut body, *line_id);
            put_varint(&mut body, u64::from(*cut_len));
            put_varint(&mut body, tail.len() as u64);
            body.extend_from_slice(tail.as_bytes());
            if spans.is_empty() {
                body.push(0);
            } else {
                body.push(1);
                LineRecord::encode_spans(spans, &mut body);
            }
        }
        encode_string_list(&self.glyph_array, &mut body);
        body.extend_from_slice(&self.term_rows.to_le_bytes());
        body.extend_from_slice(&self.term_cols.to_le_bytes());
        body.extend_from_slice(&self.spatial_h.to_le_bytes());
        body.push(self.spatial_flags);
        body.push(self.mouse_mode);
        self.cursor.write(&mut body, (self.spatial_h, self.term_cols));
        put_varint(&mut body, self.spatial_grid_raw.len() as u64);
        body.extend_from_slice(&self.spatial_grid_raw);

        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(ENTRY_MAGIC);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    pub(crate) fn decode(src: &[u8]) -> io::Result<(Self, usize)> {
        if src.len() < 8 || &src[..4] != ENTRY_MAGIC {
            return Err(invalid());
        }
        let body_len = u32::from_le_bytes(src[4..8].try_into().unwrap()) as usize;
        let end = 8usize.checked_add(body_len).ok_or_else(invalid)?;
        let body = src.get(8..end).ok_or_else(invalid)?;
        let mut off = 0usize;
        if body.len() < 12 {
            return Err(invalid());
        }
        let chunk_index = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let beat = u64::from_le_bytes(body[4..12].try_into().unwrap());
        off += 12;
        let rv = |b: &[u8], o: &mut usize| -> io::Result<u64> {
            let (v, n) = get_varint(b.get(*o..).ok_or_else(invalid)?).ok_or_else(invalid)?;
            *o += n;
            Ok(v)
        };
        let active_thalt = u32::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
        let head_cnt = usize::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
        let mut slot_heads = Vec::with_capacity(head_cnt.min(64));
        for _ in 0..head_cnt {
            let slot = u32::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
            let head = rv(body, &mut off)?;
            let tb = u32::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
            slot_heads.push((slot, head, tb));
        }
        let tail_cnt = usize::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
        let mut concealed_tails = Vec::with_capacity(tail_cnt.min(64));
        for _ in 0..tail_cnt {
            let slot = u32::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
            let line_id = rv(body, &mut off)?;
            let cut_len = u32::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
            let tlen = usize::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
            let tb = body.get(off..off + tlen).ok_or_else(invalid)?;
            off += tlen;
            let tail = std::str::from_utf8(tb).map_err(|_| invalid())?.to_owned();
            let has_sp = *body.get(off).ok_or_else(invalid)?;
            off += 1;
            let spans = if has_sp != 0 {
                let (sp, m) = LineRecord::decode_spans(body.get(off..).ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
                off += m;
                sp
            } else {
                Vec::new()
            };
            concealed_tails.push((slot, line_id, cut_len, tail, spans));
        }
        let (glyph_array, gl_n) =
            decode_string_list(body.get(off..).ok_or_else(invalid)?).ok_or_else(invalid)?;
        off += gl_n;
        if off + 8 > body.len() {
            return Err(invalid());
        }
        let term_rows = u16::from_le_bytes([body[off], body[off + 1]]);
        let term_cols = u16::from_le_bytes([body[off + 2], body[off + 3]]);
        let spatial_h = u16::from_le_bytes([body[off + 4], body[off + 5]]);
        let spatial_flags = body[off + 6];
        let mouse_mode = body[off + 7];
        off += 8;
        let (cursor, cn) =
            CursorState::read(body.get(off..).ok_or_else(invalid)?, (spatial_h, term_cols))
                .map_err(|_| invalid())?;
        off += cn;
        let raw_len = usize::try_from(rv(body, &mut off)?).map_err(|_| invalid())?;
        let spatial_grid_raw = body.get(off..off + raw_len).ok_or_else(invalid)?.to_vec();
        off += raw_len;
        if off != body.len() {
            return Err(invalid());
        }
        Ok((
            Self {
                chunk_index,
                beat,
                active_thalt,
                slot_heads,
                concealed_tails,
                glyph_array,
                term_rows,
                term_cols,
                spatial_h,
                spatial_flags,
                mouse_mode,
                cursor,
                spatial_grid_raw,
            },
            end,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_grid(
        chunk_index: u32,
        beat: u64,
        active_thalt: u32,
        slot_heads: Vec<(u32, u64, u32)>,
        concealed_tails: Vec<ConcealedTailEntry>,
        glyph_array: Vec<String>,
        grid: &Screen,
        term_rows: u16,
        term_cols: u16,
        spatial_flags: u8,
        mouse_mode: u8,
        cursor: CursorState,
    ) -> Self {
        Self {
            chunk_index,
            beat,
            active_thalt,
            slot_heads,
            concealed_tails,
            glyph_array,
            term_rows,
            term_cols,
            spatial_h: grid.rows,
            spatial_flags,
            mouse_mode,
            cursor,
            spatial_grid_raw: encode_spatial_keyframe(grid),
        }
    }
}

pub(crate) fn sidecar_path(dir: &Path, hour: u64) -> PathBuf {
    dir.join(format!("sidecar_{hour}.zst"))
}

pub(super) struct SidecarWriter {
    root: PathBuf,
    active_hour: Option<u64>,
    file: Option<File>,
}

impl SidecarWriter {
    pub(super) fn new(root: PathBuf) -> Self {
        Self { root, active_hour: None, file: None }
    }

    pub(super) fn append(&mut self, entry: &SidecarEntry) -> io::Result<()> {
        let hour = entry.beat / SIDECAR_HOUR_BEATS;
        if self.active_hour != Some(hour) {
            if let Some(mut prev) = self.file.take() {
                prev.flush()?;
                prev.sync_all()?;
            }
            let path = sidecar_path(&self.root, hour);
            let f = if path.exists() {
                OpenOptions::new()
                    .append(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&path)?
            } else {
                unique(&path)?
            };
            self.active_hour = Some(hour);
            self.file = Some(f);
        }
        let raw = entry.encode();
        let frame = crate::zstd_native::compress_frame(&raw, 3)
            .map_err(|_| io::Error::other("zstd sidecar compress failed"))?;
        let f = self.file.as_mut().unwrap();
        f.write_all(&frame)?;
        f.flush()?;
        Ok(())
    }

    pub(super) fn sync(&mut self) -> io::Result<()> {
        if let Some(f) = self.file.as_mut() {
            f.flush()?;
            f.sync_all()?;
        }
        Ok(())
    }

    pub(super) fn active_bytes(&self) -> io::Result<Option<(u64, Vec<u8>)>> {
        let Some(hour) = self.active_hour else {
            return Ok(None);
        };
        let path = sidecar_path(&self.root, hour);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some((hour, fs::read(path)?)))
    }
}

pub(crate) fn read_sidecar_for_chunk(
    dir: &Path,
    beat_ns: u64,
    chunk_index: u32,
) -> io::Result<Option<SidecarEntry>> {
    let hour = (beat_ns / BEAT_NS) / SIDECAR_HOUR_BEATS;
    let path = sidecar_path(dir, hour);
    if !path.is_file() {
        return Ok(None);
    }
    let compressed = fs::read(path)?;
    if compressed.is_empty() {
        return Ok(None);
    }
    let raw = crate::zstd_native::decompress_concatenated(&compressed, 64 << 20)
        .map_err(|_| invalid())?;
    let mut off = 0usize;
    while off < raw.len() {
        let (entry, n) = SidecarEntry::decode(&raw[off..])?;
        off += n;
        if entry.chunk_index == chunk_index {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}
