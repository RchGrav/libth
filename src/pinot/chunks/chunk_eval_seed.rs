//! Anchor keyframe seeding and header helpers for `(beat, row)` bitmap chunk evaluation.
use crate::pinot::{
    block::{flags, BeatOp, BeatRecord},
    chunks::Chunk,
    glyphs::GlyphTable,
    layers::Screen,
    rle, rotation,
};
use crate::{Error, Result};

pub(super) fn record_head(r: &BeatRecord) -> (u64, u32, u16, u8) {
    if let Some(k) = &r.keyframe {
        (
            k.logical_line_head,
            k.logical_tail_bytes,
            k.spatial_h,
            k.spatial_flags,
        )
    } else if let Some(d) = &r.differential {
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

pub(super) fn max_chunk_rows(chunk: &Chunk) -> u16 {
    let mut max_rows = chunk.h.rows.max(1);
    for f in &chunk.frames {
        if let Some(k) = &f.record.keyframe {
            max_rows = max_rows.max(k.term_rows).max(k.spatial_h);
        } else if let Some(d) = &f.record.differential {
            max_rows = max_rows.max(d.spatial_h);
        }
        for op in &f.record.ops {
            if let BeatOp::SpatialResize {
                new_term_rows,
                new_h_spatial,
                ..
            } = op
            {
                max_rows = max_rows.max(*new_term_rows).max(*new_h_spatial);
            }
        }
    }
    max_rows
}

pub(super) fn seed_anchor_spatial(
    anchor: &Chunk,
    before_beat: u64,
    glyphs: &mut GlyphTable,
    base_grid: &mut Screen,
    curr_grid: &mut Screen,
) -> Result<(u16, u8)> {
    let mut kf_idx = None;
    for (i, f) in anchor.frames.iter().enumerate() {
        if f.beat >= before_beat {
            break;
        }
        if f.record.is_keyframe() {
            kf_idx = Some(i);
        }
    }
    let Some(ki) = kf_idx else {
        return Ok((anchor.h.rows.max(1), 0));
    };
    let kf_rec = &anchor.frames[ki].record;
    let kf = kf_rec.keyframe.as_ref().ok_or(Error::Corrupt)?;
    let mut term_rows = kf.term_rows.max(1);
    let mut sp_flags = kf.spatial_flags;
    *base_grid = Screen::new(kf.spatial_h, kf.term_cols);
    if let Some(snap) = &kf_rec.glyphs {
        glyphs.restore_snapshot(snap);
        rle::read_full(base_grid, &kf.spatial_snapshot)?;
    } else {
        glyphs.clear_for_keyframe();
        rle::read_full_with_glyphs(base_grid, &kf.spatial_snapshot, glyphs)?;
        for (id, t) in &kf_rec.glyph_adds {
            glyphs.apply_additions(*id, std::slice::from_ref(t));
        }
    }
    glyphs.kf_major = kf.kf_major;
    glyphs.kf_minor = kf.kf_minor;
    glyphs.epoch = kf.kf_major;
    *curr_grid = base_grid.clone();
    for f in &anchor.frames[ki + 1..] {
        if f.beat >= before_beat {
            break;
        }
        let r = &f.record;
        if let Some(snap) = &r.glyphs {
            glyphs.restore_snapshot(snap);
        } else {
            for (id, t) in &r.glyph_adds {
                glyphs.apply_additions(*id, std::slice::from_ref(t));
            }
        }
        let direct = (r.flags & flags::LIVE_STEP) == 0
            && r.differential
                .as_ref()
                .is_some_and(|d| d.base_kf_major == glyphs.kf_major && glyphs.kf_minor == 0);
        for op in &r.ops {
            match op {
                BeatOp::SpatialResize {
                    new_w,
                    new_h_spatial,
                    new_term_rows,
                    flags: fl,
                    kf_planes,
                    ..
                } => {
                    if *new_term_rows > 0 {
                        term_rows = *new_term_rows;
                    }
                    sp_flags = *fl;
                    *curr_grid = Screen::new(*new_h_spatial, *new_w);
                    if !kf_planes.is_empty() && !direct {
                        rle::apply_spatial_xor(curr_grid, kf_planes)?;
                    }
                }
                BeatOp::SpatialXor(p) if !direct && curr_grid.rows > 0 && curr_grid.cols > 0 => {
                    rle::apply_spatial_xor(curr_grid, p)?;
                }
                BeatOp::SpatialRotate {
                    top,
                    bot,
                    k,
                    xor_payload,
                } if !direct && curr_grid.rows > 0 && curr_grid.cols > 0 => {
                    curr_grid.rotate_rows(*top, *bot, i32::from(*k));
                    if !xor_payload.is_empty() {
                        rle::apply_spatial_xor(curr_grid, xor_payload)?;
                    }
                }
                _ => {}
            }
        }
        if let Some(d) = &r.differential {
            sp_flags = d.spatial_flags;
            if direct && base_grid.rows == d.spatial_h && base_grid.cols == d.spatial_w {
                curr_grid.copy_from(base_grid);
                rotation::apply(curr_grid, &d.diff_from_kf, false)?;
            }
        }
    }
    Ok((term_rows, sp_flags))
}
