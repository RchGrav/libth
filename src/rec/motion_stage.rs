//! Staged change buffering, multi-region/sub-rectangle motion compensation,
//! and exact byte verification at `begin_change()` / `end_change()` boundaries.

use std::collections::HashMap;
use std::time::Instant;

use super::frame::Frame;
use super::motion::{cell_hash, row_equals_slice, MotionStats, RowHashes};
use super::motion_rect::{find_all_scrolls, RectScroll};
use super::moves::{Glyphs, MoveWriter, FIRST_DEFINED};
use super::{Cell, L_GLYPH};
use crate::{Error, Result};

const PENDING_BIT: u32 = 0x8000_0000;

/// Recorded metadata for one inferred vertical scroll discovered by motion search.
/// Recorded independently of whether the encoder chose `OP_SCROLL` or in-place writes.
#[derive(Clone, Copy, Debug)]
pub struct InferredScroll {
    pub time_ns: u64,
    pub screen: u8,
    pub top: u16,
    pub bottom: u16,
    pub left: u16,
    pub right: u16,
    pub k: i32,
    pub matched_rows: u16,
    pub encoded_as_scroll: bool,
    pub inplace_bytes: usize,
    pub scroll_bytes: usize,
}

pub(super) struct MotionStage {
    pub enabled: bool,
    pub hashes: RowHashes,
    pub stats: MotionStats,
    pub inferred: Vec<InferredScroll>,
    pub skip_search_once: bool,
    active: bool,
    staged_ns: u64,
    staged_beat: u64,
    staged_rows: Vec<Option<Vec<Cell>>>,
    staged_hashes: Vec<u64>,
    dirty: Vec<bool>,
    dirty_bounds: Vec<(u16, u16)>,
    pending_glyphs: Vec<Vec<u8>>,
    pending_map: HashMap<Vec<u8>, u32>,
    last_write_cursor: Option<(u16, u16)>,
}

impl MotionStage {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            enabled: false,
            hashes: RowHashes::new(rows, cols),
            stats: MotionStats::default(),
            inferred: Vec::new(),
            skip_search_once: false,
            active: false,
            staged_ns: 0,
            staged_beat: 0,
            staged_rows: Vec::new(),
            staged_hashes: Vec::new(),
            dirty: Vec::new(),
            dirty_bounds: Vec::new(),
            pending_glyphs: Vec::new(),
            pending_map: HashMap::new(),
            last_write_cursor: None,
        }
    }

    pub fn has_staged(&self) -> bool {
        self.active
    }

    pub fn staged_beat(&self) -> u64 {
        self.staged_beat
    }

    pub fn staged_ns(&self) -> u64 {
        self.staged_ns
    }

    pub fn memory_bytes(&self) -> usize {
        let mut bytes = self.hashes.memory_bytes();
        bytes += self.staged_rows.capacity() * std::mem::size_of::<Option<Vec<Cell>>>();
        for row in self.staged_rows.iter().flatten() {
            bytes += row.capacity() * std::mem::size_of::<Cell>();
        }
        bytes += self.staged_hashes.capacity() * std::mem::size_of::<u64>();
        bytes += self.dirty.capacity() * std::mem::size_of::<bool>();
        bytes += self.pending_glyphs.capacity() * std::mem::size_of::<Vec<u8>>();
        for g in &self.pending_glyphs {
            bytes += g.capacity();
        }
        bytes
    }

    pub fn clear_stage(&mut self) {
        self.active = false;
        self.staged_rows.clear();
        self.staged_hashes.clear();
        self.dirty.clear();
        self.dirty_bounds.clear();
        self.pending_glyphs.clear();
        self.pending_map.clear();
        self.last_write_cursor = None;
    }

    /// Stages one `write(row, col, cells)` call inside `begin_change()..end_change()`.
    pub fn stage_write(
        &mut self,
        frame: &Frame,
        glyphs: &Glyphs,
        now_ns: u64,
        beat: u64,
        (row, col): (u16, u16),
        cells: &[super::recorder::CellIn],
    ) {
        let s = usize::from(frame.active);
        let nrows = usize::from(frame.rows);
        let ncols = usize::from(frame.cols);
        if !self.active {
            self.active = true;
            self.staged_ns = now_ns;
            self.staged_beat = beat;
            self.staged_rows.clear();
            self.staged_rows.resize(nrows, None);
            self.staged_hashes.clear();
            self.staged_hashes.extend_from_slice(&self.hashes.hashes[s]);
            self.dirty.clear();
            self.dirty.resize(nrows, false);
            self.dirty_bounds.clear();
            self.dirty_bounds.resize(nrows, (u16::MAX, 0));
            self.pending_glyphs.clear();
            self.pending_map.clear();
            self.last_write_cursor = None;
        }

        let r = usize::from(row);
        let c0 = usize::from(col);
        let t0 = Instant::now();
        let row_buf = self.staged_rows[r].get_or_insert_with(|| {
            let base = r * ncols;
            (0..ncols).map(|c| frame.screens[s].cell(base + c)).collect()
        });

        let mut last_diff_end: Option<u16> = None;
        for (i, ci) in cells.iter().enumerate() {
            let g = match glyphs.find(ci.text) {
                Some(id) => id,
                None => match self.pending_map.get(ci.text) {
                    Some(&id) => id,
                    None => {
                        let id = PENDING_BIT | (self.pending_glyphs.len() as u32);
                        let owned = ci.text.to_vec();
                        self.pending_glyphs.push(owned.clone());
                        self.pending_map.insert(owned, id);
                        id
                    }
                },
            };
            let new_cell = [g, ci.fg, ci.bg, ci.attr, ci.underline_color, ci.link];
            let old_cell = row_buf[c0 + i];
            if old_cell != new_cell {
                let col_u16 = (c0 + i) as u16;
                self.staged_hashes[r] ^= cell_hash(col_u16, &old_cell) ^ cell_hash(col_u16, &new_cell);
                row_buf[c0 + i] = new_cell;
                self.dirty[r] = true;
                let b = &mut self.dirty_bounds[r];
                if col_u16 < b.0 {
                    b.0 = col_u16;
                }
                if col_u16 + 1 > b.1 {
                    b.1 = col_u16 + 1;
                }
                last_diff_end = Some(col_u16 + 1);
            }
        }
        if let Some(end_col) = last_diff_end {
            self.last_write_cursor = Some((row, end_col));
        }
        self.stats.hash_update_ns += t0.elapsed().as_nanos() as u64;
    }

    /// Checks whether any staged row actually differs from `frame`.
    pub fn has_net_changes(&mut self, frame: &Frame) -> bool {
        if !self.active {
            return false;
        }
        let s = usize::from(frame.active);
        let ncols = usize::from(frame.cols);
        let mut any = false;
        for r in 0..self.dirty.len() {
            if !self.dirty[r] {
                continue;
            }
            if let Some(ref row) = self.staged_rows[r] {
                if self.staged_hashes[r] == self.hashes.hashes[s][r]
                    && row_equals_slice(&frame.screens[s], ncols, r, row)
                {
                    self.dirty[r] = false;
                    self.staged_rows[r] = None;
                } else {
                    any = true;
                }
            } else {
                self.dirty[r] = false;
            }
        }
        any
    }

    /// Finalizes glyph IDs, runs multi-region & sub-rectangle motion search,
    /// emits `BM6R`/`BM6M` markers before cell mutations, and commits full-width
    /// `OP_SCROLL`s plus residual or `OP_BITMAP_GS` cell writes.
    #[allow(clippy::too_many_arguments)]
    pub fn commit(
        &mut self,
        body: &mut Vec<u8>,
        w: &mut MoveWriter,
        frame: &mut Frame,
        glyphs: &mut Glyphs,
        old_glyphs: Option<&Glyphs>,
        restore_cursor: bool,
    ) -> Result<()> {
        let s = usize::from(frame.active);
        let nrows = usize::from(frame.rows);
        let ncols = usize::from(frame.cols);
        let staged_ns = self.staged_ns;
        self.stats.changes_seen += 1;

        // Resolve pending glyphs and remap if chunk renumbering occurred.
        if old_glyphs.is_some() || !self.pending_glyphs.is_empty() {
            for r in 0..nrows {
                if !self.dirty[r] {
                    continue;
                }
                if let Some(ref mut row) = self.staged_rows[r] {
                    let mut h = 0u64;
                    for (c, cell) in row.iter_mut().enumerate() {
                        let g = cell[L_GLYPH];
                        if g & PENDING_BIT != 0 {
                            let text = &self.pending_glyphs[(g & !PENDING_BIT) as usize];
                            cell[L_GLYPH] = match glyphs.find(text) {
                                Some(id) => id,
                                None => {
                                    MoveWriter::define(body, text);
                                    glyphs.define(text).map_err(|_| Error::InvalidArg)?
                                }
                            };
                        } else if let Some(old_g) = old_glyphs {
                            if g >= FIRST_DEFINED {
                                let text = old_g.text(g).ok_or(Error::Corrupt)?;
                                cell[L_GLYPH] = match glyphs.find(text) {
                                    Some(id) => id,
                                    None => {
                                        MoveWriter::define(body, text);
                                        glyphs.define(text).map_err(|_| Error::InvalidArg)?
                                    }
                                };
                            }
                        }
                        h ^= cell_hash(c as u16, cell);
                    }
                    self.staged_hashes[r] = h;
                }
            }
        }

        let t_search = Instant::now();
        let skip_motion = std::mem::replace(&mut self.skip_search_once, false);
        let all_cands = if !skip_motion && self.dirty.iter().filter(|&&d| d).count() >= 2 {
            self.stats.changes_searched += 1;
            find_all_scrolls(&frame.screens[s], frame.rows, frame.cols, glyphs, &self.staged_rows, &self.dirty)
        } else {
            Vec::new()
        };
        self.stats.search_ns += t_search.elapsed().as_nanos() as u64;

        let mut chosen_full: Vec<RectScroll> = Vec::new();

        for c in all_cands {
            self.stats.candidates_found += 1;
            if !c.is_full_width(frame.cols) {
                // Sub-rectangle scroll: emit atomic BM6R marker before any cell
                // writes mutate `frame`, so playback viewports and search read
                // the displaced cells from the intact pre-change frame.
                let mut mark = Vec::with_capacity(20);
                mark.extend_from_slice(b"\0BM6R\x00\0\0");
                for word in [c.top, c.bottom, c.left, c.right] {
                    mark.extend_from_slice(&word.to_le_bytes());
                }
                mark.extend_from_slice(&c.k.to_le_bytes());
                let old = std::mem::take(&mut frame.extra);
                w.extra(body, frame, &mark);
                w.extra(body, frame, &old);
                self.stats.displaced_rows += u64::from(c.matched_rows);
                self.inferred.push(InferredScroll {
                    time_ns: staged_ns,
                    screen: frame.active,
                    top: c.top,
                    bottom: c.bottom,
                    left: c.left,
                    right: c.right,
                    k: c.k,
                    matched_rows: c.matched_rows,
                    encoded_as_scroll: false,
                    inplace_bytes: 0,
                    scroll_bytes: 0,
                });
                continue;
            }

            let (use_scroll, inplace_len, scroll_len) = if c.saved_cells >= 160 {
                (true, 0, 0)
            } else {
                let t_verify = Instant::now();
                let (il, sl) = measure_encoded_bytes(
                    w,
                    frame,
                    &self.staged_rows,
                    &self.dirty,
                    c,
                    self.last_write_cursor,
                    restore_cursor,
                )?;
                self.stats.verify_ns += t_verify.elapsed().as_nanos() as u64;
                (sl < il, il, sl)
            };
            self.inferred.push(InferredScroll {
                time_ns: staged_ns,
                screen: frame.active,
                top: c.top,
                bottom: c.bottom,
                left: c.left,
                right: c.right,
                k: c.k,
                matched_rows: c.matched_rows,
                encoded_as_scroll: use_scroll,
                inplace_bytes: inplace_len,
                scroll_bytes: scroll_len,
            });
            if use_scroll {
                chosen_full.push(c);
            } else {
                let mut mark = b"\0BM6M".to_vec();
                mark.extend(c.top.to_le_bytes());
                mark.extend(c.bottom.to_le_bytes());
                mark.extend(c.k.to_le_bytes());
                let old = std::mem::take(&mut frame.extra);
                w.extra(body, frame, &mark);
                w.extra(body, frame, &old);
                self.stats.scrolls_rejected_bytes += 1;
            }
        }

        if !chosen_full.is_empty() {
            let mut targets: Vec<Option<Vec<Cell>>> = std::mem::take(&mut self.staged_rows);
            for c in &chosen_full {
                let top = usize::from(c.top);
                for (offset, target) in targets[top..=usize::from(c.bottom)].iter_mut().enumerate() {
                    if target.is_none() {
                        let base = (top + offset) * ncols;
                        *target = Some((0..ncols).map(|col| frame.screens[s].cell(base + col)).collect());
                    }
                }
            }
            for c in &chosen_full {
                w.scroll(body, frame, c.top, c.bottom, c.k)?;
                self.hashes.apply_scroll(frame.active, c.top, c.bottom, c.k);
                self.stats.scrolls_emitted += 1;
                self.stats.displaced_rows += u64::from(c.matched_rows);
            }
            for (r, target) in targets.iter().enumerate() {
                if let Some(ref row) = target {
                    let base = r * ncols;
                    for (col, &new) in row[..ncols].iter().enumerate() {
                        let old = frame.screens[s].cell(base + col);
                        if old != new {
                            self.hashes.update_cell(frame.active, r as u16, col as u16, &old, &new);
                        }
                    }
                    w.write(body, frame, r as u16, 0, row)?;
                }
            }
        } else {
            let bitmap = super::bitmap::candidate(frame, &self.staged_rows);
            let start = body.len();
            let saved = bitmap.as_ref().map(|_| (w.clone(), frame.cursor));
            for r in 0..nrows {
                if !self.dirty[r] {
                    continue;
                }
                if let Some(ref row) = self.staged_rows[r] {
                    let (lo, hi) = self.dirty_bounds[r];
                    if lo < hi {
                        w.write(body, frame, r as u16, lo, &row[usize::from(lo)..usize::from(hi)])?;
                    }
                    self.hashes.hashes[s][r] = self.staged_hashes[r];
                }
            }
            if let (Some(bytes), Some((writer, cursor))) = (bitmap, saved) {
                if bytes.len() < body.len() - start {
                    body.truncate(start);
                    body.extend(bytes);
                    *w = writer;
                    frame.cursor = cursor;
                }
            }
        }

        if restore_cursor {
            if let Some(cur) = self.last_write_cursor {
                if frame.cursor != cur {
                    w.go(body, frame, cur.0, cur.1);
                }
            }
        }
        self.clear_stage();
        Ok(())
    }
}

fn measure_encoded_bytes(
    w: &MoveWriter,
    frame: &Frame,
    staged_rows: &[Option<Vec<Cell>>],
    dirty: &[bool],
    cand: RectScroll,
    last_cursor: Option<(u16, u16)>,
    restore_cursor: bool,
) -> Result<(usize, usize)> {
    let s = usize::from(frame.active);
    let nrows = usize::from(frame.rows);
    let ncols = usize::from(frame.cols);

    let mut w1 = w.clone();
    let mut f1 = frame.clone();
    let mut b1 = Vec::new();
    for r in 0..nrows {
        if dirty[r] {
            if let Some(ref row) = staged_rows[r] {
                w1.write(&mut b1, &mut f1, r as u16, 0, row)?;
            }
        }
    }
    if restore_cursor {
        if let Some(cur) = last_cursor {
            if f1.cursor != cur {
                w1.go(&mut b1, &mut f1, cur.0, cur.1);
            }
        }
    }

    let mut w2 = w.clone();
    let mut f2 = frame.clone();
    let mut b2 = Vec::new();
    let mut extra_targets: Vec<(usize, Vec<Cell>)> = Vec::new();
    let top = usize::from(cand.top);
    for (i, target) in staged_rows[top..=usize::from(cand.bottom)].iter().enumerate() {
        if target.is_none() {
            let r = top + i;
            let base = r * ncols;
            extra_targets.push((r, (0..ncols).map(|col| frame.screens[s].cell(base + col)).collect()));
        }
    }
    w2.scroll(&mut b2, &mut f2, cand.top, cand.bottom, cand.k)?;
    let mut ei = 0;
    for (r, target) in staged_rows[..nrows].iter().enumerate() {
        if let Some(row) = target {
            w2.write(&mut b2, &mut f2, r as u16, 0, row)?;
        } else if ei < extra_targets.len() && extra_targets[ei].0 == r {
            w2.write(&mut b2, &mut f2, r as u16, 0, &extra_targets[ei].1)?;
            ei += 1;
        }
    }
    if restore_cursor {
        if let Some(cur) = last_cursor {
            if f2.cursor != cur {
                w2.go(&mut b2, &mut f2, cur.0, cur.1);
            }
        }
    }
    Ok((b1.len(), b2.len()))
}
