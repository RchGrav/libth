//! Hybrid dictionaries, chunk metadata and compression measurements.

use super::{put_var, Error, Glyphs, Result, StyleTuple};
use crate::zstd_native::compress;
use std::collections::HashMap;
use std::time::Instant;
use zstd_safe::CCtx;

/// Session-wide append-only Style & Complete-Cell dictionaries for a hybrid recording.
#[derive(Clone, Default)]
pub struct HybridDicts {
    pub glyphs: Glyphs,
    pub styles: Vec<StyleTuple>,
    style_map: HashMap<StyleTuple, u32>,
    pub cells: Vec<(u32, u32)>, // (glyph_id, style_id)
    cell_map: HashMap<(u32, u32), u32>,
}

impl HybridDicts {
    pub fn new() -> Self {
        let mut d = Self::default();
        d.styles.push([0; 5]);
        d.style_map.insert([0; 5], 0);
        d.cells.push((0, 0));
        d.cell_map.insert((0, 0), 0);
        d
    }

    pub fn intern_glyph(&mut self, text: &[u8]) -> Result<u32> {
        match self.glyphs.find(text) {
            Some(id) => Ok(id),
            None => self.glyphs.define(text),
        }
    }

    pub fn intern_style(&mut self, st: StyleTuple) -> u32 {
        if let Some(&id) = self.style_map.get(&st) {
            id
        } else {
            let id = self.styles.len() as u32;
            self.styles.push(st);
            self.style_map.insert(st, id);
            id
        }
    }

    pub fn intern_cell(&mut self, gid: u32, sid: u32) -> u32 {
        if let Some(&id) = self.cell_map.get(&(gid, sid)) {
            id
        } else {
            let id = self.cells.len() as u32;
            self.cells.push((gid, sid));
            self.cell_map.insert((gid, sid), id);
            id
        }
    }

    pub fn encode_tables(&self, from_g: u32, from_s: usize, from_c: usize) -> Vec<u8> {
        let mut out = Vec::new();
        put_var(&mut out, u64::from(self.glyphs.len().saturating_sub(from_g)));
        for id in from_g..self.glyphs.len() {
            let t = self.glyphs.text(id).unwrap_or(&[]);
            put_var(&mut out, t.len() as u64);
            out.extend_from_slice(t);
        }
        put_var(&mut out, (self.styles.len().saturating_sub(from_s)) as u64);
        for st in &self.styles[from_s..] {
            for &v in st {
                put_var(&mut out, u64::from(v));
            }
        }
        put_var(&mut out, (self.cells.len().saturating_sub(from_c)) as u64);
        for &(g, s) in &self.cells[from_c..] {
            put_var(&mut out, u64::from(g));
            put_var(&mut out, u64::from(s));
        }
        out
    }
}

/// One encoded hybrid chunk (in memory for benchmarking & playback verification).
pub struct HybridChunk {
    pub start_ns: u64,
    pub slice_starts: Vec<(u32, usize)>, // (first_beat_in_chunk, byte_offset_in_raw)
    pub full_map: Vec<bool>,
    pub raw_body: Vec<u8>,
    pub dict_delta_bytes: usize,
    pub scroll_index_raw: Vec<u8>,
    pub compressed_indep: Vec<u8>,
    pub compressed_seeded: Vec<u8>,
}

pub struct HybridArchive {
    pub origin_ns: u64,
    pub dicts: HybridDicts,
    pub chunks: Vec<HybridChunk>,
    pub stats: HybridStats,
}

#[derive(Clone, Debug, Default)]
pub struct HybridStats {
    pub encode_ms: f64,
    pub pack_indep_ms: f64,
    pub pack_seeded_ms: f64,
    pub raw_total_bytes: usize,
    pub zstd_indep_bytes: usize,
    pub zstd_seeded_bytes: usize,
    pub scroll_index_raw_bytes: usize,
    pub scroll_index_zstd_bytes: usize,
    pub one_changes_sparse: usize,
    pub one_changes_bitmap_cell: usize,
    pub one_changes_bitmap_gs: usize,
    pub one_scrolls_emitted: usize,
    pub slices_total: usize,
    pub slices_byte_split: usize,
}

pub(super) fn pack(
    chunks: &mut [HybridChunk],
    dicts: &HybridDicts,
    stats: &mut HybridStats,
    zstd_level: i32,
) -> Result<()> {
    let mut cctx = CCtx::create();
    let t_p1 = Instant::now();
    for ch in chunks.iter_mut() {
        let mut full_raw =
            Vec::with_capacity(ch.raw_body.len() + ch.dict_delta_bytes + ch.scroll_index_raw.len());
        full_raw.extend_from_slice(&ch.raw_body);
        full_raw.extend_from_slice(&ch.scroll_index_raw);
        stats.raw_total_bytes += full_raw.len() + ch.dict_delta_bytes;
        stats.scroll_index_raw_bytes += ch.scroll_index_raw.len();
        stats.scroll_index_zstd_bytes +=
            compress(&ch.scroll_index_raw, zstd_level)?.map_or(ch.scroll_index_raw.len(), |v| v.len());
        ch.compressed_indep = compress(&full_raw, zstd_level)?.unwrap_or(full_raw);
        stats.zstd_indep_bytes += ch.compressed_indep.len() + 32; // +32B lead-in
    }
    // Add compressed session dictionary table size once.
    let dict_raw = dicts.encode_tables(96, 1, 1);
    let dict_zstd = compress(&dict_raw, zstd_level)?.map_or(dict_raw.len(), |v| v.len());
    stats.zstd_indep_bytes += dict_zstd;
    stats.pack_indep_ms = t_p1.elapsed().as_secs_f64() * 1e3;

    let t_p2 = Instant::now();
    let seed: Vec<u8> = chunks
        .first()
        .map(|c| c.raw_body[..c.raw_body.len().min(32 * 1024)].to_vec())
        .unwrap_or_default();
    let mut seeded_tot = dict_zstd;
    for (i, ch) in chunks.iter_mut().enumerate() {
        if i == 0 || seed.is_empty() {
            ch.compressed_seeded = ch.compressed_indep.clone();
        } else {
            let mut full_raw = Vec::with_capacity(ch.raw_body.len() + ch.scroll_index_raw.len());
            full_raw.extend_from_slice(&ch.raw_body);
            full_raw.extend_from_slice(&ch.scroll_index_raw);
            let mut out = Vec::with_capacity(zstd_safe::compress_bound(full_raw.len()));
            cctx.compress_using_dict(&mut out, &full_raw, &seed, zstd_level)
                .map_err(|_| Error::Io)?;
            ch.compressed_seeded = if out.len() < full_raw.len() { out } else { full_raw };
        }
        seeded_tot += ch.compressed_seeded.len() + 32;
    }
    stats.zstd_seeded_bytes = seeded_tot;
    stats.pack_seeded_ms = t_p2.elapsed().as_secs_f64() * 1e3;
    Ok(())
}
