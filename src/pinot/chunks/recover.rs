//! Reconstruct PNLG and PNUN from the surviving `PNCH008` chunks.
//! Zero sidecars (`.skey`, `.ekey`, `.sidecar`). Missing chunk gaps hold the
//! last surviving beat as idle. If a chunk containing `KF k.0` is lost, recover
//! in memory from a surviving Spare `key k.m` or consecutive `KF (k+1).0` via
//! backward stepping (`KF_{k.0} = Screen(t) ^ D_t` when a direct Diff exists).
use super::{cancelled, invalid, Chunk, Frame};
use crate::pinot::{
    archive::PinotArchive,
    block::{flags, BeatOp, KeyframeHeader, PinotBlock},
    glyphs::GlyphTable,
    layers::{Screen, SpatialState},
    rle::{apply_spatial_xor, encode_spatial_keyframe, encode_spatial_xor, read_full},
    Codec, BLOCK_BEATS,
};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

fn pad_missing_undo(undo: &mut crate::pinot::undo::UndoArena, mut rem: usize) -> io::Result<()> {
    if matches!(rem, 1 | 2) {
        return Err(invalid());
    }
    let mut pad = Vec::with_capacity(rem);
    while rem > 136 {
        let take = if rem <= 138 { 100 } else { 136 };
        let plen = take - 9;
        pad.extend_from_slice(&[0x03, 1, 0, 0, 0, 1, 0, 0, plen as u8]);
        pad.resize(pad.len() + plen, 0);
        rem -= take;
    }
    if rem >= 9 {
        let plen = rem - 9;
        pad.extend_from_slice(&[0x03, 1, 0, 0, 0, 1, 0, 0, plen as u8]);
        pad.resize(pad.len() + plen, 0);
    } else if rem >= 3 {
        pad.push(0x02);
        pad.resize(pad.len() + (rem - 3), 0x80);
        pad.extend_from_slice(&[0x00, 0x00]);
    }
    undo.append_bytes(&pad);
    Ok(())
}

fn active_arena(a: &mut PinotArchive) -> &mut crate::pinot::logical::LogicalArena {
    if a.active_thalt == 0 {
        &mut a.logical
    } else {
        let idx = (a.active_thalt - 1) as usize;
        if a.alts.len() <= idx {
            a.alts.resize_with(idx + 1, Default::default);
        }
        &mut a.alts[idx]
    }
}

pub(super) fn apply(
    a: &mut PinotArchive,
    f: &Frame,
    available: bool,
    after_gap: bool,
    base: super::window::Base,
) -> io::Result<()> {
    let r = &f.record;
    let (w, h, head, off) = if let Some(k) = &r.keyframe {
        (
            k.term_cols,
            k.spatial_h,
            k.logical_line_head,
            k.undo_arena_offset,
        )
    } else {
        let d = r.differential.as_ref().ok_or_else(invalid)?;
        (
            d.spatial_w,
            d.spatial_h,
            d.logical_line_head,
            d.undo_arena_offset,
        )
    };
    let head = head.checked_sub(base.lines).ok_or_else(invalid)?;
    let off = off.checked_sub(base.undo).ok_or_else(invalid)?;
    if after_gap {
        let has_switch = r
            .ops
            .iter()
            .any(|op| matches!(op, BeatOp::ThaltSwitch { .. }));
        if !has_switch {
            let l = active_arena(a);
            let net_lines: i64 = r
                .ops
                .iter()
                .map(|op| match op {
                    BeatOp::LogicalAppend(ls) => ls.len() as i64,
                    BeatOp::LogicalReflow { op, .. } => {
                        i64::from(op.new_lines) - i64::from(op.old_lines)
                    }
                    _ => 0,
                })
                .sum();
            let pre_head = i64::try_from(head)
                .ok()
                .and_then(|v| v.checked_sub(net_lines))
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(invalid)?;
            if pre_head < l.len() {
                return Err(invalid());
            }
            if pre_head > l.len() {
                let mut stub = crate::pinot::logical::LineRecord::plain("", true);
                stub.truncated = true;
                l.lines.resize(pre_head, stub);
            }
        }
        let pre_undo = off
            .checked_sub(1 + f.undo.len() as u64)
            .ok_or_else(invalid)?;
        if pre_undo < a.undo.byte_len() {
            return Err(invalid());
        }
        if pre_undo > a.undo.byte_len() {
            let delta = usize::try_from(pre_undo - a.undo.byte_len()).map_err(|_| invalid())?;
            pad_missing_undo(&mut a.undo, delta)?;
        }
    }
    for uri in &f.links {
        a.logical.osc8.intern(uri);
        for alt in &mut a.alts {
            alt.osc8.intern(uri);
        }
    }
    base.append_undo(a, &f.undo)?;
    for op in &r.ops {
        match op {
            BeatOp::LogicalAppend(lines) => {
                for line in lines {
                    super::metrics::allocated(line.text.len());
                    super::metrics::copied(line.text.len());
                }
                active_arena(a).lines.extend_from_slice(lines);
            }
            BeatOp::LogicalExtend {
                utf8,
                spans,
                hard_newline,
            } => {
                let arena = active_arena(a);
                if base.lines != 0 && arena.lines.is_empty() {
                    return Err(invalid());
                }
                arena.extend_tail(utf8, spans, *hard_newline);
            }
            BeatOp::LogicalTruncate {
                new_count,
                old_count,
                ..
            } => {
                let erased = active_arena(a)
                    .lines
                    .get_mut(
                        new_count.saturating_sub(base.lines) as usize
                            ..old_count.saturating_sub(base.lines) as usize,
                    )
                    .ok_or_else(invalid)?;
                for line in erased {
                    line.truncated = true;
                }
            }
            BeatOp::LogicalPatch {
                target_line_id,
                prev_undo_off,
                version,
                line,
            } => {
                let mut line = line.clone();
                line.version = *version;
                line.prev_undo_off = prev_undo_off.saturating_sub(base.undo);
                active_arena(a)
                    .patch(base.id(*target_line_id)?, line)
                    .ok_or_else(invalid)?;
            }
            BeatOp::LogicalSplice {
                target_line_id,
                undo_off,
                prefix,
                old_bytes,
                new_bytes,
            } => {
                let line = active_arena(a)
                    .lines
                    .get_mut(base.id(*target_line_id)? as usize)
                    .ok_or_else(invalid)?;
                let i = *prefix as usize;
                let range = i..i + old_bytes.len();
                if line.text.get(range.clone()) == Some(old_bytes) {
                    line.text.replace_range(range, new_bytes);
                } else if !line.truncated {
                    return Err(invalid());
                }
                line.version = line.version.saturating_add(1);
                line.prev_undo_off = undo_off.saturating_sub(base.undo);
            }
            BeatOp::LogicalReflow { op, .. } => {
                let l = active_arena(a);
                let start = base.id(op.start_line)? as usize;
                let end = start
                    .checked_add(op.old_lines as usize)
                    .ok_or_else(invalid)?;
                let old_slice = l.lines.get(start..end).ok_or_else(invalid)?;
                match op.apply(old_slice, false) {
                    Ok(replaced) => {
                        l.lines.splice(start..end, replaced);
                    }
                    Err(_) if old_slice.iter().any(|ln| ln.truncated) => {
                        let mut stub = crate::pinot::logical::LineRecord::plain("", true);
                        stub.truncated = true;
                        let stubs = vec![stub; op.new_lines as usize];
                        l.lines.splice(start..end, stubs);
                    }
                    Err(_) => return Err(invalid()),
                }
            }
            BeatOp::ThaltSwitch { delta } => {
                a.active_thalt ^= *delta;
                let _ = active_arena(a);
            }
            _ => {}
        }
    }
    if head != active_arena(a).len() as u64 || off != a.undo.byte_len() + 1 {
        return Err(invalid());
    }
    if !available {
        a.total_beats = f.beat + 1;
        return Ok(());
    }
    let index = (f.beat / u64::from(BLOCK_BEATS))
        .try_into()
        .map_err(|_| invalid())?;
    if a.blocks.last().is_none_or(|b| b.block_index != index) {
        a.blocks.push(PinotBlock::new(index, w, h, head));
    }
    if r.is_keyframe() && !r.is_spare_keyframe() {
        a.kf_newcomers
            .push(r.glyph_adds.iter().map(|(_, t)| t.clone()).collect());
    } else if !r.glyph_adds.is_empty() {
        if let Some(list) = a.kf_newcomers.last_mut() {
            for (_, text) in &r.glyph_adds {
                list.push(text.clone());
            }
        }
    }
    let mut copy = base.archived(r)?;
    if copy.is_keyframe() {
        copy.glyph_adds.clear();
    }
    a.blocks.last_mut().unwrap().push(copy);
    a.total_beats = f.beat + 1;
    Ok(())
}

/// Step backward in memory from a surviving Spare `key k.m` or consecutive Full
/// `KF (k+1).0` to synthesize an in-memory keyframe for `chunks[start].frames[0]`
/// when the chunk holding `KF k.0` is missing. If any surviving frame in the
/// span carries a direct `diff_from_kf` against `KF k.0`, rebase diffs relative
/// to the reconstructed base (`KF_{k.0} = Screen(t) ^ D_t`).
fn recover_from_future_keyframe(chunks: &mut [Chunk], start: usize) -> bool {
    let Some(first_diff) = chunks[start].frames[0].record.differential.clone() else {
        return false;
    };
    let target_major = first_diff.base_kf_major;
    let mut anchor: Option<(usize, usize)> = None;
    for (ci, c) in chunks.iter().enumerate().skip(start) {
        if ci > start && chunks[ci - 1].h.index + 1 != c.h.index {
            break;
        }
        for (fi, f) in c.frames.iter().enumerate() {
            if let Some(kf) = &f.record.keyframe {
                if kf.kf_major == target_major || kf.kf_major == target_major.saturating_add(1) {
                    anchor = Some((ci, fi));
                }
                break;
            }
        }
        if anchor.is_some() {
            break;
        }
    }
    let Some((aci, afi)) = anchor else {
        return false;
    };
    let kf_hdr = chunks[aci].frames[afi].record.keyframe.clone().unwrap();
    let kf_glyphs = chunks[aci].frames[afi].record.glyphs.clone();
    let mut cur = SpatialState::new(kf_hdr.term_rows, kf_hdr.term_cols);
    cur.h_spatial = kf_hdr.spatial_h;
    cur.flags = kf_hdr.spatial_flags;
    cur.cursor = chunks[aci].frames[afi].record.cursor;
    cur.grid = Screen::new(kf_hdr.spatial_h, kf_hdr.term_cols);
    if read_full(&mut cur.grid, &kf_hdr.spatial_snapshot).is_err() {
        return false;
    }

    // Collect frame positions in `(start, 0) ..= (aci, afi)`.
    let mut coords = Vec::new();
    for (ci, c) in chunks.iter().enumerate().take(aci + 1).skip(start) {
        let end = if ci == aci { afi + 1 } else { c.frames.len() };
        for fi in 0..end {
            coords.push((ci, fi));
        }
    }

    // Step backward across reversible step/sub-beat/rotate ops to reconstruct
    // the exact screen at every surviving beat in the span.
    let mut screens: Vec<(usize, usize, Screen)> = Vec::with_capacity(coords.len());
    let mut g = cur.grid.clone();
    let mut direct_kf: Option<Screen> = None;
    for &(ci, fi) in coords.iter().rev() {
        screens.push((ci, fi, g.clone()));
        let rec = &chunks[ci].frames[fi].record;
        if let Some(d) = &rec.differential {
            if (rec.flags & flags::LIVE_STEP) == 0
                && !d.diff_from_kf.is_empty()
                && d.base_kf_major == target_major
                && d.spatial_h == g.rows
                && d.spatial_w == g.cols
            {
                let mut kf_cand = g.clone();
                if apply_spatial_xor(&mut kf_cand, &d.diff_from_kf).is_ok() {
                    direct_kf = Some(kf_cand);
                }
            }
        }
        if (ci, fi) == (start, 0) {
            break;
        }
        for op in rec.ops.iter().rev() {
            match op {
                BeatOp::SpatialXor(payload) => {
                    if apply_spatial_xor(&mut g, payload).is_err() {
                        return false;
                    }
                }
                BeatOp::SpatialRotate {
                    top,
                    bot,
                    k,
                    xor_payload,
                } => {
                    if apply_spatial_xor(&mut g, xor_payload).is_err() {
                        return false;
                    }
                    g.rotate_rows(*top, *bot, -i32::from(*k));
                }
                BeatOp::SubBeat(steps) => {
                    for step in steps.iter().rev() {
                        if apply_spatial_xor(&mut g, &step.payload).is_err() {
                            return false;
                        }
                    }
                }
                BeatOp::SpatialResize { .. } => return false,
                _ => {}
            }
        }
    }
    screens.reverse();
    let first_screen = screens[0].2.clone();
    let base_screen = direct_kf.as_ref().unwrap_or(&first_screen).clone();

    let mut snap_glyphs = kf_glyphs.unwrap_or_default();
    snap_glyphs.epoch = target_major;
    let first_rec = &mut chunks[start].frames[0].record;
    first_rec.differential = None;
    first_rec.keyframe = Some(KeyframeHeader {
        kf_major: target_major,
        kf_minor: 0,
        logical_line_head: first_diff.logical_line_head,
        logical_tail_bytes: first_diff.logical_tail_bytes,
        undo_arena_offset: first_diff.undo_arena_offset,
        active_thalt: kf_hdr.active_thalt,
        term_rows: kf_hdr.term_rows,
        term_cols: first_diff.spatial_w,
        spatial_h: first_diff.spatial_h,
        spatial_flags: first_diff.spatial_flags,
        mouse_mode: kf_hdr.mouse_mode,
        spatial_snapshot: encode_spatial_keyframe(&first_screen),
    });
    first_rec.glyphs = (!snap_glyphs.entries.is_empty()).then_some(snap_glyphs);
    first_rec.glyph_adds.clear();
    first_rec.flags = flags::KEYFRAME | flags::SPARE_KEYFRAME;
    first_rec.mouse_mode = None;

    // Rebase subsequent non-LIVE_STEP diffs in the recovered span onto the new base screen.
    if base_screen != first_screen {
        for (ci, fi, scr) in screens.into_iter().skip(1) {
            let rec = &mut chunks[ci].frames[fi].record;
            if let Some(d) = rec.differential.as_mut() {
                if (rec.flags & flags::LIVE_STEP) == 0 && !d.diff_from_kf.is_empty() {
                    d.diff_from_kf = encode_spatial_xor(&first_screen, &scr, None);
                }
            }
        }
    }
    true
}

pub(super) fn assemble(chunks: &mut [Chunk], repair: bool) -> io::Result<PinotArchive> {
    assemble_with_cancel(chunks, repair, &AtomicBool::new(false))
}

pub(super) fn assemble_with_cancel(
    chunks: &mut [Chunk],
    _repair: bool,
    cancel: &AtomicBool,
) -> io::Result<PinotArchive> {
    let first = chunks
        .first()
        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
    let mut a = PinotArchive::new(first.h.rows, first.h.cols, Codec::Stored);
    a.logical.inherited_rows = first.h.inherited;
    let mut dict = GlyphTable::new();
    let mut base = None;
    let mut skipped = vec![0usize; chunks.len()];
    for i in 0..chunks.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let header_base = chunks[i].h.base;
        let header_index = chunks[i].h.index;
        let Some(first_frame) = chunks[i].frames.first() else {
            return Err(invalid());
        };
        let missing = !first_frame.record.is_keyframe() && base != Some(header_base);
        if missing {
            // A present but inconsistent base means corruption, not a gap.
            if header_base >= header_index
                || chunks[..i]
                    .binary_search_by_key(&header_base, |c| c.h.index)
                    .is_ok()
            {
                return Err(invalid());
            }
            if !recover_from_future_keyframe(chunks, i) {
                skipped[i] = chunks[i]
                    .frames
                    .iter()
                    .take_while(|f| !f.record.is_keyframe())
                    .count();
            }
        }
        let chunk_gap = if i == 0 {
            header_index > 0
        } else {
            chunks[i - 1].h.index + 1 != header_index
        };
        let c = &mut chunks[i];
        if !c.prior_newcomers.is_empty() && !c.frames[0].record.is_keyframe() {
            if let Some(list) = a.kf_newcomers.last_mut() {
                if list.len() < c.prior_newcomers.len() {
                    *list = c.prior_newcomers.clone();
                }
            }
        }
        for (j, f) in c.frames.iter_mut().enumerate() {
            if (j & 63) == 0 && cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            if f.record.is_keyframe() {
                base = Some(c.h.index);
            }
            let available = j >= skipped[i];
            apply(
                &mut a,
                f,
                available,
                chunk_gap && j == 0,
                Default::default(),
            )?;
        }
        let _ = &mut dict;
    }
    if a.blocks.is_empty() {
        return Err(invalid());
    }
    Ok(a)
}
