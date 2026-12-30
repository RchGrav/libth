//! Reconstruct Pinot chunks into `(beat, row)` keystroke bitmaps without keeping
//! any permanent duplicate text archive.
#[path = "chunk_eval_seed.rs"]
mod seed;

use crate::ffi_rec::metrics;
use crate::pinot::{
    block::{flags, BeatOp},
    chunks::{window::Base, Chunk},
    glyphs::GlyphTable,
    layers::{spatial_flags, Screen},
    rle, rotation, BEAT_NS,
};
use crate::search::{
    row_bitmap::{
        cell_sig, extract_spatial_row_folded, fast_contains, row_matches_folded, ChunkRowBitmap,
        RowShiftRegister, SubBeatRef,
    },
    scan::{Hit, Scope},
};
use crate::{Error, Result};
use seed::{max_chunk_rows, record_head, seed_anchor_spatial};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn eval_decoded_chunk_bitmap(
    chunk: &Chunk,
    anchor: Option<&Chunk>,
    s: Scope,
    needle: &[u8],
    prev: Option<&ChunkRowBitmap>,
    cancel: &AtomicBool,
) -> Result<ChunkRowBitmap> {
    if chunk.frames.is_empty() || prev.is_some_and(ChunkRowBitmap::is_empty) {
        return Ok(ChunkRowBitmap::default());
    }
    let origin = chunk.h.session;
    let base_beat = chunk.frames[0].beat;
    let last_beat = chunk.frames.last().unwrap().beat;
    let num_beats = ((last_beat - base_beat) + 1).min(65_535) as u32;
    let max_rows = max_chunk_rows(chunk);

    let mut out = ChunkRowBitmap::new(origin, base_beat, num_beats, max_rows);
    let mut glyphs = GlyphTable::new();
    let mut base_grid = Screen::new(0, chunk.h.cols);
    let mut curr_grid = Screen::new(0, chunk.h.cols);
    let (mut term_rows, mut sp_flags) = if !chunk.frames[0].record.is_keyframe() {
        if let Some(anc) = anchor {
            seed_anchor_spatial(anc, base_beat, &mut glyphs, &mut base_grid, &mut curr_grid)?
        } else {
            (chunk.h.rows.max(1), 0)
        }
    } else {
        (chunk.h.rows.max(1), 0)
    };
    if !chunk.frames[0].record.is_keyframe() && !chunk.prior_newcomers.is_empty() {
        glyphs.append_newcomers(&chunk.prior_newcomers);
    }

    let base_lines = if chunk.h.index == 0 {
        0
    } else {
        Base::before(&chunk.frames[0]).map_or(0, |b| b.lines)
    };
    let mut cur_head = base_lines;
    let mut vis_primary: VecDeque<(u64, String)> = VecDeque::with_capacity(usize::from(max_rows));
    let mut primary_bits = RowShiftRegister::default();
    let mut spatial_bits = RowShiftRegister::default();
    let mut prev_spatial_gids: Vec<u32> = Vec::new();
    let mut raw_buf = String::with_capacity(256);
    let mut fold_buf = Vec::with_capacity(256);
    let mut prev_h_log = term_rows.saturating_sub(curr_grid.rows);

    for (fi, f) in chunk.frames.iter().enumerate() {
        if (fi & 63) == 0 && cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let time = origin.saturating_add(f.beat.saturating_mul(BEAT_NS));
        if time > s.end {
            break;
        }
        let in_scope = time >= s.start;
        let lb = (f.beat - base_beat) as u32;
        let next_lb = chunk
            .frames
            .get(fi + 1)
            .filter(|nf| origin.saturating_add(nf.beat.saturating_mul(BEAT_NS)) <= s.end)
            .map_or(lb + 1, |nf| ((nf.beat - base_beat) as u32).max(lb + 1));

        let rec = &f.record;
        let (rec_head, rec_tail_bytes, _, _) = record_head(rec);
        let mut dict_changed = false;
        let mut spatial_touched = false;

        if rec.is_keyframe() {
            dict_changed = true;
            spatial_touched = true;
            let kf = rec.keyframe.as_ref().ok_or(Error::Corrupt)?;
            term_rows = kf.term_rows.max(1);
            sp_flags = kf.spatial_flags;
            base_grid = Screen::new(kf.spatial_h, kf.term_cols);
            if let Some(snap) = &rec.glyphs {
                glyphs.restore_snapshot(snap);
                rle::read_full(&mut base_grid, &kf.spatial_snapshot)?;
            } else {
                glyphs.clear_for_keyframe();
                rle::read_full_with_glyphs(&mut base_grid, &kf.spatial_snapshot, &mut glyphs)?;
                if fi == 0 && !chunk.prior_newcomers.is_empty() {
                    glyphs.append_newcomers(&chunk.prior_newcomers);
                }
                for (id, t) in &rec.glyph_adds {
                    glyphs.apply_additions(*id, std::slice::from_ref(t));
                }
            }
            glyphs.kf_major = kf.kf_major;
            glyphs.kf_minor = kf.kf_minor;
            glyphs.epoch = kf.kf_major;
            curr_grid = base_grid.clone();
        } else {
            if let Some(snap) = &rec.glyphs {
                glyphs.restore_snapshot(snap);
                dict_changed = true;
            } else if !rec.glyph_adds.is_empty() {
                for (id, t) in &rec.glyph_adds {
                    glyphs.apply_additions(*id, std::slice::from_ref(t));
                }
                dict_changed = true;
            }
            let direct = (rec.flags & flags::LIVE_STEP) == 0
                && rec
                    .differential
                    .as_ref()
                    .is_some_and(|d| d.base_kf_major == glyphs.kf_major && glyphs.kf_minor == 0);
            for op in &rec.ops {
                match op {
                    BeatOp::SpatialResize {
                        new_w,
                        new_h_spatial,
                        new_term_rows,
                        flags: fl,
                        kf_planes,
                        ..
                    } => {
                        spatial_touched = true;
                        if *new_term_rows > 0 {
                            term_rows = *new_term_rows;
                        }
                        sp_flags = *fl;
                        curr_grid = Screen::new(*new_h_spatial, *new_w);
                        spatial_bits.truncate(*new_h_spatial);
                        prev_spatial_gids.clear();
                        if !kf_planes.is_empty() && !direct {
                            rle::apply_spatial_xor(&mut curr_grid, kf_planes)?;
                        }
                    }
                    BeatOp::SpatialXor(p) if !direct && curr_grid.rows > 0 && curr_grid.cols > 0 => {
                        spatial_touched = true;
                        rle::apply_spatial_xor(&mut curr_grid, p)?;
                    }
                    BeatOp::SpatialRotate {
                        top,
                        bot,
                        k,
                        xor_payload,
                    } if !direct && curr_grid.rows > 0 && curr_grid.cols > 0 => {
                        spatial_touched = true;
                        spatial_bits.rotate_region(*top, *bot, *k);
                        let cols = usize::from(curr_grid.cols);
                        if prev_spatial_gids.len() == curr_grid.cells() && *top < *bot {
                            let span = usize::from(*bot - *top + 1);
                            let shift = k.rem_euclid(span as i16) as usize;
                            if shift > 0 {
                                let lo = usize::from(*top) * cols;
                                let hi = (usize::from(*bot) + 1) * cols;
                                prev_spatial_gids[lo..hi].rotate_left(shift * cols);
                            }
                        }
                        curr_grid.rotate_rows(*top, *bot, i32::from(*k));
                        if !xor_payload.is_empty() {
                            rle::apply_spatial_xor(&mut curr_grid, xor_payload)?;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(d) = &rec.differential {
                if sp_flags != d.spatial_flags {
                    spatial_touched = true;
                }
                sp_flags = d.spatial_flags;
                if direct {
                    spatial_touched = true;
                    if d.spatial_h == 0 {
                        curr_grid = Screen::new(0, d.spatial_w);
                        spatial_bits.clear();
                        prev_spatial_gids.clear();
                    } else if base_grid.rows == d.spatial_h && base_grid.cols == d.spatial_w {
                        curr_grid.copy_from(&base_grid);
                        rotation::apply(&mut curr_grid, &d.diff_from_kf, false)?;
                    }
                }
            }
        }

        let alt = (sp_flags & spatial_flags::ALT_SCREEN) != 0;
        let h_log = if alt {
            0
        } else {
            term_rows.saturating_sub(curr_grid.rows)
        };
        if h_log < prev_h_log {
            let drop_n = usize::from(prev_h_log - h_log);
            primary_bits.shift_up(prev_h_log, drop_n);
            primary_bits.truncate(h_log);
            for _ in 0..drop_n.min(vis_primary.len()) {
                vis_primary.pop_front();
            }
        }
        prev_h_log = h_log;

        let hit_base = Hit {
            at: time.max(s.start),
            time,
            op: 0,
            ..Default::default()
        };
        let mut emitted = false;

        for op in &rec.ops {
            match op {
                BeatOp::LogicalAppend(lines) => {
                    let bytes: usize = lines.iter().map(|l| l.text.len()).sum();
                    metrics::copied(bytes);
                    metrics::allocated(bytes);
                    let total_new = lines.len();
                    for (li, line) in lines.iter().enumerate() {
                        let abs_id = cur_head;
                        cur_head += 1;
                        let is_last = abs_id + 1 == rec_head && li + 1 == total_new;
                        let text_ref: std::borrow::Cow<'_, str> = if is_last {
                            let cap = (rec_tail_bytes as usize).min(line.text.len());
                            std::borrow::Cow::Borrowed(&line.text[..cap])
                        } else {
                            line.canonical_text()
                        };
                        let rem_after = total_new - 1 - li;
                        if h_log == 0 || rem_after >= usize::from(h_log) {
                            if in_scope && !line.truncated {
                                let cand_ok = prev.is_none_or(|p| {
                                    p.subbeat_refs.iter().any(|sr| {
                                        sr.local_beat == lb as u16 && sr.hit.line == abs_id + 1
                                    })
                                });
                                if cand_ok
                                    && row_matches_folded(text_ref.as_ref(), needle, &mut fold_buf)
                                {
                                    let rh = Hit {
                                        line: abs_id + 1,
                                        ..hit_base
                                    };
                                    out.subbeat_refs.push(SubBeatRef {
                                        hit: rh,
                                        local_beat: lb as u16,
                                        row: 0,
                                    });
                                    if !emitted {
                                        out.episodes.push(rh);
                                        emitted = true;
                                    }
                                }
                            }
                            continue;
                        }
                        let cur_vis = vis_primary.len() as u16;
                        let dst = if cur_vis < h_log {
                            vis_primary.push_back((abs_id, text_ref.into_owned()));
                            cur_vis
                        } else {
                            primary_bits.shift_up(h_log, 1);
                            vis_primary.pop_front();
                            vis_primary.push_back((abs_id, text_ref.into_owned()));
                            h_log - 1
                        };
                        let final_r = dst.saturating_sub(rem_after as u16);
                        let cand_ok = !in_scope || prev.is_none_or(|p| p.get(lb, final_r));
                        let matched = !line.truncated
                            && cand_ok
                            && row_matches_folded(
                                &vis_primary.back().unwrap().1,
                                needle,
                                &mut fold_buf,
                            );
                        primary_bits.set(dst, matched);
                        if in_scope && matched && !emitted {
                            out.episodes.push(Hit {
                                line: abs_id + 1,
                                ..hit_base
                            });
                            emitted = true;
                        }
                    }
                }
                BeatOp::LogicalExtend { utf8, .. } => {
                    let dst = vis_primary.len().saturating_sub(1) as u16;
                    if let Some((abs_id, last_text)) = vis_primary.back_mut() {
                        let line_id = *abs_id;
                        last_text.push_str(utf8);
                        let cand_ok = !in_scope || prev.is_none_or(|p| p.get(lb, dst));
                        let matched =
                            cand_ok && row_matches_folded(last_text, needle, &mut fold_buf);
                        let was = primary_bits.get(dst);
                        primary_bits.set(dst, matched);
                        if in_scope && matched && !was && !emitted {
                            out.episodes.push(Hit {
                                line: line_id + 1,
                                ..hit_base
                            });
                            emitted = true;
                        }
                    }
                }
                BeatOp::LogicalPatch {
                    target_line_id,
                    line,
                    ..
                } => {
                    let tid = *target_line_id;
                    if let Some(pos) = vis_primary.iter().position(|(id, _)| *id == tid) {
                        vis_primary[pos].1 = line.canonical_text().into_owned();
                        let r = pos as u16;
                        let cand_ok = !in_scope || prev.is_none_or(|p| p.get(lb, r));
                        let matched = !line.truncated
                            && cand_ok
                            && row_matches_folded(&vis_primary[pos].1, needle, &mut fold_buf);
                        let was = primary_bits.get(r);
                        primary_bits.set(r, matched);
                        if in_scope && matched && !was && !emitted {
                            out.episodes.push(Hit {
                                line: tid + 1,
                                ..hit_base
                            });
                            emitted = true;
                        }
                    } else if in_scope && !line.truncated {
                        let cand_ok = prev.is_none_or(|p| {
                            p.subbeat_refs
                                .iter()
                                .any(|sr| sr.local_beat == lb as u16 && sr.hit.line == tid + 1)
                        });
                        if cand_ok
                            && row_matches_folded(
                                line.canonical_text().as_ref(),
                                needle,
                                &mut fold_buf,
                            )
                        {
                            let rh = Hit {
                                line: tid + 1,
                                ..hit_base
                            };
                            out.subbeat_refs.push(SubBeatRef {
                                hit: rh,
                                local_beat: lb as u16,
                                row: 0,
                            });
                            if !emitted {
                                out.episodes.push(rh);
                                emitted = true;
                            }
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
                    let tid = *target_line_id;
                    if let Some(pos) = vis_primary.iter().position(|(id, _)| *id == tid) {
                        let p = (*prefix as usize).min(vis_primary[pos].1.len());
                        let e = (p + old_bytes.len()).min(vis_primary[pos].1.len());
                        if vis_primary[pos].1.is_char_boundary(p)
                            && vis_primary[pos].1.is_char_boundary(e)
                        {
                            vis_primary[pos].1.replace_range(p..e, new_bytes);
                        }
                        let r = pos as u16;
                        let cand_ok = !in_scope || prev.is_none_or(|p| p.get(lb, r));
                        let matched =
                            cand_ok && row_matches_folded(&vis_primary[pos].1, needle, &mut fold_buf);
                        let was = primary_bits.get(r);
                        primary_bits.set(r, matched);
                        if in_scope && matched && !was && !emitted {
                            out.episodes.push(Hit {
                                line: tid + 1,
                                ..hit_base
                            });
                            emitted = true;
                        }
                    }
                }
                BeatOp::LogicalTruncate { new_count, .. } => {
                    let nc = *new_count;
                    while vis_primary.back().is_some_and(|(id, _)| *id >= nc) {
                        let r = (vis_primary.len() - 1) as u16;
                        primary_bits.set(r, false);
                        vis_primary.pop_back();
                    }
                    cur_head = cur_head.min(nc);
                }
                BeatOp::LogicalReflow { op, .. } => {
                    cur_head = cur_head
                        .saturating_sub(u64::from(op.old_lines))
                        .saturating_add(u64::from(op.new_lines));
                }
                BeatOp::ThaltSwitch { .. } => {
                    vis_primary.clear();
                    primary_bits.clear();
                    cur_head = rec_head;
                }
                _ => {}
            }
        }
        cur_head = rec_head;

        if spatial_touched || dict_changed {
            let cols = usize::from(curr_grid.cols);
            let rows = curr_grid.rows;
            let total_cells = usize::from(rows) * cols;
            let full_resync = prev_spatial_gids.len() != total_cells || dict_changed;
            if prev_spatial_gids.len() != total_cells {
                prev_spatial_gids.resize(total_cells, u32::MAX - 1);
            }
            for r in 0..rows {
                let rs = usize::from(r) * cols;
                let gs = &curr_grid.data[rs..rs + cols];
                let ps = &mut prev_spatial_gids[rs..rs + cols];
                if !full_resync && gs.iter().zip(ps.iter()).all(|(c, &p)| cell_sig(c) == p) {
                    continue;
                }
                for (c, slot) in gs.iter().zip(ps.iter_mut()) {
                    *slot = cell_sig(c);
                }
                let sr = h_log + r;
                if in_scope && prev.is_some_and(|p| !p.get(lb, sr)) {
                    spatial_bits.set(r, false);
                    continue;
                }
                extract_spatial_row_folded(&curr_grid, &glyphs, r, &mut raw_buf, &mut fold_buf);
                let matched = if needle.is_empty() {
                    !fold_buf.is_empty()
                } else {
                    fast_contains(&fold_buf, needle)
                };
                let was = spatial_bits.get(r);
                spatial_bits.set(r, matched);
                if in_scope && matched && !was && !emitted {
                    out.episodes.push(Hit {
                        line: if alt { 0 } else { rec_head },
                        ..hit_base
                    });
                    emitted = true;
                }
            }
            spatial_bits.truncate(rows);
        }

        if in_scope {
            let vis_count = (vis_primary.len() as u16).min(h_log);
            let has_match = out.write_beat_span(
                lb,
                next_lb,
                vis_count,
                &primary_bits,
                curr_grid.rows,
                &spatial_bits,
            );
            if has_match || emitted {
                out.mark_active_frame(lb);
            }
        }
    }

    Ok(out)
}
