//! Reconstruct PNLG and PNUN from the same frames sent to live readers.
//! A gap can be repaired only where the surviving information determines
//! the picture. Never guess a missing differential base.
use super::{invalid, Chunk, Frame};
use crate::pinot::{
    archive::PinotArchive,
    block::{flags, BeatOp, KeyframeHeader, PinotBlock},
    player::PinotPlayer,
    rle::{encode_combined_keyframe, encode_spatial_xor},
    Codec, BLOCK_BEATS,
};
use std::io;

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
    if after_gap {
        let has_switch = r.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { .. }));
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
    a.undo.append_bytes(&f.undo);
    for op in &r.ops {
        match op {
            BeatOp::LogicalAppend(lines) => active_arena(a).lines.extend_from_slice(lines),
            BeatOp::LogicalExtend {
                utf8,
                spans,
                hard_newline,
            } => active_arena(a).extend_tail(utf8, spans, *hard_newline),
            BeatOp::LogicalTruncate {
                new_count,
                old_count,
                ..
            } => {
                let erased = active_arena(a)
                    .lines
                    .get_mut(*new_count as usize..*old_count as usize)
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
                line.prev_undo_off = *prev_undo_off;
                active_arena(a)
                    .patch(*target_line_id, line)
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
                    .get_mut(*target_line_id as usize)
                    .ok_or_else(invalid)?;
                let i = *prefix as usize;
                let range = i..i + old_bytes.len();
                if line.text.get(range.clone()) != Some(old_bytes) {
                    return Err(invalid());
                }
                line.text.replace_range(range, new_bytes);
                line.version = line.version.saturating_add(1);
                line.prev_undo_off = *undo_off;
            }
            BeatOp::LogicalReflow { op, .. } => {
                let l = active_arena(a);
                let start = op.start_line as usize;
                let end = start
                    .checked_add(op.old_lines as usize)
                    .ok_or_else(invalid)?;
                let old_slice = l.lines.get(start..end).ok_or_else(invalid)?;
                let replaced = op.apply(old_slice, false).map_err(|_| invalid())?;
                l.lines.splice(start..end, replaced);
            }
            BeatOp::ThaltSwitch { delta } => {
                // Keep slot 0 permanently in `a.logical` and slot `s >= 1`
                // permanently in `a.alts[s - 1]` so `PinotPlayer` and PNTH
                // read the exact same slot indices.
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
        // Keep PNLG and PNUN offsets intact. The preceding picture stays
        // selected across the missing base and its unreadable dependants.
        a.total_beats = f.beat + 1;
        return Ok(());
    }
    let index = (f.beat / u64::from(BLOCK_BEATS))
        .try_into()
        .map_err(|_| invalid())?;
    if a.blocks.last().is_none_or(|b| b.block_index != index) {
        a.blocks.push(PinotBlock::new(index, w, h, head))
    }
    if r.is_keyframe() {
        a.kf_newcomers.push(r.glyph_adds.iter().map(|(_, t)| t.clone()).collect());
    } else if !r.glyph_adds.is_empty() {
        if let Some(list) = a.kf_newcomers.last_mut() {
            for (_, text) in &r.glyph_adds {
                list.push(text.clone());
            }
        }
    }
    let mut copy = r.archived_copy();
    if copy.is_keyframe() {
        copy.glyph_adds.clear();
    }
    a.blocks.last_mut().unwrap().push(copy);
    a.total_beats = f.beat + 1;
    Ok(())
}
fn promote(p: &mut PinotPlayer, f: &mut Frame) -> io::Result<()> {
    if f.record.is_keyframe() {
        return Ok(());
    }
    p.seek_beat(f.beat).map_err(|_| invalid())?;
    let mut grid = p.spatial.grid.clone();
    let mut glyphs = p.glyphs.clone();
    glyphs.repack_from_grid(&mut grid);
    let s = &p.spatial;
    let r = &mut f.record;
    let d = r.differential.take().ok_or_else(invalid)?;
    r.keyframe = Some(KeyframeHeader {
        logical_line_head: d.logical_line_head,
        logical_tail_bytes: d.logical_tail_bytes,
        undo_arena_offset: d.undo_arena_offset,
        active_thalt: p.active_thalt,
        term_cols: s.term_cols,
        term_rows: s.term_rows,
        spatial_h: s.h_spatial,
        spatial_flags: s.flags,
        mouse_mode: p.mouse_mode,
        spatial_snapshot: encode_combined_keyframe(&grid, &glyphs),
    });
    r.glyph_adds.clear();
    r.glyphs = None;
    r.flags = flags::KEYFRAME;
    r.mouse_mode = None;
    Ok(())
}
// Sidecars contain one normal encoded full frame. The original chunk
// fixes the timestamp and session. Only consult the companion for a gap.
fn boundary(
    p: &mut PinotPlayer,
    path: &std::path::Path,
    f: &mut Frame,
    repair: bool,
) -> io::Result<()> {
    use std::{fs, io::Write};
    if !repair {
        if let Ok(data) = fs::read(path) {
            if let Ok(r) = super::record(&data, f.beat) {
                if r.is_keyframe() && r.cursor == f.record.cursor {
                    f.record = r;
                    return Ok(());
                }
            }
        }
    }
    promote(p, f)?;
    if repair {
        let mut data = Vec::new();
        f.record.encode(&mut data);
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = super::unique(&tmp)?;
        let result = file
            .write_all(&data)
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::rename(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
    }
    Ok(())
}
fn bridge(
    p: &mut PinotPlayer,
    prior: &mut Chunk,
    rest: &mut [Chunk],
    repair: bool,
) -> io::Result<()> {
    boundary(
        p,
        &prior.path.with_extension("ekey"),
        prior.frames.last_mut().unwrap(),
        repair,
    )?;
    let Some(start) = rest.first_mut() else {
        return Ok(());
    };
    let first = &mut start.frames[0];
    let full = first.record.is_keyframe();
    boundary(p, &start.path.with_extension("skey"), first, repair)?;
    if full || repair {
        return Ok(());
    }
    // Rebase only the in-memory view after a gap. The next real keyframe
    // ends this interval. Restoring a missing file bypasses both sidecars.
    p.seek_beat(first.beat).map_err(|_| invalid())?;
    let base = p.spatial.grid.clone();
    for f in rest.iter_mut().flat_map(|c| &mut c.frames).skip(1) {
        let Some(d) = &mut f.record.differential else {
            break;
        };
        if (f.record.flags & flags::LIVE_STEP) == 0 {
            p.seek_beat(f.beat).map_err(|_| invalid())?;
            d.diff_from_kf = encode_spatial_xor(&base, &p.spatial.grid, None);
        }
    }
    Ok(())
}

pub(super) fn assemble(chunks: &mut [Chunk], repair: bool) -> io::Result<PinotArchive> {
    let first = chunks
        .first()
        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
    let mut a = PinotArchive::new(first.h.rows, first.h.cols, Codec::Stored);
    a.logical.inherited_rows = first.h.inherited;
    let mut dict = crate::pinot::glyphs::GlyphTable::new();
    let mut full = None::<(usize, usize)>;
    let mut prior = None::<(usize, usize)>;
    let mut gaps = Vec::new();
    let mut base = None;
    let mut skipped = vec![0usize; chunks.len()];
    for i in 0..chunks.len() {
        let header = &chunks[i].h;
        let missing = !chunks[i].frames[0].record.is_keyframe() && base != Some(header.base);
        if missing {
            // A present but inconsistent base means corruption, not a gap.
            if header.base >= header.index
                || chunks[..i]
                    .binary_search_by_key(&header.base, |c| c.h.index)
                    .is_ok()
            {
                return Err(invalid());
            }
            let sidecar = chunks[i]
                .path
                .parent()
                .and_then(|dir| super::sidecar::read_sidecar_for_chunk(dir, chunks[i].h.ns, chunks[i].h.index).ok().flatten());
            if let Some(sc) = sidecar {
                let first_rec = &mut chunks[i].frames[0].record;
                if let Some(d) = first_rec.differential.take() {
                    let mut restored = sc.glyph_array.clone();
                    for (_, t) in &first_rec.glyph_adds {
                        restored.push(t.clone());
                    }
                    first_rec.keyframe = Some(KeyframeHeader {
                        logical_line_head: d.logical_line_head,
                        logical_tail_bytes: d.logical_tail_bytes,
                        undo_arena_offset: d.undo_arena_offset,
                        active_thalt: sc.active_thalt,
                        term_rows: sc.term_rows,
                        term_cols: sc.term_cols,
                        spatial_h: sc.spatial_h,
                        spatial_flags: sc.spatial_flags,
                        mouse_mode: sc.mouse_mode,
                        spatial_snapshot: sc.spatial_grid_raw.clone(),
                    });
                    // Keep the exact non-resetting glyph IDs so subsequent diffs
                    // in this chunk resolve every ID without rebasing.
                    first_rec.glyphs = Some(crate::pinot::glyphs::GlyphSnapshot {
                        epoch: 0,
                        entries: restored,
                    });
                    first_rec.glyph_adds.clear();
                    first_rec.flags = flags::KEYFRAME | flags::HAS_GLYPHS;
                    first_rec.mouse_mode = None;
                    for (slot, line_id, cut_len, tail, spans) in sc.concealed_tails {
                        let target = if slot == 0 {
                            Some(&mut a.logical)
                        } else {
                            a.alts.get_mut((slot - 1) as usize)
                        };
                        if let Some(arena) = target {
                            if let Some(line) = arena.lines.get_mut(line_id as usize) {
                                line.cut_len = cut_len;
                                line.canonical_tail = tail;
                                line.canonical_tail_spans = spans;
                            }
                        }
                    }
                }
            } else {
                skipped[i] = chunks[i]
                    .frames
                    .iter()
                    .take_while(|f| !f.record.is_keyframe())
                    .count();
            }
        }
        let chunk_gap = if i == 0 {
            header.index > 0
        } else {
            chunks[i - 1].h.index + 1 != header.index
        };
        if i > 0
            && chunk_gap
            && skipped[i - 1] < chunks[i - 1].frames.len()
        {
            gaps.push(i);
        }
        let c = &mut chunks[i];
        if !c.prior_newcomers.is_empty() && !c.frames[0].record.is_keyframe() {
            if let Some(list) = a.kf_newcomers.last_mut() {
                if list.len() < c.prior_newcomers.len() {
                    *list = c.prior_newcomers.clone();
                }
            }
        }
        for (j, f) in c.frames.iter_mut().enumerate() {
            if f.record.is_keyframe() {
                base = Some(c.h.index);
            }
            let available = j >= skipped[i];
            apply(&mut a, f, available, chunk_gap && j == 0)?;
            if available && !f.record.holds_picture() {
                let b = a.blocks.len() - 1;
                prior = Some((b, a.blocks[b].records.len() - 1));
                if f.record.is_keyframe() {
                    full = prior;
                }
            }
        }
        let _ = (full, prior, &mut dict);
    }
    if a.blocks.is_empty() {
        return Err(invalid());
    }
    if !gaps.is_empty() {
        let mut p = PinotPlayer::from_archive(a);
        for i in gaps.into_iter().rev() {
            let (left, right) = chunks.split_at_mut(i);
            let last = skipped[i..]
                .iter()
                .position(|&n| n > 0)
                .unwrap_or(right.len());
            bridge(&mut p, left.last_mut().unwrap(), &mut right[..last], repair)?;
        }
        if !repair {
            // The in-memory archive still uses its original direct base. Force
            // the first forward step across the gap to restore the full state.
            let mut archive = PinotArchive::new(
                p.archive.initial_rows,
                p.archive.initial_cols,
                Codec::Stored,
            );
            archive.logical.inherited_rows = p.archive.logical.inherited_rows;
            let mut prev_idx: Option<u32> = None;
            for (c, skip) in chunks.iter().zip(skipped) {
                let chunk_gap = prev_idx.map_or(c.h.index > 0, |p| p + 1 != c.h.index);
                prev_idx = Some(c.h.index);
                if !c.prior_newcomers.is_empty() && !c.frames[0].record.is_keyframe() {
                    if let Some(list) = archive.kf_newcomers.last_mut() {
                        if list.len() < c.prior_newcomers.len() {
                            *list = c.prior_newcomers.clone();
                        }
                    }
                }
                for (j, f) in c.frames.iter().enumerate() {
                    apply(&mut archive, f, j >= skip, chunk_gap && j == 0)?;
                }
            }
            archive.undo = p.archive.undo;
            return Ok(archive);
        }
        return Ok(p.archive);
    }
    Ok(a)
}
