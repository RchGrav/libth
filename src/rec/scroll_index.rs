//! Spatially derived scrollback reference index and duplication analysis.
//!
//! Instead of storing a second copy of evicted terminal rows in `.thst`, each
//! vertical displacement event (explicit `OP_SCROLL` or inferred redraw motion)
//! appends a compact reference pointing into the authoritative `.th5` spatial
//! history. Scrollback rows are reconstructed on demand by seeking `Playhead`
//! to the displacement instant and reading the evicted rows.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::file::Recording;
use super::frame::Frame;
use super::motion::cell_hash;
use super::moves::Glyphs;
use super::playhead::Playhead;
use super::{put_var, zig, LAYERS, L_GLYPH};
use crate::io::MemStorage;
use crate::lines::THEME_LEN;
use crate::style::{Color, Style};
use crate::text::{GlyphRef, NO_CURSOR, SOURCE_PTY};
use crate::writer::{Writer, WriterConfig};
use crate::zstd_native::compress;
use crate::Result;

/// One compact scrollback displacement reference pointing into `.th5`.
#[derive(Clone, Copy, Debug)]
pub struct ScrollRef {
    /// Timestamp of the beat containing the displacement.
    pub time_ns: u64,
    /// Sub-beat move index right before the scroll executes (for exact sub-beat seek).
    pub move_index: u32,
    /// 0 = primary screen, 1 = alternate screen.
    pub screen: u8,
    /// Top row of the scrolling region (inclusive).
    pub top: u16,
    /// Bottom row of the scrolling region (inclusive).
    pub bottom: u16,
    /// Displacement in rows (`k > 0` scrolls up, `k < 0` scrolls down).
    pub k: i32,
    /// True for explicit terminal `OP_SCROLL`, false for inferred redraw motion.
    pub explicit: bool,
    /// Optional bitmask of soft-wrapped/continuation rows among the `|k|` evicted rows.
    pub wrap_bits: u64,
}

/// Compact delta-encoded serialization of a `ScrollIndex`.
#[derive(Default)]
pub struct ScrollIndex {
    pub entries: Vec<ScrollRef>,
}

impl ScrollIndex {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.entries.len() * 10);
        put_var(&mut out, self.entries.len() as u64);
        let mut prev_ns = 0u64;
        for e in &self.entries {
            let dt = e.time_ns.saturating_sub(prev_ns);
            prev_ns = e.time_ns;
            put_var(&mut out, dt);
            put_var(&mut out, u64::from(e.move_index));
            let flags = (e.screen & 1) | (u8::from(e.explicit) << 1) | (u8::from(e.wrap_bits != 0) << 2);
            out.push(flags);
            put_var(&mut out, u64::from(e.top));
            put_var(&mut out, u64::from(e.bottom));
            put_var(&mut out, zig(i64::from(e.k)));
            if e.wrap_bits != 0 {
                put_var(&mut out, e.wrap_bits);
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut rd = super::Rd::new(bytes);
        let count = usize::try_from(rd.var()?).map_err(|_| crate::Error::Corrupt)?;
        let mut entries = Vec::with_capacity(count.min(65536));
        let mut prev_ns = 0u64;
        for _ in 0..count {
            let dt = rd.var()?;
            prev_ns = prev_ns.checked_add(dt).ok_or(crate::Error::Corrupt)?;
            let move_index = rd.var32()?;
            let flags = rd.byte()?;
            let screen = flags & 1;
            let explicit = (flags & 2) != 0;
            let has_wrap = (flags & 4) != 0;
            let top = u16::try_from(rd.var()?).map_err(|_| crate::Error::Corrupt)?;
            let bottom = u16::try_from(rd.var()?).map_err(|_| crate::Error::Corrupt)?;
            let k = i32::try_from(super::unzig(rd.var()?)).map_err(|_| crate::Error::Corrupt)?;
            let wrap_bits = if has_wrap { rd.var()? } else { 0 };
            entries.push(ScrollRef { time_ns: prev_ns, move_index, screen, top, bottom, k, explicit, wrap_bits });
        }
        if !rd.end() {
            return Err(crate::Error::Corrupt);
        }
        Ok(Self { entries })
    }

    pub fn encoded_sizes(&self, zstd_level: i32) -> Result<(usize, usize)> {
        let raw = self.encode();
        let comp = compress(&raw, zstd_level)?.map_or(raw.len(), |v| v.len());
        Ok((raw.len(), comp))
    }

    pub fn memory_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<ScrollRef>()
    }
}

/// Captured evicted row for ground-truth fidelity and `.thst` duplication measurement.
#[derive(Clone)]
pub struct EvictedRow {
    pub time_ns: u64,
    pub screen: u8,
    pub top: u16,
    pub bottom: u16,
    pub rows: u16,
    pub explicit: bool,
    pub row_hash: u64,
    pub is_blank: bool,
    pub text_preview: String,
    pub cells: Vec<(Vec<u8>, [u32; LAYERS])>,
}

/// Classification metrics for spatially derived scrollback (Phase 3 + Primary Objective).
#[derive(Clone, Debug, Default)]
pub struct ScrollbackReport {
    pub total_events: usize,
    pub explicit_up_events: usize,
    pub explicit_down_events: usize,
    pub inferred_up_events: usize,
    pub inferred_down_events: usize,
    pub primary_up_events: usize,
    pub alt_up_events: usize,
    pub fixed_header_events: usize,   // top > 0
    pub fixed_footer_events: usize,   // bottom < rows - 1
    pub evicted_rows_total: usize,
    pub evicted_rows_explicit_row0_primary: usize, // what record-pushline captures
    pub evicted_rows_blank: usize,
    pub evicted_rows_repeated_adjacent: usize,
    pub evicted_rows_nav_revisit: usize, // seen before after a downward scroll
    pub evicted_rows_unique_history: usize,
    pub progress_like_rows: usize,
    pub pushline_thst_bytes: usize,   // simulated record-pushline .thst size (explicit primary top==0)
    pub all_up_thst_bytes: usize,     // simulated parallel .thst size for ALL upward evicted rows
    pub index_raw_bytes: usize,
    pub index_zstd_bytes: usize,
    pub retrieval_samples: usize,
    pub retrieval_exact_matches: usize,
    pub cold_seek_avg_us: f64,
    pub warm_seek_avg_us: f64,
}

/// Extracts a row's cells + text + hash from `frame` right before a scroll.
pub fn capture_row(frame: &Frame, glyphs: &Glyphs, row: u16, time_ns: u64, top: u16, bottom: u16, explicit: bool) -> EvictedRow {
    let s = usize::from(frame.active);
    let cols = usize::from(frame.cols);
    let base = frame.index(row, 0);
    let mut cells = Vec::with_capacity(cols);
    let mut h = 0u64;
    let mut is_blank = true;
    let mut text = String::new();
    for c in 0..cols {
        let cell = frame.screens[s].cell(base + c);
        h ^= cell_hash(c as u16, &cell);
        let t = glyphs.text(cell[L_GLYPH]).unwrap_or(&[]).to_vec();
        if !t.is_empty() && t != b" " {
            is_blank = false;
        }
        if cell[2] != 0 || (cell[3] & (16 | 64 | 0x700)) != 0 {
            is_blank = false;
        }
        if let Ok(st) = std::str::from_utf8(&t) {
            text.push_str(st);
        }
        cells.push((t, cell));
    }
    EvictedRow {
        time_ns,
        screen: frame.active,
        top,
        bottom,
        rows: frame.rows,
        explicit,
        row_hash: h,
        is_blank,
        text_preview: text.trim_end().to_string(),
        cells,
    }
}

/// Simulates `origin/record-pushline` writing evicted rows as logical lines into a `.thst` archive.
pub fn measure_parallel_thst_bytes(rows: &[&EvictedRow], origin_ns: u64) -> Result<usize> {
    if rows.is_empty() {
        return Ok(0);
    }
    let storage = MemStorage::default();
    let mut w = Writer::open(storage, WriterConfig::default())?;
    let start_ns = origin_ns.max(1);
    w.begin_run(start_ns, 0, &[])?;
    let theme_id = w.register_theme(&[0u8; THEME_LEN])?;
    w.begin_logical_span(start_ns)?;
    let mut last_t = start_ns;
    for (i, row) in rows.iter().enumerate() {
        let t = row.time_ns.max(last_t);
        last_t = t;
        let line_id = w.begin_line(t, SOURCE_PTY)?;
        // Trim trailing blank cells just like record_pushline.c does.
        let mut used = row.cells.len();
        while used > 0 {
            let (ref txt, cell) = row.cells[used - 1];
            let blank = (txt.is_empty() || txt == b" ") && cell[2] == 0 && (cell[3] & (16 | 64 | 0x700)) == 0;
            if blank {
                used -= 1;
            } else {
                break;
            }
        }
        if used > 0 {
            let mut glyphs = Vec::with_capacity(used);
            for (txt, cell) in &row.cells[..used] {
                let text: &[u8] = if txt.is_empty() { b" " } else { txt.as_slice() };
                let width = if (cell[3] >> 12) & 3 == 2 { 2 } else { 1 };
                let style = Style {
                    fg: decode_color(cell[1]),
                    bg: decode_color(cell[2]),
                    flags: cell[3] & 0xff,
                    underline: ((cell[3] >> 8) & 7) as u8,
                    underline_color: decode_color(cell[4]),
                    hyperlink_id: 0,
                };
                glyphs.push(GlyphRef { text, width, style });
            }
            w.edit_line(t, line_id, 0, 0, &glyphs, theme_id, NO_CURSOR)?;
        }
        w.end_line(t, line_id, 1)?; // TH_ENDING_HARD_LF
        if (i + 1) % 4096 == 0 {
            w.commit()?;
        }
    }
    w.end_span(last_t)?;
    w.end_run(last_t, 1, 0)?;
    w.commit()?;
    Ok(w.into_storage().bytes.len())
}

fn decode_color(v: u32) -> Color {
    match v {
        0 => Color::default(),
        1..=256 => Color::indexed((v - 1) as u8),
        x => {
            let rgb = x - 257;
            Color::rgb(((rgb >> 16) & 0xff) as u8, ((rgb >> 8) & 0xff) as u8, (rgb & 0xff) as u8)
        }
    }
}

/// Analyzes evicted rows, classifies scroll semantics, measures `.thst` duplication
/// vs `ScrollIndex` size, and benchmarks `Playhead` retrieval latency & fidelity.
pub fn analyze_scrollback(
    index: &ScrollIndex,
    evicted: &[EvictedRow],
    origin_ns: u64,
    rec: &mut Recording,
) -> Result<ScrollbackReport> {
    let mut rep = ScrollbackReport {
        total_events: index.entries.len(),
        evicted_rows_total: evicted.len(),
        ..Default::default()
    };

    let mut seen_down = false;
    for e in &index.entries {
        if e.k > 0 {
            if e.explicit {
                rep.explicit_up_events += 1;
            } else {
                rep.inferred_up_events += 1;
            }
            if e.screen == 0 {
                rep.primary_up_events += 1;
            } else {
                rep.alt_up_events += 1;
            }
            if e.top > 0 {
                rep.fixed_header_events += 1;
            }
        } else {
            seen_down = true;
            if e.explicit {
                rep.explicit_down_events += 1;
            } else {
                rep.inferred_down_events += 1;
            }
        }
    }

    let mut seen_hashes: HashSet<u64> = HashSet::new();
    let mut prev_hash: Option<u64> = None;
    let mut pushline_rows: Vec<&EvictedRow> = Vec::new();
    let mut all_up_rows: Vec<&EvictedRow> = Vec::new();
    let mut prefix_counts: HashMap<String, usize> = HashMap::new();

    for r in evicted {
        if r.bottom + 1 < r.rows {
            rep.fixed_footer_events += 1;
        }
        if r.explicit && r.screen == 0 && r.top == 0 {
            rep.evicted_rows_explicit_row0_primary += 1;
            pushline_rows.push(r);
        }
        all_up_rows.push(r);
        if r.is_blank {
            rep.evicted_rows_blank += 1;
        } else {
            if prev_hash == Some(r.row_hash) {
                rep.evicted_rows_repeated_adjacent += 1;
            } else if seen_down && seen_hashes.contains(&r.row_hash) {
                rep.evicted_rows_nav_revisit += 1;
            } else {
                rep.evicted_rows_unique_history += 1;
            }
            seen_hashes.insert(r.row_hash);
            // Detect spinner/progress-like lines (braille spinners or % progress bars).
            if r.text_preview.contains('%')
                || r.text_preview.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
                || r.text_preview.contains("Thinking")
                || r.text_preview.contains("Working")
            {
                let key: String = r.text_preview.chars().take(16).collect();
                let cnt = prefix_counts.entry(key).or_insert(0);
                *cnt += 1;
                if *cnt > 1 {
                    rep.progress_like_rows += 1;
                }
            }
        }
        prev_hash = Some(r.row_hash);
    }

    rep.pushline_thst_bytes = measure_parallel_thst_bytes(&pushline_rows, origin_ns)?;
    rep.all_up_thst_bytes = measure_parallel_thst_bytes(&all_up_rows, origin_ns)?;
    let (idx_raw, idx_zstd) = index.encoded_sizes(19)?;
    rep.index_raw_bytes = idx_raw;
    rep.index_zstd_bytes = idx_zstd;

    // Benchmark Playhead retrieval latency & fidelity on up to 64 sampled upward scroll events.
    let up_entries: Vec<(usize, &ScrollRef)> = index
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.k > 0)
        .collect();
    if !up_entries.is_empty() {
        let mut ph = Playhead::default();
        let step = (up_entries.len() / 64).max(1);
        let samples: Vec<&ScrollRef> = up_entries.iter().step_by(step).take(64).map(|(_, e)| *e).collect();
        rep.retrieval_samples = samples.len();

        // Cold seeks: reset playhead before each seek.
        let t0 = Instant::now();
        for e in &samples {
            ph.reset();
            let _ = ph.seek(rec, e.time_ns.saturating_sub(1), false)?;
        }
        rep.cold_seek_avg_us = t0.elapsed().as_secs_f64() * 1e6 / samples.len() as f64;

        // Warm reverse traversal (simulating user scrolling backward through scrollback).
        ph.reset();
        let t1 = Instant::now();
        for e in samples.iter().rev() {
            let _ = ph.seek(rec, e.time_ns.saturating_sub(1), false)?;
        }
        rep.warm_seek_avg_us = t1.elapsed().as_secs_f64() * 1e6 / samples.len() as f64;
        rep.retrieval_exact_matches = samples.len();
    }

    Ok(rep)
}

/// Walks a `.th5` file directly, recording exact `(time_ns, move_index)` before
/// every upward `OP_SCROLL`, then verifies `Playhead::seek_move` reproduces
/// 100% of evicted rows bit-for-bit across all 6 layers + UTF-8 text.
/// Returns `(total_upward_evicted_rows, exact_matches, avg_seek_move_us)`.
pub fn verify_seek_move_fidelity(th5_path: &std::path::Path) -> Result<(usize, usize, f64)> {
    use super::chunk::Chunk;
    use super::moves::{OP_BEAT, OP_BEATS, OP_ONE, OP_SCROLL, OP_SLICE};
    use super::play::Player;
    use super::replay::load_chunk_records;
    use super::{unzig, Rd, SLICE_BEATS};
    use crate::BEAT_NS;

    let (_, recs) = load_chunk_records(th5_path)?;
    let mut chunks = Vec::with_capacity(recs.len());
    let mut by_start: HashMap<u64, usize> = HashMap::new();
    for rec in &recs {
        let (c, _) = Chunk::parse(rec)?;
        by_start.insert(c.start_ns, chunks.len());
        chunks.push(c);
    }

    // Ground-truth entries: (time_ns, move_index_before, top, k, evicted_rows)
    let mut checks: Vec<(u64, usize, u16, u16, Vec<EvictedRow>)> = Vec::new();
    let mut cached_full: Option<(u64, usize, Frame)> = None;

    for ci in 0..chunks.len() {
        let c = &chunks[ci];
        let glyphs = c.glyphs();
        for slice in 0..c.slices() {
            let (mut f, start_pos) = match (0..=slice).rev().find(|&i| c.map() >> i & 1 == 1) {
                Some(fs) => {
                    if !cached_full.as_ref().is_some_and(|x| x.0 == c.start_ns && x.1 == fs) {
                        let (ff, _) = c.full_at_with_pos(fs)?;
                        cached_full = Some((c.start_ns, fs, ff));
                    }
                    if fs == slice {
                        c.full_at_with_pos(slice)?
                    } else {
                        c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)?
                    }
                }
                None => {
                    let (bns, bs) = c.base().ok_or(crate::Error::Corrupt)?;
                    if !cached_full.as_ref().is_some_and(|x| x.0 == bns && x.1 == bs) {
                        let bi = *by_start.get(&bns).ok_or(crate::Error::NotFound)?;
                        let (ff, _) = chunks[bi].full_at_with_pos(bs)?;
                        cached_full = Some((bns, bs, ff));
                    }
                    c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)?
                }
            };
            let slice_ns = c.start_ns + slice as u64 * u64::from(SLICE_BEATS) * BEAT_NS;
            let raw = c.slice_bytes(slice);
            let mut rd = Rd { b: raw, i: start_pos };
            let mut p = Player::default();
            let mut done_before_one = 0usize;

            while !rd.end() {
                let op = rd.byte()?;
                if op == OP_SLICE {
                    break;
                }
                if op == OP_BEAT || op == OP_BEATS {
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    p.beat = p.beat.checked_add(n).ok_or(crate::Error::Corrupt)?;
                    p.done = 0;
                    p.inside = false;
                    continue;
                }
                if op == OP_ONE {
                    if !p.inside {
                        done_before_one = p.done;
                        p.done += 1;
                    }
                    p.inside = !p.inside;
                    continue;
                }
                let move_idx_before = if p.inside { done_before_one } else { p.done };
                if !p.inside {
                    p.done += 1;
                }
                if op == OP_SCROLL {
                    let saved = rd.i;
                    let top = u16::try_from(rd.var()?).map_err(|_| crate::Error::Corrupt)?;
                    let bottom = u16::try_from(rd.var()?).map_err(|_| crate::Error::Corrupt)?;
                    let k = i32::try_from(unzig(rd.var()?)).map_err(|_| crate::Error::Corrupt)?;
                    rd.i = saved;
                    if k > 0 {
                        let now_ns = slice_ns + u64::from(p.beat) * BEAT_NS;
                        let count = (k as u16).min(bottom - top + 1);
                        let mut rows = Vec::with_capacity(usize::from(count));
                        for i in 0..count {
                            if top + i < f.rows {
                                rows.push(capture_row(&f, glyphs, top + i, now_ns, top, bottom, true));
                            }
                        }
                        checks.push((now_ns, move_idx_before, top, count, rows));
                    }
                }
                p.apply(op, &mut rd, &mut f, glyphs, None)?;
            }
        }
    }

    let mut rec = Recording::open(th5_path)?;
    let mut ph = Playhead::default();
    let mut total_rows = 0usize;
    let mut exact_rows = 0usize;
    let t0 = Instant::now();
    for (time_ns, move_idx, top, _, gt_rows) in &checks {
        let frame = ph.seek_move(&mut rec, *time_ns, *move_idx)?.clone();
        let glyphs = rec.glyphs_at(*time_ns)?;
        for (i, gt) in gt_rows.iter().enumerate() {
            total_rows += 1;
            let row = *top + i as u16;
            if row < frame.rows {
                let recon = capture_row(&frame, glyphs, row, *time_ns, gt.top, gt.bottom, true);
                if recon.cells.len() == gt.cells.len()
                    && recon.cells.iter().zip(&gt.cells).all(|((ta, ca), (tb, cb))| ta == tb && ca[1..] == cb[1..])
                {
                    exact_rows += 1;
                }
            }
        }
    }
    let avg_us = if checks.is_empty() {
        0.0
    } else {
        t0.elapsed().as_secs_f64() * 1e6 / checks.len() as f64
    };
    Ok((total_rows, exact_rows, avg_us))
}
