//! Integrated Format 6 (`THK6`) hybrid encoder and reversible player.
//!
//! Preserves exact Format 5 temporal and operational semantics:
//! - Beats remain temporal containers (62.5 ms); no beat collapsing.
//! - Bare moves outside `OP_ONE` retain exact recorded order via sparse
//!   space-preserving `MoveWriter`.
//! - Each atomic `OP_ONE` change independently selects the cheapest lossless
//!   encoding: vertical `OP_SCROLL` + residual via either sparse space-preserving
//!   moves, row-aligned bitmap + complete-cell IDs (`OP_BITMAP_CELL`), or
//!   row-aligned bitmap + separated glyph/style IDs (`OP_BITMAP_GS`).
//! - Supports exact forward, reverse (`Note` undo stack), and sub-beat playback,
//!   plus chunk-local `ScrollIndex`, 256 KB byte-budgeted slices, and cross-chunk
//!   32 KB seeded Zstd dictionaries.

use std::collections::HashMap;
use std::time::Instant;

use zstd_safe::CCtx;

use super::frame::Frame;
use super::motion::{cell_hash, find_best_scroll, row_equals_slice, RowHashes};
use super::moves::{
    Glyphs, Pen, OP_BELL, OP_CURSOR, OP_EXTRA, OP_MOVE, OP_ONE, OP_RESIZE, OP_SCREEN, OP_SLICE,
};
use super::replay::{LoadedRecording, ReplayEvent};
use super::scroll_index::{ScrollIndex, ScrollRef};
use super::v6_dict::StyleTuple;
use super::v6_space_pen::{put_beats, put_scroll, write_space_preserving};
use super::{put_var, zig, Cell, CHUNK_BEATS, L_ATTR, L_BG, L_FG, L_GLYPH, L_LINK, L_UNDERLINE_COLOR, SLICE_BEATS};
use crate::zstd_native::compress;
use crate::{Error, Result, BEAT_NS};

pub(super) const OP_BITMAP_CELL: u8 = 245; // row-aligned bitmap + complete-cell IDs + cursor
pub(super) const OP_BITMAP_GS: u8 = 246; // row-aligned bitmap + separated glyph_id & style_id + cursor
const SLICE_BYTE_CAP: usize = 256 * 1024;
const CELL_DICT_MODE_A_LIMIT: usize = 8192;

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HybridPolicy {
    /// Existing minimum raw-byte selection.
    MinRaw,
    /// Always use sparse space-preserving MoveWriter for OP_ONE changes.
    AlwaysSparse,
    /// Always use bitmap+dictionary for OP_ONE changes with >= 8 changed cells.
    AlwaysBitmap,
    /// Always use bitmap+dictionary with frequency-ranked cell IDs (simulated async remap).
    AlwaysBitmapFreqRanked,
    /// Compression-aware density policy: bitmap when changed_cells >= 24 (Mode A) or >= 48 (Mode B).
    DensityAware,
}

/// Encodes `loaded` into a complete `HybridArchive` preserving exact Format 5
/// beat, sub-beat, bare-move, and `OP_ONE` semantics.
pub fn encode_hybrid(loaded: &LoadedRecording, zstd_level: i32) -> Result<HybridArchive> {
    encode_hybrid_with_policy(loaded, zstd_level, HybridPolicy::MinRaw)
}

#[allow(unused_assignments)]
pub fn encode_hybrid_with_policy(
    loaded: &LoadedRecording,
    zstd_level: i32,
    policy: HybridPolicy,
) -> Result<HybridArchive> {
    let t_enc = Instant::now();
    let mut dicts = HybridDicts::new();
    let mut frame = Frame::new(loaded.init_rows, loaded.init_cols);
    let mut hashes = RowHashes::new(loaded.init_rows, loaded.init_cols);
    let mut pen = Pen::default();
    let mut chunks: Vec<HybridChunk> = Vec::new();
    let mut stats = HybridStats::default();

    // Active chunk state.
    let mut cur_chunk_idx: Option<u64> = None;
    let mut body: Vec<u8> = Vec::new();
    let mut slice_starts: Vec<(u32, usize)> = Vec::new();
    let mut full_map: Vec<bool> = Vec::new();
    let mut cur_beat: u32 = 0; // beat within chunk
    let mut cur_slice_end_beat: u32 = 0;
    let mut cur_slice_start_off: usize = 0;
    let mut full_ref: Option<Frame> = None;
    let mut chunk_scrolls = ScrollIndex::default();
    let mut dict_base_g = dicts.glyphs.len();
    let mut dict_base_s = dicts.styles.len();
    let mut dict_base_c = dicts.cells.len();
    let mut move_in_beat: u32 = 0;

    // Staging state inside OP_ONE.
    let mut in_one = false;
    let mut one_begun_in_stream = false;
    let mut staged_active = false;
    let mut staged_ns: u64 = 0;
    let mut staged_rows: Vec<Option<Vec<Cell>>> = Vec::new();
    let mut staged_hashes: Vec<u64> = Vec::new();
    let mut staged_dirty: Vec<bool> = Vec::new();
    let mut staged_bounds: Vec<(u16, u16)> = Vec::new();
    let mut staged_last_cursor: Option<(u16, u16)> = None;

    let close_chunk = |cur_idx: &mut Option<u64>,
                       body: &mut Vec<u8>,
                       slice_starts: &mut Vec<(u32, usize)>,
                       full_map: &mut Vec<bool>,
                       chunk_scrolls: &mut ScrollIndex,
                       dicts: &HybridDicts,
                       dict_base_g: &mut u32,
                       dict_base_s: &mut usize,
                       dict_base_c: &mut usize,
                       chunks: &mut Vec<HybridChunk>| {
        let Some(idx) = cur_idx.take() else { return };
        if !slice_starts.is_empty() {
            body.push(OP_SLICE);
        }
        let dict_blob = dicts.encode_tables(*dict_base_g, *dict_base_s, *dict_base_c);
        let scroll_blob = chunk_scrolls.encode();
        *dict_base_g = dicts.glyphs.len();
        *dict_base_s = dicts.styles.len();
        *dict_base_c = dicts.cells.len();
        chunks.push(HybridChunk {
            start_ns: loaded.origin_ns + idx * CHUNK_BEATS * BEAT_NS,
            slice_starts: std::mem::take(slice_starts),
            full_map: std::mem::take(full_map),
            raw_body: std::mem::take(body),
            dict_delta_bytes: dict_blob.len(),
            scroll_index_raw: scroll_blob,
            compressed_indep: Vec::new(),
            compressed_seeded: Vec::new(),
        });
        chunk_scrolls.entries.clear();
    };

    let open_slice = |body: &mut Vec<u8>,
                      slice_starts: &mut Vec<(u32, usize)>,
                      full_map: &mut Vec<bool>,
                      frame: &Frame,
                      full_ref: &mut Option<Frame>,
                      pen: &mut Pen,
                      beat_in_chunk: u32,
                      cur_slice_end_beat: &mut u32,
                      cur_slice_start_off: &mut usize,
                      stats: &mut HybridStats,
                      is_byte_split: bool| {
        if !slice_starts.is_empty() {
            body.push(OP_SLICE);
        }
        let off = body.len();
        slice_starts.push((beat_in_chunk, off));
        let (mut whole, mut diff) = (Vec::new(), Vec::new());
        frame.encode_full(&mut whole);
        let use_diff = full_ref
            .as_ref()
            .is_some_and(|b| frame.encode_diff(b, &mut diff) && diff.len() * 2 < whole.len());
        if use_diff {
            body.extend_from_slice(&diff);
            full_map.push(false);
        } else {
            body.extend_from_slice(&whole);
            full_map.push(true);
            *full_ref = Some(frame.clone());
        }
        *pen = Pen::default();
        *cur_slice_start_off = off;
        *cur_slice_end_beat = beat_in_chunk + SLICE_BEATS;
        stats.slices_total += 1;
        if is_byte_split {
            stats.slices_byte_split += 1;
        }
    };

    // Helper: advance stream to `now_ns` (opening chunk/slice/beat and opening OP_ONE if inside).
    macro_rules! advance_to {
        ($now_ns:expr) => {{
            let beats = $now_ns.saturating_sub(loaded.origin_ns) / BEAT_NS;
            let chunk_idx = beats / CHUNK_BEATS;
            let within = (beats % CHUNK_BEATS) as u32;
            if one_begun_in_stream && (cur_chunk_idx != Some(chunk_idx) || within > cur_beat) {
                body.push(OP_ONE);
                one_begun_in_stream = false;
            }
            if cur_chunk_idx.is_some_and(|i| i < chunk_idx) {
                close_chunk(
                    &mut cur_chunk_idx,
                    &mut body,
                    &mut slice_starts,
                    &mut full_map,
                    &mut chunk_scrolls,
                    &dicts,
                    &mut dict_base_g,
                    &mut dict_base_s,
                    &mut dict_base_c,
                    &mut chunks,
                );
                full_ref = None;
            }
            if cur_chunk_idx.is_none() {
                cur_chunk_idx = Some(chunk_idx);
                cur_beat = within;
                move_in_beat = 0;
                open_slice(
                    &mut body,
                    &mut slice_starts,
                    &mut full_map,
                    &frame,
                    &mut full_ref,
                    &mut pen,
                    within,
                    &mut cur_slice_end_beat,
                    &mut cur_slice_start_off,
                    &mut stats,
                    false,
                );
            } else if cur_chunk_idx == Some(chunk_idx) {
                let need_time_slice = within >= cur_slice_end_beat;
                let need_byte_slice = !in_one && within > cur_beat && body.len().saturating_sub(cur_slice_start_off) >= SLICE_BYTE_CAP;
                if need_time_slice || need_byte_slice {
                    cur_beat = within;
                    move_in_beat = 0;
                    open_slice(
                        &mut body,
                        &mut slice_starts,
                        &mut full_map,
                        &frame,
                        &mut full_ref,
                        &mut pen,
                        within,
                        &mut cur_slice_end_beat,
                        &mut cur_slice_start_off,
                        &mut stats,
                        need_byte_slice && !need_time_slice,
                    );
                } else if within > cur_beat {
                    put_beats(&mut body, within - cur_beat);
                    cur_beat = within;
                    move_in_beat = 0;
                }
            }
            if in_one && !one_begun_in_stream {
                body.push(OP_ONE);
                one_begun_in_stream = true;
            }
        }};
    }

    // Flush staged writes inside OP_ONE using motion compensation + best of (sparse, bitmap+1C, bitmap+2L).
    macro_rules! flush_staged {
        ($restore_cursor:expr) => {{
            if staged_active {
                let s = usize::from(frame.active);
                let nrows = usize::from(frame.rows);
                let ncols = usize::from(frame.cols);
                let mut any_dirty = false;
                for r in 0..nrows {
                    if staged_dirty[r] {
                        if let Some(ref row) = staged_rows[r] {
                            if staged_hashes[r] == hashes.hashes[s][r] && row_equals_slice(&frame.screens[s], ncols, r, row) {
                                staged_dirty[r] = false;
                                staged_rows[r] = None;
                            } else {
                                any_dirty = true;
                            }
                        } else {
                            staged_dirty[r] = false;
                        }
                    }
                }
                if any_dirty {
                    advance_to!(staged_ns);
                    // 1. Motion search (decoupled discovery).
                    let cand = if staged_dirty.iter().filter(|&&d| d).count() >= 2 {
                        find_best_scroll(&frame.screens[s], frame.rows, frame.cols, &hashes.hashes[s], &staged_hashes, &staged_rows, &staged_dirty)
                    } else {
                        None
                    };
                    if let Some(c) = cand {
                        chunk_scrolls.entries.push(ScrollRef {
                            time_ns: staged_ns,
                            move_index: move_in_beat,
                            screen: frame.active,
                            top: c.top,
                            bottom: c.bottom,
                            k: c.k,
                            explicit: false,
                            wrap_bits: 0,
                        });
                        if c.saved_cells >= 24 {
                            // Snapshot non-dirty rows inside [top..=bottom] before scrolling.
                            for r in usize::from(c.top)..=usize::from(c.bottom) {
                                if staged_rows[r].is_none() {
                                    let base = r * ncols;
                                    staged_rows[r] = Some((0..ncols).map(|col| frame.screens[s].cell(base + col)).collect());
                                    staged_dirty[r] = true;
                                    staged_bounds[r] = (0, ncols as u16);
                                }
                            }
                            put_scroll(&mut body, &mut frame, c.top, c.bottom, c.k)?;
                            hashes.apply_scroll(frame.active, c.top, c.bottom, c.k);
                            stats.one_scrolls_emitted += 1;
                        }
                    }

                    // 2. Count residual changed cells and decide between sparse MoveWriter vs bitmap+dict.
                    let mut residual_cells = 0usize;
                    let mut res_dirty_rows = vec![false; nrows];
                    for r in 0..nrows {
                        if let Some(ref row) = staged_rows[r] {
                            let base = r * ncols;
                            for col in 0..ncols {
                                if frame.screens[s].cell(base + col) != row[col] {
                                    residual_cells += 1;
                                    res_dirty_rows[r] = true;
                                }
                            }
                        }
                    }
                    let target_cursor = if $restore_cursor { staged_last_cursor } else { None };
                    if residual_cells > 0 {
                        // Sparse candidate bytes (space-preserving MoveWriter).
                        let mut sparse_buf = Vec::new();
                        let mut sparse_pen = pen.clone();
                        let mut sparse_frame = frame.clone();
                        for r in 0..nrows {
                            if res_dirty_rows[r] {
                                if let Some(ref row) = staged_rows[r] {
                                    let (lo, hi) = if staged_bounds[r].0 < staged_bounds[r].1 && cand.is_none() {
                                        staged_bounds[r]
                                    } else {
                                        (0, ncols as u16)
                                    };
                                    write_space_preserving(&mut sparse_buf, &mut sparse_pen, &mut sparse_frame, r as u16, lo, &row[usize::from(lo)..usize::from(hi)]);
                                }
                            }
                        }
                        if let Some(cur) = target_cursor {
                            if sparse_frame.cursor != cur {
                                sparse_buf.push(OP_MOVE);
                                put_var(&mut sparse_buf, zig(i64::from(cur.0) - i64::from(sparse_frame.cursor.0)));
                                put_var(&mut sparse_buf, zig(i64::from(cur.1) - i64::from(sparse_frame.cursor.1)));
                                sparse_frame.cursor = cur;
                            }
                        }

                        // Bitmap candidate selection according to `policy`.
                        let mut bm_buf = Vec::new();
                        let use_mode_a = dicts.cells.len() <= CELL_DICT_MODE_A_LIMIT;
                        let try_bm = match policy {
                            HybridPolicy::AlwaysSparse => false,
                            HybridPolicy::MinRaw | HybridPolicy::AlwaysBitmap | HybridPolicy::AlwaysBitmapFreqRanked => residual_cells >= 8,
                            HybridPolicy::DensityAware => {
                                if use_mode_a {
                                    residual_cells >= 24
                                } else {
                                    residual_cells >= 48
                                }
                            }
                        };
                        if try_bm {
                            encode_bitmap_delta(
                                &mut bm_buf,
                                &frame,
                                &staged_rows,
                                &res_dirty_rows,
                                &mut dicts,
                                use_mode_a,
                                target_cursor.unwrap_or(sparse_frame.cursor),
                            );
                        }

                        let pick_bm = !bm_buf.is_empty()
                            && match policy {
                                HybridPolicy::AlwaysSparse => false,
                                HybridPolicy::MinRaw => bm_buf.len() < sparse_buf.len(),
                                HybridPolicy::AlwaysBitmap
                                | HybridPolicy::AlwaysBitmapFreqRanked
                                | HybridPolicy::DensityAware => true,
                            };

                        if pick_bm {
                            body.extend_from_slice(&bm_buf);
                            // Apply target cells + hashes + cursor to live frame.
                            for r in 0..nrows {
                                if res_dirty_rows[r] {
                                    if let Some(ref row) = staged_rows[r] {
                                        let base = r * ncols;
                                        for col in 0..ncols {
                                            let old = frame.screens[s].cell(base + col);
                                            let new = row[col];
                                            if old != new {
                                                hashes.update_cell(frame.active, r as u16, col as u16, &old, &new);
                                                frame.screens[s].set(base + col, &new);
                                            }
                                        }
                                    }
                                }
                            }
                            frame.cursor = target_cursor.unwrap_or(sparse_frame.cursor);
                            if use_mode_a {
                                stats.one_changes_bitmap_cell += 1;
                            } else {
                                stats.one_changes_bitmap_gs += 1;
                            }
                        } else {
                            body.extend_from_slice(&sparse_buf);
                            for r in 0..nrows {
                                if res_dirty_rows[r] {
                                    if let Some(ref row) = staged_rows[r] {
                                        let base = r * ncols;
                                        for col in 0..ncols {
                                            let old = frame.screens[s].cell(base + col);
                                            let new = row[col];
                                            if old != new {
                                                hashes.update_cell(frame.active, r as u16, col as u16, &old, &new);
                                            }
                                        }
                                    }
                                }
                            }
                            frame = sparse_frame;
                            pen = sparse_pen;
                            stats.one_changes_sparse += 1;
                        }
                    }
                }
                staged_active = false;
                staged_rows.clear();
                staged_hashes.clear();
                staged_dirty.clear();
                staged_bounds.clear();
                staged_last_cursor = None;
            }
        }};
    }

    let mut cell_buf: Vec<Cell> = Vec::new();
    for ev in &loaded.events {
        match ev {
            ReplayEvent::BeginChange => {
                in_one = true;
            }
            ReplayEvent::EndChange => {
                flush_staged!(true);
                if one_begun_in_stream {
                    body.push(OP_ONE);
                    one_begun_in_stream = false;
                    move_in_beat += 1;
                }
                in_one = false;
            }
            ReplayEvent::Write { now_ns, row, col, cells } => {
                if in_one {
                    let beat = now_ns.saturating_sub(loaded.origin_ns) / BEAT_NS;
                    if staged_active && beat > staged_ns.saturating_sub(loaded.origin_ns) / BEAT_NS {
                        flush_staged!(true);
                    }
                    let s = usize::from(frame.active);
                    let nrows = usize::from(frame.rows);
                    let ncols = usize::from(frame.cols);
                    if !staged_active {
                        staged_active = true;
                        staged_ns = *now_ns;
                        staged_rows = vec![None; nrows];
                        staged_hashes = hashes.hashes[s].clone();
                        staged_dirty = vec![false; nrows];
                        staged_bounds = vec![(u16::MAX, 0); nrows];
                        staged_last_cursor = None;
                    }
                    let r = usize::from(*row);
                    let c0 = usize::from(*col);
                    let row_buf = staged_rows[r].get_or_insert_with(|| {
                        let base = r * ncols;
                        (0..ncols).map(|c| frame.screens[s].cell(base + c)).collect()
                    });
                    let mut last_end = None;
                    for (i, oc) in cells.iter().enumerate() {
                        let gid = dicts.intern_glyph(&oc.text)?;
                        let new_c = [gid, oc.fg, oc.bg, oc.attr, oc.underline_color, oc.link];
                        let old_c = row_buf[c0 + i];
                        if old_c != new_c {
                            let col_u16 = (c0 + i) as u16;
                            staged_hashes[r] ^= cell_hash(col_u16, &old_c) ^ cell_hash(col_u16, &new_c);
                            row_buf[c0 + i] = new_c;
                            staged_dirty[r] = true;
                            if col_u16 < staged_bounds[r].0 {
                                staged_bounds[r].0 = col_u16;
                            }
                            if col_u16 + 1 > staged_bounds[r].1 {
                                staged_bounds[r].1 = col_u16 + 1;
                            }
                            last_end = Some(col_u16 + 1);
                        }
                    }
                    if let Some(end_col) = last_end {
                        staged_last_cursor = Some((*row, end_col));
                    }
                } else {
                    // Bare write outside OP_ONE: sparse space-preserving MoveWriter in exact order!
                    let s = usize::from(frame.active);
                    let base = frame.index(*row, *col);
                    cell_buf.clear();
                    let mut same = true;
                    for (i, oc) in cells.iter().enumerate() {
                        let gid = dicts.intern_glyph(&oc.text)?;
                        let c = [gid, oc.fg, oc.bg, oc.attr, oc.underline_color, oc.link];
                        if c != frame.screens[s].cell(base + i) {
                            same = false;
                        }
                        cell_buf.push(c);
                    }
                    if !same {
                        advance_to!(*now_ns);
                        for (i, nc) in cell_buf.iter().enumerate() {
                            let old_c = frame.screens[s].cell(base + i);
                            if old_c != *nc {
                                hashes.update_cell(frame.active, *row, *col + i as u16, &old_c, nc);
                            }
                        }
                        write_space_preserving(&mut body, &mut pen, &mut frame, *row, *col, &cell_buf);
                        move_in_beat += 1;
                    }
                }
            }
            ReplayEvent::Cursor { now_ns, row, col } => {
                flush_staged!(false);
                if frame.cursor != (*row, *col) {
                    advance_to!(*now_ns);
                    body.push(OP_MOVE);
                    put_var(&mut body, zig(i64::from(*row) - i64::from(frame.cursor.0)));
                    put_var(&mut body, zig(i64::from(*col) - i64::from(frame.cursor.1)));
                    frame.cursor = (*row, *col);
                    if !in_one {
                        move_in_beat += 1;
                    }
                }
            }
            ReplayEvent::Scroll { now_ns, top, bottom, k } => {
                flush_staged!(true);
                advance_to!(*now_ns);
                chunk_scrolls.entries.push(ScrollRef {
                    time_ns: *now_ns,
                    move_index: move_in_beat,
                    screen: frame.active,
                    top: *top,
                    bottom: *bottom,
                    k: *k,
                    explicit: true,
                    wrap_bits: 0,
                });
                put_scroll(&mut body, &mut frame, *top, *bottom, *k)?;
                hashes.apply_scroll(frame.active, *top, *bottom, *k);
                if !in_one {
                    move_in_beat += 1;
                }
            }
            ReplayEvent::Resize { now_ns, rows, cols } => {
                flush_staged!(true);
                if (frame.rows, frame.cols) != (*rows, *cols) {
                    advance_to!(*now_ns);
                    body.push(OP_RESIZE);
                    put_var(&mut body, u64::from(*rows));
                    put_var(&mut body, u64::from(*cols));
                    frame.resize(*rows, *cols);
                    hashes.recompute_from_frame(&frame);
                    if !in_one {
                        move_in_beat += 1;
                    }
                }
            }
            ReplayEvent::Screen { now_ns, alternate } => {
                flush_staged!(true);
                if frame.active != u8::from(*alternate) {
                    advance_to!(*now_ns);
                    body.extend_from_slice(&[OP_SCREEN, u8::from(*alternate)]);
                    frame.active = u8::from(*alternate);
                    if !in_one {
                        move_in_beat += 1;
                    }
                }
            }
            ReplayEvent::CursorFlags { now_ns, flags } => {
                flush_staged!(true);
                if frame.cursor_flags != (*flags & 15) {
                    advance_to!(*now_ns);
                    body.extend_from_slice(&[OP_CURSOR, *flags & 15]);
                    frame.cursor_flags = *flags & 15;
                    if !in_one {
                        move_in_beat += 1;
                    }
                }
            }
            ReplayEvent::Extra { now_ns, bytes } => {
                flush_staged!(true);
                if frame.extra != *bytes {
                    advance_to!(*now_ns);
                    body.push(OP_EXTRA);
                    put_var(&mut body, bytes.len() as u64);
                    body.extend_from_slice(bytes);
                    frame.extra = bytes.clone();
                    if !in_one {
                        move_in_beat += 1;
                    }
                }
            }
            ReplayEvent::Bell { now_ns } => {
                flush_staged!(true);
                advance_to!(*now_ns);
                body.push(OP_BELL);
                if !in_one {
                    move_in_beat += 1;
                }
            }
        }
    }
    flush_staged!(true);
    if one_begun_in_stream {
        body.push(OP_ONE);
    }
    close_chunk(
        &mut cur_chunk_idx,
        &mut body,
        &mut slice_starts,
        &mut full_map,
        &mut chunk_scrolls,
        &dicts,
        &mut dict_base_g,
        &mut dict_base_s,
        &mut dict_base_c,
        &mut chunks,
    );
    stats.encode_ms = t_enc.elapsed().as_secs_f64() * 1e3;

    // Pack chunks independently AND with 32KB chunk-0 seeded Zstd dictionary.
    let mut cctx = CCtx::create();
    let t_p1 = Instant::now();
    for ch in &mut chunks {
        let mut full_raw = Vec::with_capacity(ch.raw_body.len() + ch.dict_delta_bytes + ch.scroll_index_raw.len());
        full_raw.extend_from_slice(&ch.raw_body);
        full_raw.extend_from_slice(&ch.scroll_index_raw);
        stats.raw_total_bytes += full_raw.len() + ch.dict_delta_bytes;
        stats.scroll_index_raw_bytes += ch.scroll_index_raw.len();
        stats.scroll_index_zstd_bytes += compress(&ch.scroll_index_raw, zstd_level)?.map_or(ch.scroll_index_raw.len(), |v| v.len());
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

    Ok(HybridArchive { origin_ns: loaded.origin_ns, dicts, chunks, stats })
}

fn encode_bitmap_delta(
    out: &mut Vec<u8>,
    frame: &Frame,
    staged_rows: &[Option<Vec<Cell>>],
    dirty_rows: &[bool],
    dicts: &mut HybridDicts,
    use_mode_a: bool,
    end_cursor: (u16, u16),
) {
    let s = usize::from(frame.active);
    let nrows = usize::from(frame.rows);
    let ncols = usize::from(frame.cols);
    out.push(if use_mode_a { OP_BITMAP_CELL } else { OP_BITMAP_GS });
    put_var(out, u64::from(end_cursor.0));
    put_var(out, u64::from(end_cursor.1));
    let rbytes = nrows.div_ceil(8);
    let cbytes = ncols.div_ceil(8);
    let rstart = out.len();
    out.resize(rstart + rbytes, 0);
    let mut vals_a = Vec::new();
    let mut vals_g = Vec::new();
    let mut vals_s = Vec::new();
    for r in 0..nrows {
        if !dirty_rows[r] {
            continue;
        }
        let Some(ref row) = staged_rows[r] else { continue };
        out[rstart + r / 8] |= 1 << (r % 8);
        let cstart = out.len();
        out.resize(cstart + cbytes, 0);
        let base = r * ncols;
        for col in 0..ncols {
            let new_c = row[col];
            if frame.screens[s].cell(base + col) != new_c {
                out[cstart + col / 8] |= 1 << (col % 8);
                let sid = dicts.intern_style([new_c[L_FG], new_c[L_BG], new_c[L_ATTR], new_c[L_UNDERLINE_COLOR], new_c[L_LINK]]);
                if use_mode_a {
                    let cid = dicts.intern_cell(new_c[L_GLYPH], sid);
                    put_var(&mut vals_a, u64::from(cid));
                } else {
                    put_var(&mut vals_g, u64::from(new_c[L_GLYPH]));
                    put_var(&mut vals_s, u64::from(sid));
                }
            }
        }
    }
    if use_mode_a {
        out.extend_from_slice(&vals_a);
    } else {
        out.extend_from_slice(&vals_g);
        out.extend_from_slice(&vals_s);
    }
}
