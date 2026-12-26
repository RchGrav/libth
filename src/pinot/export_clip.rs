//! Range slicing helper for HTML exports (`export_chapter`).
//!
//! Produces a self-contained clipped `PinotArchive` containing only beats
//! `[b0, b1)` (shifted to `0..(b1 - b0)`), trimmed `LOGICAL_ARENA` / `alts`,
//! and trimmed `UNDO_ARENA` so exported clip `.html` files exclude dropped spans.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::pinot::archive::PinotArchive;
use crate::pinot::block::{flags, BeatRecord, KeyframeHeader, PinotBlock};
use crate::pinot::logical::LogicalArena;
use crate::pinot::player::PinotPlayer;
use crate::pinot::undo::UndoArena;
use crate::pinot::{rle, Codec, BEAT_HZ, BLOCK_BEATS};
use crate::Result;

/// Return a borrowed or sliced `PinotArchive` for `range_s` along with the
/// clamped/shifted `(from_s, to_s)` relative to the returned archive's start.
pub(super) fn clip_archive(
    archive: &PinotArchive,
    range_s: Option<(f64, f64)>,
) -> Result<(Cow<'_, PinotArchive>, f64, f64)> {
    let dur_s = archive.total_beats as f64 / f64::from(BEAT_HZ);
    let Some((raw_a, raw_b)) = range_s else {
        return Ok((Cow::Borrowed(archive), 0.0, dur_s));
    };
    let from_s = raw_a.clamp(0.0, dur_s);
    let to_s = raw_b.clamp(from_s, dur_s);
    if archive.total_beats == 0 || archive.blocks.is_empty() {
        return Ok((Cow::Borrowed(archive), from_s, to_s));
    }
    let b0 = ((from_s * f64::from(BEAT_HZ)).floor() as u64)
        .min(archive.total_beats.saturating_sub(1));
    let b1 = ((to_s * f64::from(BEAT_HZ)).ceil() as u64)
        .clamp(b0 + 1, archive.total_beats);
    if b0 == 0 && b1 >= archive.total_beats {
        return Ok((Cow::Borrowed(archive), from_s, to_s));
    }

    let mut u0 = 1u64;
    let mut u1 = 1u64;
    let mut kf_major0 = 1u32;
    let mut orig_kf_ord = 0usize;
    let mut kf_ord_by_beat = BTreeMap::<u64, usize>::new();
    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for rec in &blk.records {
            let abs_b = base + u64::from(rec.beat_in_block);
            let is_full_kf = rec.is_keyframe() && !rec.is_spare_keyframe();
            if is_full_kf {
                kf_ord_by_beat.insert(abs_b, orig_kf_ord);
                orig_kf_ord += 1;
            }
            let rec_u = rec
                .differential
                .as_ref()
                .map(|d| d.undo_arena_offset)
                .or_else(|| rec.keyframe.as_ref().map(|k| k.undo_arena_offset))
                .unwrap_or(1);
            if abs_b <= b0 {
                u0 = rec_u;
                if is_full_kf {
                    if let Some(k) = &rec.keyframe {
                        kf_major0 = k.kf_major;
                    }
                }
            }
            if abs_b < b1 {
                u1 = u1.max(rec_u);
            }
        }
    }
    u1 = u1.max(u0);

    let mut p = PinotPlayer::from_archive(archive.clone());
    p.seek_beat(b0)?;

    let mut out_blocks = BTreeMap::<u32, PinotBlock>::new();
    let mut clipped_newcomers = Vec::<Vec<String>>::new();
    let mut synth_newcomers = Vec::<String>::new();
    let mut saw_orig_full_kf = false;
    let mut max_head_by_slot = BTreeMap::<u32, usize>::new();
    let mut push_record = |rel_b: u64, mut rec: BeatRecord, w: u16, h_sp: u16, lhead: u64| {
        let bidx = (rel_b / u64::from(BLOCK_BEATS)) as u32;
        rec.beat_in_block = (rel_b % u64::from(BLOCK_BEATS)) as u16;
        let blk = out_blocks.entry(bidx).or_insert_with(|| PinotBlock::new(bidx, w, h_sp, lhead));
        blk.push(rec);
    };
    let track_head = |slot: u32, h: u64, map: &mut BTreeMap<u32, usize>| {
        let e = map.entry(slot).or_insert(0);
        *e = (*e).max(h as usize);
    };

    let (init_rows, init_cols);
    if b0 > 0 {
        init_rows = p.spatial.term_rows.max(1);
        init_cols = p.spatial.term_cols.max(1);
        let kf_flags = flags::KEYFRAME
            | flags::HAS_GLYPHS
            | if p.mouse_mode != 0 { flags::HAS_MOUSE_MODE } else { 0 };
        let synth = BeatRecord {
            beat_in_block: 0,
            cursor: p.spatial.cursor,
            flags: kf_flags,
            mouse_mode: (p.mouse_mode != 0).then_some(p.mouse_mode),
            keyframe: Some(KeyframeHeader {
                kf_major: kf_major0,
                kf_minor: 0,
                logical_line_head: p.logical_head,
                logical_tail_bytes: p.logical_tail_bytes,
                undo_arena_offset: u0,
                active_thalt: p.active_thalt,
                term_rows: p.spatial.term_rows,
                term_cols: p.spatial.term_cols,
                spatial_h: p.spatial.h_spatial,
                spatial_flags: p.spatial.flags,
                mouse_mode: p.mouse_mode,
                spatial_snapshot: rle::encode_spatial_keyframe(&p.spatial.grid),
            }),
            differential: None,
            glyphs: Some(p.glyphs.snapshot()),
            glyph_adds: Vec::new(),
            ops: Vec::new(),
        };
        track_head(p.active_thalt, p.logical_head, &mut max_head_by_slot);
        let (pw, ph) = (p.spatial.term_cols, p.spatial.h_spatial);
        push_record(0, synth, pw, ph, p.logical_head);
    } else {
        init_rows = archive.initial_rows;
        init_cols = archive.initial_cols;
        saw_orig_full_kf = true;
    }

    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for rec in &blk.records {
            let abs_b = base + u64::from(rec.beat_in_block);
            if b0 > 0 && abs_b <= b0 {
                continue;
            }
            if abs_b >= b1 {
                break;
            }
            if abs_b > b0 {
                p.apply_forward(rec)?;
            }
            let mut r = rec.clone();
            let is_full_kf = r.is_keyframe() && !r.is_spare_keyframe();
            if is_full_kf {
                if !saw_orig_full_kf && b0 > 0 {
                    clipped_newcomers.push(std::mem::take(&mut synth_newcomers));
                }
                saw_orig_full_kf = true;
                if let Some(&ord) = kf_ord_by_beat.get(&abs_b) {
                    clipped_newcomers.push(
                        archive.kf_newcomers.get(ord).cloned().unwrap_or_default(),
                    );
                } else {
                    clipped_newcomers.push(Vec::new());
                }
            } else if !saw_orig_full_kf && b0 > 0 {
                for (_, text) in &r.glyph_adds {
                    synth_newcomers.push(text.clone());
                }
                if let Some(d) = r.differential.as_mut() {
                    if d.spatial_h > 0 && (r.flags & flags::LIVE_STEP) == 0 {
                        d.diff_from_kf.clear();
                        r.flags |= flags::LIVE_STEP;
                    }
                }
            }
            track_head(p.active_thalt, p.logical_head, &mut max_head_by_slot);
            push_record(abs_b - b0, r, p.spatial.term_cols, p.spatial.h_spatial, p.logical_head);
        }
    }
    if b0 > 0 && !saw_orig_full_kf {
        clipped_newcomers.push(synth_newcomers);
    }

    let build_arena = |slot: u32, orig: &LogicalArena| -> LogicalArena {
        let max_seen = max_head_by_slot.get(&slot).copied().unwrap_or(0);
        let head = if slot == p.active_thalt {
            p.logical_head as usize
        } else {
            p.thalt_heads
                .get(&slot)
                .map(|&(h, _)| h as usize)
                .unwrap_or(orig.lines.len())
        };
        let len = head.max(max_seen).min(orig.lines.len());
        let lines = (0..len)
            .filter_map(|id| p.get_thalt_line(slot, id).cloned())
            .collect();
        LogicalArena {
            lines,
            osc8: orig.osc8.clone(),
            inherited_rows: orig.inherited_rows,
            sparse_offsets: orig.sparse_offsets.clone(),
        }
    };

    let logical = build_arena(0, &archive.logical);
    let alts = archive
        .alts
        .iter()
        .enumerate()
        .map(|(i, a)| build_arena((i + 1) as u32, a))
        .collect();
    let undo_full = archive.undo.encode();
    let undo_end = (u1.saturating_sub(1) as usize).min(undo_full.len());
    let undo = UndoArena::decode(&undo_full[..undo_end])?;

    let mut sliced = PinotArchive::new(init_rows, init_cols, Codec::Zstd);
    sliced.total_beats = (b1 - b0).max(1);
    sliced.blocks = out_blocks.into_values().collect();
    if b0 > 0 {
        for blk in &mut sliced.blocks {
            for rec in &mut blk.records {
                if let Some(snap) = rec.glyphs.as_mut() {
                    for entry in &mut snap.entries {
                        if let Some(shifted) = crate::pinot::spinner::shift_clip_entry(entry, b0) {
                            *entry = shifted;
                        }
                    }
                }
                for (_, text) in &mut rec.glyph_adds {
                    if let Some(shifted) = crate::pinot::spinner::shift_clip_entry(text, b0) {
                        *text = shifted;
                    }
                }
            }
        }
        for list in &mut clipped_newcomers {
            for entry in list {
                if let Some(shifted) = crate::pinot::spinner::shift_clip_entry(entry, b0) {
                    *entry = shifted;
                }
            }
        }
    }
    sliced.logical = logical;
    sliced.undo = undo;
    sliced.kf_newcomers = clipped_newcomers;
    sliced.active_thalt = p.active_thalt;
    sliced.alts = alts;

    let off_s = b0 as f64 / f64::from(BEAT_HZ);
    let s_dur = sliced.total_beats as f64 / f64::from(BEAT_HZ);
    Ok((Cow::Owned(sliced), (from_s - off_s).clamp(0.0, s_dur), (to_s - off_s).clamp(0.0, s_dur)))
}
