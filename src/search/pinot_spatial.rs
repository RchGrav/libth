//! Incremental `O(changed_rows)` spatial screen row extractor for Pinot search.
//! Compares `L_GLYPH` row signatures directly on `Screen` before UTF-8 lookup
//! or allocation, and skips spatial traversal entirely on non-spatial beats.
use crate::search::scan::{Hit, Sink};
use crate::{
    pinot::{
        block::{BeatOp, BeatRecord},
        color::attr::WIDE_TRAIL,
        glyphs::GlyphTable,
        layers::{spatial_flags, Screen, L_GLYPH},
        player::PinotPlayer,
        search_pinot::dump_screen_text,
    },
    search::{dedup_profile, similar_dedup, Profile, SlidingDedup},
    Result,
};

#[derive(Default)]
pub(crate) struct SpatialTracker {
    pub prev_alt: bool,
    pub prev_dims: (u16, u16),
    pub prev_kf_epoch: Option<(u32, u16)>,
    pub prev_row_gids: Vec<u32>,
    pub row_buf: String,
    pub spatial: Vec<String>,
    pub alt_slots: Vec<Option<(Hit, u64, String, Profile)>>,
    pub inline_latest: Vec<Option<(Hit, u64, String)>>,
}

#[inline]
fn cell_gid_sig(cell: &[u32; 6]) -> u32 {
    if cell[3] & WIDE_TRAIL != 0 {
        u32::MAX
    } else {
        cell[L_GLYPH]
    }
}

#[inline]
fn row_gids_match(grid: &Screen, row: u16, prev_gids: &[u32]) -> bool {
    let cols = usize::from(grid.cols);
    let start = grid.idx(row, 0);
    let cells = &grid.data[start..start + cols];
    if cells.len() != prev_gids.len() {
        return false;
    }
    for (cell, &pg) in cells.iter().zip(prev_gids) {
        if cell_gid_sig(cell) != pg {
            return false;
        }
    }
    true
}

fn capture_row_gids_and_text(
    grid: &Screen,
    glyphs: &GlyphTable,
    row: u16,
    prev_gids: &mut [u32],
    out: &mut String,
) {
    out.clear();
    let cols = usize::from(grid.cols);
    let start = grid.idx(row, 0);
    let cells = &grid.data[start..start + cols];
    for (c, cell) in cells.iter().enumerate() {
        let sig = cell_gid_sig(cell);
        prev_gids[c] = sig;
        if sig == u32::MAX {
            continue;
        }
        if sig == 0 {
            out.push(' ');
        } else {
            out.push_str(glyphs.resolve(sig));
        }
    }
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
}

#[inline]
pub(crate) fn beat_touches_spatial(
    rec: Option<&BeatRecord>,
    prev_dims: (u16, u16),
    prev_alt: bool,
) -> bool {
    let Some(r) = rec else {
        return true;
    };
    if r.is_keyframe() || !r.glyph_adds.is_empty() || r.glyphs.is_some() {
        return true;
    }
    if let Some(d) = &r.differential {
        let alt = (d.spatial_flags & spatial_flags::ALT_SCREEN) != 0;
        if !d.diff_from_kf.is_empty() || (d.spatial_h, d.spatial_w) != prev_dims || alt != prev_alt
        {
            return true;
        }
    }
    r.ops.iter().any(|op| {
        matches!(
            op,
            BeatOp::SpatialXor(_)
                | BeatOp::SpatialRotate { .. }
                | BeatOp::SpatialResize { .. }
                | BeatOp::SubBeat(_)
        )
    })
}

impl SpatialTracker {
    pub fn new() -> Self {
        Self {
            prev_dims: (u16::MAX, u16::MAX),
            row_buf: String::with_capacity(256),
            ..Self::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn scan_subbeats(
        &mut self,
        player: &mut PinotPlayer,
        beat: u64,
        time: u64,
        start_ns: u64,
        line_base: u64,
        logical_dedup: &mut SlidingDedup<(Hit, u64)>,
        sink: &mut impl Sink,
    ) -> Result<u64> {
        let sub_counts = player.beat_subbeat_unwind_counts(beat);
        let max_k = sub_counts.len();
        if max_k == 0 {
            return Ok(0);
        }
        self.prev_kf_epoch = None;
        for (idx, k) in sub_counts.into_iter().enumerate() {
            sink.checkpoint()?;
            player.seek_beat_unwind(beat, k)?;
            let alt = (player.spatial.flags & spatial_flags::ALT_SCREEN) != 0;
            let head = player.logical_head as usize;
            let picture = dump_screen_text(&player.spatial.grid, &player.glyphs);
            let rows = player.spatial.grid.rows as usize;
            self.spatial.resize_with(rows, String::new);
            if alt && self.alt_slots.len() < rows {
                self.alt_slots.resize(rows, None);
            }
            let hit = Hit {
                at: time.max(start_ns),
                time,
                op: (idx + 1) as u64,
                ..Default::default()
            };
            for (i, text) in picture.lines().enumerate() {
                if self.spatial[i] == text {
                    if alt && !text.is_empty() {
                        if let Some(slot) = self.alt_slots.get_mut(i).and_then(Option::as_mut) {
                            slot.1 = hit.at;
                        }
                    }
                    continue;
                }
                self.spatial[i].clear();
                self.spatial[i].push_str(text);
                let row_hit = Hit {
                    line: line_base + head as u64 + i as u64 + 1,
                    ..hit
                };
                if alt {
                    if text.is_empty() {
                        if let Some((old_hit, old_end, old_text, _)) = self.alt_slots[i].take() {
                            sink.add_span(old_hit, old_end, true, old_text);
                        }
                        continue;
                    }
                    let prof = dedup_profile(text);
                    if let Some((prev_hit, prev_end, prev_text, prev_prof)) = &mut self.alt_slots[i]
                    {
                        if similar_dedup(prev_prof, prev_text, &prof, text) {
                            let start_at = prev_hit.at;
                            *prev_hit = Hit {
                                at: start_at,
                                ..row_hit
                            };
                            *prev_end = row_hit.at;
                            prev_text.clear();
                            prev_text.push_str(text);
                            *prev_prof = prof;
                            continue;
                        }
                    }
                    if let Some((old_hit, old_end, old_text, _)) = self.alt_slots[i].take() {
                        sink.add_span(old_hit, old_end, true, old_text);
                    }
                    self.alt_slots[i] = Some((row_hit, row_hit.at, text.to_owned(), prof));
                } else if !text.is_empty() {
                    logical_dedup.push((row_hit, row_hit.at), text.to_owned(), None);
                    for ((sh, end), st) in logical_dedup.drain_settled(1) {
                        sink.add_span(sh, end, false, st);
                    }
                }
            }
        }
        Ok((max_k + 1) as u64)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn scan_beat(
        &mut self,
        region: bool,
        spatial_touched: bool,
        dict_changed: bool,
        has_subbeats: bool,
        grid: &Screen,
        glyphs: &GlyphTable,
        alt: bool,
        head: usize,
        line_base: u64,
        hit: Hit,
        logical_dedup: &mut SlidingDedup<(Hit, u64)>,
        sink: &mut impl Sink,
    ) {
        let rows = grid.rows as usize;
        let cols = grid.cols as usize;
        if !spatial_touched && (grid.rows, grid.cols) == self.prev_dims && alt == self.prev_alt {
            if alt {
                for slot in self.alt_slots.iter_mut().take(rows).flatten() {
                    slot.1 = hit.at;
                }
            } else {
                for slot in self.inline_latest.iter_mut().take(rows).flatten() {
                    slot.1 = hit.at;
                }
            }
            return;
        }
        let kf_epoch = (glyphs.kf_major, glyphs.kf_minor);
        let mut gids_valid = !dict_changed
            && !has_subbeats
            && self.prev_kf_epoch == Some(kf_epoch)
            && self.prev_dims == (grid.rows, grid.cols)
            && self.prev_alt == alt
            && self.prev_row_gids.len() == rows * cols;
        if !region && self.prev_alt != alt {
            if alt {
                for (h, end, t) in self.inline_latest.drain(..).flatten() {
                    logical_dedup.push((h, end), t, None);
                    for ((sh, se), st) in logical_dedup.drain_settled(1) {
                        sink.add_span(sh, se, false, st);
                    }
                }
            } else {
                for (old_hit, old_end, old_text, _) in self.alt_slots.drain(..).flatten() {
                    sink.add_span(old_hit, old_end, true, old_text);
                }
            }
            self.spatial.clear();
            self.prev_alt = alt;
            gids_valid = false;
        }
        if !region && !alt && self.spatial.len() != rows {
            self.spatial.clear();
            self.inline_latest.clear();
            gids_valid = false;
        }
        self.prev_dims = (grid.rows, grid.cols);
        self.prev_kf_epoch = Some(kf_epoch);
        if self.prev_row_gids.len() != rows * cols {
            self.prev_row_gids.resize(rows * cols, u32::MAX - 1);
            gids_valid = false;
        }
        self.spatial.resize_with(rows, String::new);
        if !region && alt && self.alt_slots.len() < rows {
            self.alt_slots.resize(rows, None);
        }
        for i in 0..rows {
            let gid_slice = &mut self.prev_row_gids[i * cols..(i + 1) * cols];
            if gids_valid && row_gids_match(grid, i as u16, gid_slice) {
                if !region && !self.spatial[i].is_empty() {
                    if alt {
                        if let Some(slot) = self.alt_slots.get_mut(i).and_then(Option::as_mut) {
                            slot.1 = hit.at;
                        }
                    } else if let Some(slot) =
                        self.inline_latest.get_mut(i).and_then(Option::as_mut)
                    {
                        slot.1 = hit.at;
                    }
                }
                continue;
            }
            capture_row_gids_and_text(grid, glyphs, i as u16, gid_slice, &mut self.row_buf);
            let text = self.row_buf.as_str();
            if self.spatial[i] == text {
                if !region && !text.is_empty() {
                    if alt {
                        if let Some(slot) = self.alt_slots.get_mut(i).and_then(Option::as_mut) {
                            slot.1 = hit.at;
                        }
                    } else if let Some(slot) =
                        self.inline_latest.get_mut(i).and_then(Option::as_mut)
                    {
                        slot.1 = hit.at;
                    }
                }
                continue;
            }
            self.spatial[i].clear();
            self.spatial[i].push_str(text);
            let row_hit = Hit {
                line: line_base + head as u64 + i as u64 + 1,
                ..hit
            };
            if region {
                sink.add(row_hit, text.into());
            } else if alt {
                if text.is_empty() {
                    if let Some((old_hit, old_end, old_text, _)) = self.alt_slots[i].take() {
                        sink.add_span(old_hit, old_end, true, old_text);
                    }
                    continue;
                }
                let prof = dedup_profile(text);
                if let Some((prev_hit, prev_end, prev_text, prev_prof)) = &mut self.alt_slots[i] {
                    if similar_dedup(prev_prof, prev_text, &prof, text) {
                        let start_at = prev_hit.at;
                        *prev_hit = Hit {
                            at: start_at,
                            ..row_hit
                        };
                        *prev_end = row_hit.at;
                        prev_text.clear();
                        prev_text.push_str(text);
                        *prev_prof = prof;
                        continue;
                    }
                }
                if let Some((old_hit, old_end, old_text, _)) = self.alt_slots[i].take() {
                    sink.add_span(old_hit, old_end, true, old_text);
                }
                self.alt_slots[i] = Some((row_hit, row_hit.at, text.to_owned(), prof));
            } else if text.is_empty() {
                if let Some(slot) = self.inline_latest.get_mut(i) {
                    if let Some((old_hit, old_end, old_text)) = slot.take() {
                        logical_dedup.push((old_hit, old_end), old_text, None);
                    }
                }
            } else {
                if self.inline_latest.len() <= i {
                    self.inline_latest.resize(i + 1, None);
                }
                if let Some((old_hit, old_end, old_text)) = self.inline_latest[i].take() {
                    logical_dedup.push((old_hit, old_end), old_text, None);
                }
                self.inline_latest[i] = Some((row_hit, row_hit.at, text.to_owned()));
            }
        }
    }

    pub fn flush(self, mut logical_dedup: SlidingDedup<(Hit, u64)>, sink: &mut impl Sink) {
        for (h, end, t) in self.inline_latest.into_iter().flatten() {
            logical_dedup.push((h, end), t, None);
        }
        for ((h, end), t) in logical_dedup.into_items() {
            sink.add_span(h, end, false, t);
        }
        let mut remaining_alt: Vec<(Hit, u64, String)> = self
            .alt_slots
            .into_iter()
            .flatten()
            .map(|(h, end, t, _)| (h, end, t))
            .collect();
        remaining_alt.sort_by_key(|(h, _, _)| (h.at, h.line));
        for (h, end, t) in remaining_alt {
            sink.add_span(h, end, true, t);
        }
    }
}
