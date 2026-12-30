//! Direct `O(changed_rows)` single-chunk frame reconstructor for search.
//! Avoids `UndoArena` decoding, `LogicalReflow` stream replay, and `O(N²)`
//! cross-chunk dependency fallbacks while reconstructing exact spatial XORs.
use crate::ffi_rec::metrics;
use crate::pinot::{
    block::{flags, BeatOp, BeatRecord},
    chunks::{window::Base, Chunk},
    glyphs::GlyphTable,
    layers::{spatial_flags, Screen},
    rle, rotation, BEAT_NS,
};
use crate::search::{
    pinot::pinot_spatial::{beat_touches_spatial, SpatialTracker},
    scan::{Hit, Scope, Sink},
    SlidingDedup,
};
use crate::{Error, Result};
use std::sync::atomic::{AtomicBool, Ordering};

fn record_head(rec: &BeatRecord) -> (u64, u32, u16, u8) {
    if let Some(k) = &rec.keyframe {
        (
            k.logical_line_head,
            k.logical_tail_bytes,
            k.spatial_h,
            k.spatial_flags,
        )
    } else if let Some(d) = &rec.differential {
        (
            d.logical_line_head,
            d.logical_tail_bytes,
            d.spatial_h,
            d.spatial_flags,
        )
    } else {
        (0, 0, 0, 0)
    }
}

fn load_kf_into(
    rec: &BeatRecord,
    prior_newcomers: &[String],
    base_grid: &mut Screen,
    curr_grid: &mut Screen,
    glyphs: &mut GlyphTable,
) -> Result<(u16, u8)> {
    let kf = rec.keyframe.as_ref().ok_or(Error::Corrupt)?;
    *base_grid = Screen::new(kf.spatial_h, kf.term_cols);
    if let Some(snap) = &rec.glyphs {
        glyphs.restore_snapshot(snap);
        rle::read_full(base_grid, &kf.spatial_snapshot)?;
    } else {
        glyphs.clear_for_keyframe();
        rle::read_full_with_glyphs(base_grid, &kf.spatial_snapshot, glyphs)?;
        let mut newcomers: Vec<String> = rec.glyph_adds.iter().map(|(_, t)| t.clone()).collect();
        if newcomers.len() < prior_newcomers.len() {
            newcomers.clone_from(&prior_newcomers.to_vec());
        }
        glyphs.append_newcomers(&newcomers);
        for (id, text) in &rec.glyph_adds {
            glyphs.apply_additions(*id, std::slice::from_ref(text));
        }
    }
    glyphs.kf_major = kf.kf_major;
    glyphs.kf_minor = kf.kf_minor;
    glyphs.epoch = kf.kf_major;
    curr_grid.copy_from(base_grid);
    Ok((kf.term_rows, kf.spatial_flags))
}

#[allow(clippy::too_many_lines)]
pub(super) fn scan_decoded_chunk(
    chunk: &Chunk,
    anchor: Option<&Chunk>,
    origin: u64,
    s: Scope,
    cancel: &AtomicBool,
    sink: &mut impl Sink,
) -> Result<()> {
    let base_lines = if chunk.h.index == 0 {
        0
    } else {
        Base::before(&chunk.frames[0]).map_or(0, |b| b.lines)
    };
    let mut base_grid = Screen::new(0, chunk.h.cols);
    let mut curr_grid = Screen::new(0, chunk.h.cols);
    let mut glyphs = GlyphTable::new();
    let mut term_rows = chunk.h.rows.max(1);
    let mut sp_flags = 0u8;
    let mut has_base = false;

    if !chunk.frames[0].record.is_keyframe() {
        if let Some(kf_frame) = anchor.and_then(|a| a.frames.iter().rfind(|f| f.record.is_keyframe()))
        {
            (term_rows, sp_flags) = load_kf_into(
                &kf_frame.record,
                &chunk.prior_newcomers,
                &mut base_grid,
                &mut curr_grid,
                &mut glyphs,
            )?;
            has_base = true;
        }
    }

    let mut last_ns = s.start;
    let mut local_off: Vec<Option<u64>> = Vec::new();
    let mut tr = usize::from(term_rows);
    let mut slot_pre = u32::from(chunk.h.active_thalt);
    let mut cleared = 0usize;
    for f in &chunk.frames {
        let t = origin.saturating_add(f.beat.saturating_mul(BEAT_NS));
        if t > s.end {
            break;
        }
        if t >= s.start {
            last_ns = last_ns.max(t);
        }
        if let Some(kf) = &f.record.keyframe {
            slot_pre = kf.active_thalt;
            if kf.term_rows > 0 {
                tr = usize::from(kf.term_rows);
            }
        }
        for op in &f.record.ops {
            match op {
                BeatOp::ThaltSwitch { delta } => slot_pre ^= *delta,
                BeatOp::SpatialResize { new_term_rows, .. } if *new_term_rows > 0 => {
                    tr = usize::from(*new_term_rows);
                }
                _ => {}
            }
        }
        let (lh, _, sp_h_u16, fl) = record_head(&f.record);
        let sp_h = usize::from(sp_h_u16);
        if slot_pre == u32::from(chunk.h.active_thalt) && (fl & spatial_flags::ALT_SCREEN) == 0 {
            let rel_seen = lh.saturating_sub(base_lines) as usize;
            if local_off.len() < rel_seen {
                local_off.resize(rel_seen, None);
            }
            let min_vis = lh
                .saturating_sub(tr.saturating_sub(sp_h) as u64)
                .saturating_sub(base_lines) as usize;
            let stop = min_vis.min(local_off.len());
            while cleared < stop {
                if local_off[cleared].is_none() {
                    local_off[cleared] = Some(t.max(s.start));
                }
                cleared += 1;
            }
        }
    }

    let line_end_for = |abs_id: u64, start_at: u64| -> u64 {
        let rel = abs_id.checked_sub(base_lines).and_then(|r| usize::try_from(r).ok());
        rel.and_then(|idx| local_off.get(idx).copied().flatten())
            .filter(|&t| t > start_at)
            .map_or_else(
                || last_ns.max(start_at),
                |t| t.saturating_sub(BEAT_NS).max(start_at),
            )
    };

    let mut cur_head = base_lines;
    let mut local_lines: Vec<String> = Vec::new();
    let mut open_tail = String::new();
    let mut tracker = SpatialTracker::new();
    let mut logical_dedup = SlidingDedup::<(Hit, u64)>::new(1);

    for (fi, f) in chunk.frames.iter().enumerate() {
        if (fi & 63) == 0 && cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let time = origin.saturating_add(f.beat.saturating_mul(BEAT_NS));
        if time > s.end {
            break;
        }
        sink.checkpoint()?;
        let rec = &f.record;
        let in_scope = time >= s.start;
        let (rec_head, rec_tail_bytes, _, _) = record_head(rec);
        let spatial_touched = beat_touches_spatial(Some(rec), tracker.prev_dims, tracker.prev_alt);
        let dict_changed =
            rec.is_keyframe() || !rec.glyph_adds.is_empty() || rec.glyphs.is_some();

        if rec.is_keyframe() {
            let priors = if fi == 0 {
                chunk.prior_newcomers.as_slice()
            } else {
                &[]
            };
            let (_, fl) =
                load_kf_into(rec, priors, &mut base_grid, &mut curr_grid, &mut glyphs)?;
            sp_flags = fl;
            has_base = true;
        } else {
            if let Some(snap) = &rec.glyphs {
                glyphs.restore_snapshot(snap);
            } else {
                for (id, text) in &rec.glyph_adds {
                    glyphs.apply_additions(*id, std::slice::from_ref(text));
                }
            }
            let can_direct = (rec.flags & flags::LIVE_STEP) == 0
                && has_base
                && rec.differential.as_ref().is_some_and(|d| {
                    d.base_kf_major == glyphs.kf_major && glyphs.kf_minor == 0
                });
            for op in &rec.ops {
                match op {
                    BeatOp::SpatialResize {
                        new_w,
                        new_h_spatial,
                        flags: rfl,
                        kf_planes,
                        ..
                    } => {
                        sp_flags = *rfl;
                        curr_grid = Screen::new(*new_h_spatial, *new_w);
                        if !kf_planes.is_empty() {
                            rle::apply_spatial_xor(&mut curr_grid, kf_planes)?;
                        }
                    }
                    BeatOp::SpatialXor(payload)
                        if !can_direct && curr_grid.rows > 0 && curr_grid.cols > 0 =>
                    {
                        rle::apply_spatial_xor(&mut curr_grid, payload)?;
                    }
                    BeatOp::SpatialRotate {
                        top,
                        bot,
                        k,
                        xor_payload,
                    } if !can_direct && curr_grid.rows > 0 && curr_grid.cols > 0 => {
                        curr_grid.rotate_rows(*top, *bot, i32::from(*k));
                        if !xor_payload.is_empty() {
                            rle::apply_spatial_xor(&mut curr_grid, xor_payload)?;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(d) = &rec.differential {
                sp_flags = d.spatial_flags;
                if can_direct {
                    if d.spatial_h == 0 {
                        curr_grid = Screen::new(0, d.spatial_w);
                    } else if base_grid.rows == d.spatial_h && base_grid.cols == d.spatial_w {
                        curr_grid.copy_from(&base_grid);
                        rotation::apply(&mut curr_grid, &d.diff_from_kf, false)?;
                    }
                }
            }
        }

        let hit = Hit {
            at: time.max(s.start),
            time,
            op: 0,
            ..Default::default()
        };

        for op in &rec.ops {
            match op {
                BeatOp::LogicalAppend(lines) => {
                    for (li, line) in lines.iter().enumerate() {
                        metrics::allocated(line.text.len());
                        metrics::copied(line.text.len());
                        let abs_id = cur_head;
                        cur_head += 1;
                        local_lines.push(line.text.clone());
                        let is_last_head = abs_id + 1 == rec_head && li + 1 == lines.len();
                        let shown: std::borrow::Cow<'_, str> = if is_last_head {
                            let cap = (rec_tail_bytes as usize).min(line.text.len());
                            std::borrow::Cow::Borrowed(&line.text[..cap])
                        } else {
                            line.canonical_text()
                        };
                        open_tail.clear();
                        open_tail.push_str(shown.as_ref());
                        if in_scope && !line.truncated {
                            let row_hit = Hit {
                                line: abs_id + 1,
                                ..hit
                            };
                            let end_at = line_end_for(abs_id, hit.at);
                            logical_dedup.push(
                                (row_hit, end_at.max(row_hit.at)),
                                shown.into_owned(),
                                None,
                            );
                            for ((h, end), t) in logical_dedup.drain_settled(1) {
                                sink.add_span(h, end, false, t);
                            }
                        }
                    }
                }
                BeatOp::LogicalExtend { utf8, .. } => {
                    open_tail.push_str(utf8);
                    if let Some(last) = local_lines.last_mut() {
                        last.push_str(utf8);
                    }
                    if in_scope && cur_head > 0 {
                        let abs_id = cur_head - 1;
                        let row_hit = Hit {
                            line: abs_id + 1,
                            ..hit
                        };
                        let end_at = line_end_for(abs_id, hit.at);
                        logical_dedup.push(
                            (row_hit, end_at.max(row_hit.at)),
                            open_tail.clone(),
                            None,
                        );
                        for ((h, end), t) in logical_dedup.drain_settled(1) {
                            sink.add_span(h, end, false, t);
                        }
                    }
                }
                BeatOp::LogicalPatch {
                    target_line_id,
                    line,
                    ..
                } => {
                    if let Some(rel) = target_line_id
                        .checked_sub(base_lines)
                        .and_then(|r| usize::try_from(r).ok())
                    {
                        if let Some(slot) = local_lines.get_mut(rel) {
                            slot.clone_from(&line.text);
                        }
                    }
                    if in_scope && !line.truncated {
                        let canon = line.canonical_text();
                        let row_hit = Hit {
                            line: *target_line_id + 1,
                            ..hit
                        };
                        let end_at = line_end_for(*target_line_id, hit.at);
                        logical_dedup.push(
                            (row_hit, end_at.max(row_hit.at)),
                            canon.into_owned(),
                            None,
                        );
                        for ((h, end), t) in logical_dedup.drain_settled(1) {
                            sink.add_span(h, end, false, t);
                        }
                    }
                }
                BeatOp::LogicalSplice {
                    target_line_id,
                    prefix,
                    old_bytes,
                    new_bytes,
                    ..
                } => {
                    let mut emitted: Option<String> = None;
                    if let Some(rel) = target_line_id
                        .checked_sub(base_lines)
                        .and_then(|r| usize::try_from(r).ok())
                    {
                        if let Some(slot) = local_lines.get_mut(rel) {
                            let s0 = (*prefix as usize).min(slot.len());
                            let e0 = s0.saturating_add(old_bytes.len()).min(slot.len());
                            if slot.is_char_boundary(s0) && slot.is_char_boundary(e0) {
                                slot.replace_range(s0..e0, new_bytes);
                                emitted = Some(slot.clone());
                            }
                        }
                    }
                    let text = emitted.unwrap_or_else(|| new_bytes.clone());
                    if in_scope && !text.is_empty() {
                        let row_hit = Hit {
                            line: *target_line_id + 1,
                            ..hit
                        };
                        let end_at = line_end_for(*target_line_id, hit.at);
                        logical_dedup.push((row_hit, end_at.max(row_hit.at)), text, None);
                        for ((h, end), t) in logical_dedup.drain_settled(1) {
                            sink.add_span(h, end, false, t);
                        }
                    }
                }
                BeatOp::LogicalReflow { op, .. } => {
                    cur_head = cur_head
                        .saturating_add(u64::from(op.new_lines))
                        .saturating_sub(u64::from(op.old_lines));
                }
                _ => {}
            }
        }
        cur_head = rec_head;

        if in_scope {
            let alt = (sp_flags & spatial_flags::ALT_SCREEN) != 0;
            sink.active_beat(hit.at, alt);
            tracker.scan_beat(
                false,
                spatial_touched,
                dict_changed,
                false,
                &curr_grid,
                &glyphs,
                alt,
                rec_head as usize,
                0,
                hit,
                &mut logical_dedup,
                sink,
            );
        }
    }

    tracker.flush(logical_dedup, sink);
    Ok(())
}
