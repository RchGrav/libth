//! Compare sparse writes and bitmap deltas after compensating for a scroll.

use super::super::replay::OwnedCell;
use super::*;

#[derive(Default)]
pub(super) struct Stage {
    pub active: bool,
    pub ns: u64,
    rows: Vec<Option<Vec<Cell>>>,
    hashes: Vec<u64>,
    dirty: Vec<bool>,
    bounds: Vec<(u16, u16)>,
    last_cursor: Option<(u16, u16)>,
}

pub(super) struct Output<'a> {
    pub frame: &'a mut Frame,
    pub hashes: &'a mut RowHashes,
    pub pen: &'a mut Pen,
    pub dicts: &'a mut HybridDicts,
    pub body: &'a mut Vec<u8>,
    pub chunk_scrolls: &'a mut ScrollIndex,
    pub move_in_beat: u32,
    pub stats: &'a mut HybridStats,
    pub policy: HybridPolicy,
}

impl Stage {
    pub fn write(
        &mut self,
        frame: &Frame,
        hashes: &RowHashes,
        dicts: &mut HybridDicts,
        now_ns: u64,
        (row, col): (u16, u16),
        cells: &[OwnedCell],
    ) -> Result<()> {
        let s = usize::from(frame.active);
        let nrows = usize::from(frame.rows);
        let ncols = usize::from(frame.cols);
        if !self.active {
            self.active = true;
            self.ns = now_ns;
            self.rows = vec![None; nrows];
            self.hashes = hashes.hashes[s].clone();
            self.dirty = vec![false; nrows];
            self.bounds = vec![(u16::MAX, 0); nrows];
            self.last_cursor = None;
        }
        let r = usize::from(row);
        let c0 = usize::from(col);
        let row_buf = self.rows[r].get_or_insert_with(|| {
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
                self.hashes[r] ^= cell_hash(col_u16, &old_c) ^ cell_hash(col_u16, &new_c);
                row_buf[c0 + i] = new_c;
                self.dirty[r] = true;
                if col_u16 < self.bounds[r].0 {
                    self.bounds[r].0 = col_u16;
                }
                if col_u16 + 1 > self.bounds[r].1 {
                    self.bounds[r].1 = col_u16 + 1;
                }
                last_end = Some(col_u16 + 1);
            }
        }
        if let Some(end_col) = last_end {
            self.last_cursor = Some((row, end_col));
        }

        Ok(())
    }

    pub fn changed(&mut self, frame: &Frame, hashes: &RowHashes) -> bool {
        let s = usize::from(frame.active);
        let ncols = usize::from(frame.cols);
        for (r, dirty) in self.dirty.iter_mut().enumerate() {
            if !*dirty {
                continue;
            }
            let Some(row) = &self.rows[r] else {
                *dirty = false;
                continue;
            };
            if self.hashes[r] == hashes.hashes[s][r] && row_equals_slice(&frame.screens[s], ncols, r, row) {
                *dirty = false;
                self.rows[r] = None;
            }
        }
        self.dirty.iter().any(|&d| d)
    }

    pub fn emit(&mut self, out: Output<'_>, restore_cursor: bool) -> Result<()> {
        let Output {
            frame,
            hashes,
            pen,
            dicts,
            body,
            chunk_scrolls,
            move_in_beat,
            stats,
            policy,
        } = out;
        let s = usize::from(frame.active);
        let nrows = usize::from(frame.rows);
        let ncols = usize::from(frame.cols);
        let cand = if self.dirty.iter().filter(|&&d| d).count() >= 2 {
            find_best_scroll(
                &frame.screens[s],
                frame.rows,
                frame.cols,
                &hashes.hashes[s],
                &self.hashes,
                &self.rows,
                &self.dirty,
            )
        } else {
            None
        };
        if let Some(c) = cand {
            chunk_scrolls.entries.push(ScrollRef {
                time_ns: self.ns,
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
                    if self.rows[r].is_none() {
                        let base = r * ncols;
                        self.rows[r] = Some((0..ncols).map(|col| frame.screens[s].cell(base + col)).collect());
                        self.dirty[r] = true;
                        self.bounds[r] = (0, ncols as u16);
                    }
                }
                put_scroll(body, frame, c.top, c.bottom, c.k)?;
                hashes.apply_scroll(frame.active, c.top, c.bottom, c.k);
                stats.one_scrolls_emitted += 1;
            }
        }

        // 2. Count residual changed cells and decide between sparse MoveWriter vs bitmap+dict.
        let mut residual_cells = 0usize;
        let mut res_dirty_rows = vec![false; nrows];
        for (r, dirty) in res_dirty_rows.iter_mut().enumerate() {
            if let Some(ref row) = self.rows[r] {
                let base = r * ncols;
                for (col, &value) in row[..ncols].iter().enumerate() {
                    if frame.screens[s].cell(base + col) != value {
                        residual_cells += 1;
                        *dirty = true;
                    }
                }
            }
        }
        let target_cursor = if restore_cursor { self.last_cursor } else { None };
        if residual_cells > 0 {
            // Sparse candidate bytes (space-preserving MoveWriter).
            let mut sparse_buf = Vec::new();
            let mut sparse_pen = pen.clone();
            let mut sparse_frame = frame.clone();
            for (r, &dirty) in res_dirty_rows.iter().enumerate() {
                if dirty {
                    if let Some(ref row) = self.rows[r] {
                        let (lo, hi) = if self.bounds[r].0 < self.bounds[r].1 && cand.is_none() {
                            self.bounds[r]
                        } else {
                            (0, ncols as u16)
                        };
                        write_space_preserving(
                            &mut sparse_buf,
                            &mut sparse_pen,
                            &mut sparse_frame,
                            r as u16,
                            lo,
                            &row[usize::from(lo)..usize::from(hi)],
                        );
                    }
                }
            }
            if let Some(cur) = target_cursor {
                if sparse_frame.cursor != cur {
                    sparse_buf.push(OP_MOVE);
                    put_var(
                        &mut sparse_buf,
                        zig(i64::from(cur.0) - i64::from(sparse_frame.cursor.0)),
                    );
                    put_var(
                        &mut sparse_buf,
                        zig(i64::from(cur.1) - i64::from(sparse_frame.cursor.1)),
                    );
                    sparse_frame.cursor = cur;
                }
            }

            // Bitmap candidate selection according to `policy`.
            let mut bm_buf = Vec::new();
            let use_mode_a = dicts.cells.len() <= CELL_DICT_MODE_A_LIMIT;
            let try_bm = match policy {
                HybridPolicy::AlwaysSparse => false,
                HybridPolicy::MinRaw | HybridPolicy::AlwaysBitmap | HybridPolicy::AlwaysBitmapFreqRanked => {
                    residual_cells >= 8
                }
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
                    frame,
                    &self.rows,
                    &res_dirty_rows,
                    dicts,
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

            for (r, &dirty) in res_dirty_rows.iter().enumerate() {
                if !dirty {
                    continue;
                }
                let Some(row) = &self.rows[r] else {
                    continue;
                };
                let base = r * ncols;
                for (col, &new) in row.iter().enumerate() {
                    let old = frame.screens[s].cell(base + col);
                    if old != new {
                        hashes.update_cell(frame.active, r as u16, col as u16, &old, &new);
                        if pick_bm {
                            frame.screens[s].set(base + col, &new);
                        }
                    }
                }
            }
            if pick_bm {
                body.extend_from_slice(&bm_buf);
                frame.cursor = target_cursor.unwrap_or(sparse_frame.cursor);
                if use_mode_a {
                    stats.one_changes_bitmap_cell += 1;
                } else {
                    stats.one_changes_bitmap_gs += 1;
                }
            } else {
                body.extend_from_slice(&sparse_buf);
                *frame = sparse_frame;
                *pen = sparse_pen;
                stats.one_changes_sparse += 1;
            }
        }
        Ok(())
    }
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
                let sid = dicts.intern_style([
                    new_c[L_FG],
                    new_c[L_BG],
                    new_c[L_ATTR],
                    new_c[L_UNDERLINE_COLOR],
                    new_c[L_LINK],
                ]);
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
