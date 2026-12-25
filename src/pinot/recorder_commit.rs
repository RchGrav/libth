//! 16 Hz beat commit, RLE keyframe/differential cascade, and zero-burst live
//! wire promotion for `PinotRecorder`.

use super::block::{flags, BeatOp, BeatRecord, Differential, KeyframeHeader};
use super::recorder::PinotRecorder;
use super::rle::{
    detect_spatial_rotate, encode_cell_xor_counted, encode_combined_keyframe,
    encode_spatial_keyframe,
};
use super::BLOCK_BEATS;

impl PinotRecorder {
    pub fn commit_beat(&mut self, beat: u64) -> Option<BeatRecord> {
        self.commit(beat, false)
    }

    pub(super) fn commit(&mut self, beat: u64, live: bool) -> Option<BeatRecord> {
        self.initial_order.clear();
        let block_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let beat_in_block = (beat % u64::from(BLOCK_BEATS)) as u16;

        self.flush_pending_logical_ops();
        let cur_len = self.logical.lines.len() as u64;
        let mut ops: Vec<BeatOp> = std::mem::take(&mut self.pending_logical_ops);

        let force_kf = !self.committed_any
            || self.pending_resize_barrier
            || self.pending_alt_barrier;
        let geometry = self.keyframe_geometry_differs();
        let unchanged = std::mem::take(&mut self.band_compared)
            && self.changed_cells.is_none()
            && self.pending_subbeats.is_empty()
            && self.pending_spatial_resize.is_none()
            && !force_kf;
        let mut subbeats = if unchanged {
            Vec::new()
        } else {
            self.close_steps(false)
        };
        let pending_resize = self.pending_spatial_resize.take();
        let spatial_changed = pending_resize.is_some();
        let range = if force_kf || spatial_changed {
            None
        } else {
            self.changed_cells
        };

        let need_step = (!force_kf && !geometry) || live;
        let (spatial_delta, diff_cells) =
            if unchanged || self.spatial_curr.h_spatial == 0 || !need_step {
                (Vec::new(), 0)
            } else if spatial_changed {
                (
                    encode_spatial_keyframe(&self.spatial_curr.grid),
                    self.spatial_curr.grid.cells(),
                )
            } else {
                encode_cell_xor_counted(&self.spatial_kf.grid, &self.spatial_curr.grid, range)
            };

        let cursor_changed = self.spatial_curr.cursor
            != self
                .cur_block
                .records
                .last()
                .map(|r| r.cursor)
                .unwrap_or_default();
        let mouse_events = self.mouse.take();
        let mut picture_ops = std::mem::take(&mut self.pending_picture_ops);
        let width = usize::from(self.spatial_curr.term_cols).max(1);
        let rotation = if !spatial_changed
            && !force_kf
            && !geometry
            && range.is_none_or(|(a, b)| b > a && (b - 1) / width >= a / width + 3)
        {
            detect_spatial_rotate(
                &mut self.spatial_kf.grid,
                &self.spatial_curr.grid,
                spatial_delta.len(),
            )
        } else {
            None
        };
        let mouse_mode_changed = self.mouse_mode != self.last_mouse_mode;

        if !self.pending_resize_barrier
            && !self.pending_alt_barrier
            && picture_ops.is_empty()
            && subbeats.is_empty()
            && ops.is_empty()
            && !spatial_changed
            && (force_kf || spatial_delta.is_empty())
            && !cursor_changed
            && mouse_events.is_empty()
            && !mouse_mode_changed
            && (self.committed_any
                || self.spatial_curr.h_spatial == 0
                || self.spatial_curr.grid.data.iter().all(|c| *c == [0; 6]))
        {
            self.changed_cells = None;
            return None;
        }

        let mut rec_flags = 0u8;
        if self.pending_resize_barrier {
            rec_flags |= flags::IS_RESIZE_BARRIER;
        }
        if self.pending_alt_barrier {
            rec_flags |= flags::IS_ALT_BARRIER;
        }

        let resize_undo_off = pending_resize.as_ref().map(|e| {
            self.undo_gen = self.undo_gen.wrapping_add(1);
            self.undo.push(e)
        });
        let undo_watermark = self.undo.byte_len() + 1;
        let tail_bytes = self.current_tail_bytes();
        let mut keyframe = None;
        let mut differential = None;
        let mut glyph_adds = Vec::new();

        let step_bytes = rotation
            .as_ref()
            .map_or(spatial_delta.len(), |&(top, bot, k, ref d)| {
                super::rotation::cost(top, bot, k, d.len())
            });
        let sub_bytes: usize = subbeats.iter().map(|s| s.payload.len()).sum();
        let next_stream = self
            .stream_bytes
            .saturating_add(step_bytes)
            .saturating_add(sub_bytes);
        if let Some((lo, hi)) = range {
            self.diff_bounds = Some(
                self.diff_bounds
                    .map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))),
            );
        } else if !spatial_delta.is_empty() || spatial_changed {
            self.diff_bounds = Some((0, self.spatial_curr.grid.cells()));
        }
        let hold = !geometry && !spatial_changed && spatial_delta.is_empty();
        let cascade = self.evaluate_cascade(
            force_kf,
            geometry,
            hold,
            spatial_changed,
            step_bytes,
            sub_bytes,
            next_stream,
            diff_cells,
            rotation.is_some(),
        );
        let promote = cascade.promote;
        let emit_direct_anchor = cascade.emit_direct_anchor;
        let direct = cascade.direct;
        let mut wire_additions = None;
        let mut repacked_for_wire = false;
        let adds = self.glyphs.take_additions();

        if promote {
            rec_flags |= flags::KEYFRAME;
            if live && !force_kf && !geometry && !spatial_changed {
                wire_additions = Some(adds);
            }
            let has_pic_subs = picture_ops
                .iter()
                .any(|o| matches!(o, BeatOp::SubBeat(g) if !g.is_empty()));
            let has_non_ascii_subs =
                (!subbeats.is_empty() || has_pic_subs) && !self.glyphs.is_empty();
            let pre_glyphs = has_non_ascii_subs.then(|| self.glyphs.clone());
            let pre_curr_grid =
                (!subbeats.is_empty() && has_non_ascii_subs).then(|| self.spatial_curr.grid.clone());
            repacked_for_wire = self.glyphs.repack_from_grid(&mut self.spatial_curr.grid);
            let mut sub_newcomers = Vec::new();
            if let Some(old_gl) = pre_glyphs {
                if repacked_for_wire {
                    if has_pic_subs {
                        let (mut cur_w, mut cur_h) = match &pending_resize {
                            Some(super::undo::UndoEntry::SpatialResize {
                                old_w,
                                old_h_spatial,
                                ..
                            }) => (*old_w, *old_h_spatial),
                            _ => (self.spatial_curr.term_cols, self.spatial_curr.h_spatial),
                        };
                        for op in &mut picture_ops {
                            match op {
                                BeatOp::SpatialResize {
                                    new_w,
                                    new_h_spatial,
                                    ..
                                } => {
                                    cur_w = *new_w;
                                    cur_h = *new_h_spatial;
                                }
                                BeatOp::SubBeat(group) => {
                                    self.remap_subbeat_group(
                                        super::layers::Screen::new(cur_h, cur_w),
                                        &old_gl,
                                        group,
                                        &mut sub_newcomers,
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Some(end_grid) = pre_curr_grid {
                        self.remap_subbeat_group(
                            end_grid,
                            &old_gl,
                            &mut subbeats,
                            &mut sub_newcomers,
                        );
                    }
                }
            }
            let s = &self.spatial_curr;
            let snap = encode_combined_keyframe(&s.grid, &self.glyphs);
            self.base_bytes = 16 + snap.len();
            keyframe = Some(KeyframeHeader {
                logical_line_head: cur_len,
                logical_tail_bytes: tail_bytes,
                undo_arena_offset: undo_watermark,
                active_thalt: self.active_thalt,
                term_rows: s.term_rows,
                term_cols: s.term_cols,
                spatial_h: s.h_spatial,
                spatial_flags: s.flags,
                mouse_mode: self.mouse_mode,
                spatial_snapshot: snap,
            });
            self.spatial_kf.copy_from(s);
            self.kf_meta = (s.term_cols, s.h_spatial, s.flags);
            if !sub_newcomers.is_empty() {
                let base_id = super::glyphs::GLYPH_FIRST_NON_ASCII + self.glyphs.kf_base_len() as u32;
                glyph_adds = sub_newcomers
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (base_id + i as u32, t.clone()))
                    .collect();
            }
            self.kf_newcomers.push(sub_newcomers);
            self.stream_bytes = 0;
            self.steps_since_anchor = 0;
            self.last_direct_len = 0;
            self.cells_since_direct = 0;
            self.last_rotate_kf = None;
            self.diff_bounds = None;
        } else {
            let s = &self.spatial_curr;
            rec_flags |= flags::DIFFERENTIAL | flags::LIVE_STEP;
            differential = Some(Differential {
                logical_line_head: cur_len,
                logical_tail_bytes: tail_bytes,
                undo_arena_offset: undo_watermark,
                spatial_w: s.term_cols,
                spatial_h: s.h_spatial,
                spatial_flags: s.flags,
                diff_from_kf: Vec::new(),
            });
            if !hold && s.h_spatial > 0 {
                self.stream_bytes = if emit_direct_anchor { 0 } else { next_stream };
                self.steps_since_anchor = if emit_direct_anchor {
                    1
                } else {
                    self.steps_since_anchor.saturating_add(1)
                };
            }
            if !cascade.prev_synced && !unchanged {
                self.sync_prev_grid(range);
            }
            if !adds.is_empty() {
                if let Some(last_kf_list) = self.kf_newcomers.last_mut() {
                    for (_, text) in &adds {
                        last_kf_list.push(text.clone());
                    }
                }
                glyph_adds = adds;
            }
        }

        let is_kf = keyframe.is_some();
        if block_idx != self.cur_block.block_index {
            self.rotate_block(block_idx);
        }
        if let Some(undo_off) = resize_undo_off {
            for mut op in picture_ops.drain(..) {
                if let BeatOp::SpatialResize {
                    prev_spatial_undo_off,
                    ..
                } = &mut op
                {
                    *prev_spatial_undo_off = undo_off;
                }
                ops.push(op);
            }
            ops.push(BeatOp::SpatialResize {
                new_w: self.spatial_curr.term_cols,
                new_h_spatial: self.spatial_curr.h_spatial,
                new_term_rows: self.spatial_curr.term_rows,
                flags: self.spatial_curr.flags,
                prev_spatial_undo_off: undo_off,
                kf_planes: if is_kf { Vec::new() } else { spatial_delta },
            });
        } else if !spatial_delta.is_empty()
            && (!is_kf || wire_additions.is_some() || rotation.is_some())
        {
            if let Some((top, bot, k, xor_payload)) = rotation {
                ops.push(BeatOp::SpatialRotate {
                    top,
                    bot,
                    k,
                    xor_payload,
                });
            } else {
                ops.push(BeatOp::SpatialXor(spatial_delta));
            }
        }
        ops.extend(picture_ops);
        if !subbeats.is_empty() {
            ops.push(BeatOp::SubBeat(subbeats));
        }
        super::subbeat::resolve_times_with_dims(
            &mut ops,
            self.spatial_curr.term_cols,
            self.spatial_curr.h_spatial,
        );
        if !mouse_events.is_empty() {
            ops.push(BeatOp::Mouse(mouse_events));
        }

        let mut rec = BeatRecord {
            beat_in_block,
            cursor: self.spatial_curr.cursor,
            flags: rec_flags,
            mouse_mode: (!is_kf && self.mouse_mode != 0).then_some(self.mouse_mode),
            keyframe,
            differential,
            glyphs: None,
            glyph_adds,
            ops,
        };

        let mut archived = rec.archived_copy();
        if emit_direct_anchor && !is_kf {
            archived.flags &= !flags::LIVE_STEP;
            archived
                .ops
                .retain(|op| !matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }));
            if let Some(d) = archived.differential.as_mut() {
                d.diff_from_kf = direct;
            }
        }
        if !is_kf && hold && self.spatial_curr.h_spatial > 0 {
            archived.flags |= flags::LIVE_STEP;
            if let Some(prior) = self.last_spatial {
                self.held.insert(
                    (self.blocks.len(), self.cur_block.records.len()),
                    prior,
                );
            }
        } else {
            self.last_spatial = Some((self.blocks.len(), self.cur_block.records.len()));
        }
        if is_kf {
            self.full_locations
                .push((beat, self.blocks.len(), self.cur_block.records.len()));
        }
        self.cur_block.push(archived);
        if let Some(adds) = wire_additions {
            rec.live_transition(adds, repacked_for_wire);
        }
        self.committed_logical_len = cur_len;
        self.committed_tail_bytes = tail_bytes;
        self.committed_tail_hard_nl = self.logical.lines.last().is_none_or(|l| l.hard_newline);
        self.committed_glyph_len = self.glyphs.len();
        self.changed_cells = None;
        self.pending_resize_barrier = false;
        self.pending_alt_barrier = false;
        self.last_mouse_mode = self.mouse_mode;
        self.committed_any = true;
        self.beat = beat;
        Some(rec)
    }
}
