//! Helpers for `chunks::relay`: size validation, inverse PNUN tracking, and
//! Format v8 two-keyframe fixed-slot promotion cascade.

use super::*;
use crate::pinot::{
    block::{flags, BeatOp, KeyframeHeader},
    player::PinotPlayer,
    rle, rotation,
    undo::UndoEntry,
};

pub(super) fn check_size(rows: u16, cols: u16) -> io::Result<()> {
    if rows == 0
        || cols == 0
        || rows > 1024
        || cols > 1024
        || u32::from(rows) * u32::from(cols) > 262144
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn inverse(p: &mut PinotPlayer, f: &BeatRecord) -> io::Result<()> {
    let mut resized = false;
    for op in &f.ops {
        let entry = match op {
            BeatOp::LogicalPatch {
                target_line_id: id, ..
            } => {
                let old = p.get_line(*id as usize).ok_or_else(invalid)?.clone();
                UndoEntry::LogicalPatch {
                    target_line_id: *id,
                    old_version: old.version,
                    prev_undo_off: old.prev_undo_off,
                    old_line: old,
                }
            }
            BeatOp::LogicalSplice {
                target_line_id,
                prefix,
                old_bytes,
                new_bytes,
                ..
            } => UndoEntry::LogicalSplice {
                target_line_id: *target_line_id,
                prefix: *prefix,
                old_bytes: old_bytes.clone(),
                new_len: new_bytes.len() as u32,
            },
            BeatOp::LogicalTruncate {
                old_count,
                new_count,
                ..
            } => UndoEntry::LogicalTruncate {
                old_head: *old_count,
                new_head: *new_count,
            },
            BeatOp::LogicalReflow { op, .. } => UndoEntry::LogicalReflow(op.inverted()),
            BeatOp::ThaltSwitch { delta } => UndoEntry::ThaltSwitch { delta: *delta },
            BeatOp::SpatialResize { .. } if !resized => {
                resized = true;
                let s = &p.spatial;
                UndoEntry::SpatialResize {
                    old_w: s.term_cols,
                    old_h_spatial: s.h_spatial,
                    old_term_rows: s.term_rows,
                    old_flags: s.flags,
                    old_planes: vec![],
                }
            }
            _ => continue,
        };
        p.archive.undo.push(&entry);
    }
    let through = f
        .keyframe
        .as_ref()
        .map(|k| k.undo_arena_offset)
        .or_else(|| f.differential.as_ref().map(|d| d.undo_arena_offset));
    if through != Some(p.archive.undo.byte_len() + 1) {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn cost(f: &BeatRecord) -> usize {
    f.ops
        .iter()
        .map(|op| match op {
            BeatOp::SpatialXor(v) => v.len(),
            BeatOp::SpatialRotate {
                top,
                bot,
                k,
                xor_payload,
            } => rotation::cost(*top, *bot, *k, xor_payload.len()),
            BeatOp::SubBeat(steps) => steps.iter().map(|s| s.payload.len()).sum(),
            _ => 0,
        })
        .sum()
}

pub(super) fn store(
    p: &mut PinotPlayer,
    f: &BeatRecord,
    open_chunk: bool,
    stream: &mut usize,
    base_len: &mut usize,
    last_rotate_kf: &mut Option<Vec<u8>>,
) -> io::Result<BeatRecord> {
    if f.is_keyframe() {
        let stored = f.archived_copy();
        *base_len = stored
            .keyframe
            .as_ref()
            .map_or(0, |k| 16 + k.spatial_snapshot.len());
        *stream = 0;
        *last_rotate_kf = None;
        return Ok(stored);
    }
    if p.spatial.h_spatial == 0 || (!open_chunk && f.holds_picture()) {
        return Ok(f.archived_copy());
    }
    let s = &p.spatial;
    let base = p.base.as_mut().ok_or_else(invalid)?;
    let next_stream = stream.saturating_add(cost(f));
    let sender_promoted = f
        .differential
        .as_ref()
        .is_some_and(|d| d.base_kf_major > p.glyphs.kf_major);
    let rotated = f
        .ops
        .iter()
        .any(|op| matches!(op, BeatOp::SpatialRotate { .. }));
    let direct = if sender_promoted {
        Vec::new()
    } else {
        rotation::direct(
            &mut base.3,
            &s.grid,
            None,
            rotated,
            last_rotate_kf.as_deref(),
        )
    };
    *last_rotate_kf =
        (direct.first() == Some(&crate::pinot::block::opcode::SPATIAL_ROTATE)).then(|| direct.clone());
    if sender_promoted || (*base_len > 0 && 2 * direct.len() > *base_len) {
        let mut raw = f.clone();
        raw.flags &= !flags::LIVE_STEP;
        let mut r = raw.archived_copy();
        let d = r.differential.take().ok_or_else(invalid)?;
        let snap_glyphs = p.glyphs.advance_full_keyframe(&s.grid);
        let snap = rle::encode_spatial_keyframe(&s.grid);
        let k = KeyframeHeader {
            kf_major: p.glyphs.kf_major,
            kf_minor: 0,
            logical_line_head: d.logical_line_head,
            logical_tail_bytes: d.logical_tail_bytes,
            undo_arena_offset: d.undo_arena_offset,
            active_thalt: p.active_thalt,
            term_rows: s.term_rows,
            term_cols: s.term_cols,
            spatial_h: s.h_spatial,
            spatial_flags: s.flags,
            mouse_mode: p.mouse_mode,
            spatial_snapshot: snap,
        };
        *base_len = 16 + k.spatial_snapshot.len();
        base.2.clone_from(&k.spatial_snapshot);
        base.3.copy_from(&s.grid);
        r.keyframe = Some(k);
        r.flags = flags::KEYFRAME;
        r.mouse_mode = None;
        r.glyph_adds.clear();
        r.glyphs = (!snap_glyphs.entries.is_empty()).then_some(snap_glyphs);
        *stream = 0;
        *last_rotate_kf = None;
        return Ok(r);
    }
    if open_chunk || direct.len() < next_stream {
        let mut raw = f.clone();
        raw.flags &= !flags::LIVE_STEP;
        let mut stored = raw.archived_copy();
        stored.differential.as_mut().ok_or_else(invalid)?.diff_from_kf = direct;
        *stream = 0;
        return Ok(stored);
    }
    *stream = next_stream;
    Ok(f.archived_copy())
}
