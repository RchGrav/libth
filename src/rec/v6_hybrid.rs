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

use std::time::Instant;

use super::frame::Frame;
use super::motion::{cell_hash, find_best_scroll, row_equals_slice, RowHashes};
use super::moves::{
    Glyphs, Pen, OP_BELL, OP_CURSOR, OP_EXTRA, OP_MOVE, OP_ONE, OP_RESIZE, OP_SCREEN, OP_SLICE,
};
use super::replay::{LoadedRecording, ReplayEvent};
use super::scroll_index::{ScrollIndex, ScrollRef};
use super::v6_dict::StyleTuple;
use super::v6_space_pen::{put_beats, put_scroll, write_space_preserving};
use super::{
    put_var, zig, Cell, CHUNK_BEATS, L_ATTR, L_BG, L_FG, L_GLYPH, L_LINK, L_UNDERLINE_COLOR, SLICE_BEATS,
};
use crate::{Error, Result, BEAT_NS};

pub(super) const OP_BITMAP_CELL: u8 = 245; // row-aligned bitmap + complete-cell IDs + cursor
pub(super) const OP_BITMAP_GS: u8 = 246; // row-aligned bitmap + separated glyph_id & style_id + cursor
const SLICE_BYTE_CAP: usize = 256 * 1024;
const CELL_DICT_MODE_A_LIMIT: usize = 8192;

mod archive;
mod stage;
pub use archive::{HybridArchive, HybridChunk, HybridDicts, HybridStats};
use stage::{Output, Stage};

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
    let mut staged = Stage::default();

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
                let need_byte_slice = !in_one
                    && within > cur_beat
                    && body.len().saturating_sub(cur_slice_start_off) >= SLICE_BYTE_CAP;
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

    macro_rules! flush_staged {
        ($restore_cursor:expr) => {{
            if staged.active {
                if staged.changed(&frame, &hashes) {
                    advance_to!(staged.ns);
                    staged.emit(
                        Output {
                            frame: &mut frame,
                            hashes: &mut hashes,
                            pen: &mut pen,
                            dicts: &mut dicts,
                            body: &mut body,
                            chunk_scrolls: &mut chunk_scrolls,
                            move_in_beat,
                            stats: &mut stats,
                            policy,
                        },
                        $restore_cursor,
                    )?;
                }
                staged = Stage::default();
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
            ReplayEvent::Write {
                now_ns,
                row,
                col,
                cells,
            } => {
                if in_one {
                    let beat = now_ns.saturating_sub(loaded.origin_ns) / BEAT_NS;
                    if staged.active && beat > staged.ns.saturating_sub(loaded.origin_ns) / BEAT_NS {
                        flush_staged!(true);
                    }
                    staged.write(&frame, &hashes, &mut dicts, *now_ns, (*row, *col), cells)?;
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
            ReplayEvent::Scroll {
                now_ns,
                top,
                bottom,
                k,
            } => {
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

    archive::pack(&mut chunks, &dicts, &mut stats, zstd_level)?;
    Ok(HybridArchive {
        origin_ns: loaded.origin_ns,
        dicts,
        chunks,
        stats,
    })
}
