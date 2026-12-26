//! Build a self-contained `PNSTRM01` timed catch-up stream from any `PinotArchive`
//! so late-attaching clients transfer the full recording and visually play forward
//! at `1024×` with `1/16s` `IdleSkip` up to real time.

use super::archive::PinotArchive;
use super::block::BeatOp;
use super::glyphs::GLYPH_FIRST_NON_ASCII;
use super::logical::StyleSpan;
use super::player::PinotPlayer;
use super::wire::{encode_history_slice, TimedFrameKind, Welcome, WireFrame};
use super::{Tick, BLOCK_BEATS};

/// Convert an assembled `PinotArchive` + current `LiveResync` tail into an ordered
/// sequence of `PNSTRM01` wire frames (`Welcome`, optional `History(osc8)`,
/// historical `TimedFrame(Live)` records `0..=last`, and final `LiveResync`).
pub fn build_catchup_wire_frames(
    arch: &PinotArchive,
    welcome: Welcome,
    snapshot_gen: u64,
    resync_tail: WireFrame,
) -> Vec<WireFrame> {
    let total_records: usize = arch.blocks.iter().map(|b| b.records.len()).sum();
    if total_records <= 1 {
        return vec![WireFrame::Welcome(welcome), resync_tail];
    }

    let mut out = Vec::with_capacity(total_records + 3);
    out.push(WireFrame::Welcome(welcome));
    if !arch.logical.osc8.is_empty() {
        out.push(WireFrame::History(encode_history_slice(
            0,
            0,
            &arch.logical.osc8,
            &[],
        )));
    }

    let mut player = PinotPlayer::from_archive(arch.clone());
    if !player.archive.undo.is_empty() {
        let _ = player.unwind_logical_to_undo(1);
    }
    player.thalt_heads.clear();
    player.logical_head = 0;
    player.logical_tail_bytes = 0;
    let mut cur_head = 0u64;
    let mut cur_tail_bytes = 0u32;
    let mut kf_ord = 0usize;

    for blk in &arch.blocks {
        for rec in &blk.records {
            let abs_beat =
                u64::from(blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(rec.beat_in_block);

            let mut wire_rec = rec.clone();
            if wire_rec.is_keyframe() && !wire_rec.is_spare_keyframe() {
                if let Some(kf) = &wire_rec.keyframe {
                    if wire_rec.glyphs.is_none() {
                        let inline_base = super::rle_decode::count_inline_glyphs(&kf.spatial_snapshot);
                        if let Some(list) = arch.kf_newcomers.get(kf_ord) {
                            for (i, text) in list.iter().enumerate() {
                                let id = GLYPH_FIRST_NON_ASCII + (inline_base + i) as u32;
                                wire_rec.glyph_adds.push((id, text.clone()));
                            }
                        }
                    }
                    kf_ord += 1;
                }
            }

            let mut new_ops = Vec::with_capacity(rec.ops.len() + 1);
            if let Some(kf) = &rec.keyframe {
                // Archived keyframes omit LogicalAppend ops; materialize any new lines
                // between `cur_head` and `kf.logical_line_head` for live replay.
                let has_switch = rec
                    .ops
                    .iter()
                    .any(|op| matches!(op, BeatOp::ThaltSwitch { .. }));
                if !has_switch {
                    let net_other: i64 = rec
                        .ops
                        .iter()
                        .map(|op| match op {
                            BeatOp::LogicalAppend(ls) => ls.len() as i64,
                            BeatOp::LogicalAdvance { count, .. } => *count as i64,
                            BeatOp::LogicalReflow { op, .. } => {
                                i64::from(op.new_lines) - i64::from(op.old_lines)
                            }
                            _ => 0,
                        })
                        .sum();
                    let pre_kf_head = (kf.logical_line_head as i64 - net_other).max(0) as u64;
                    if pre_kf_head > cur_head {
                        let lines = slice_lines(&player, cur_head, pre_kf_head - cur_head, None);
                        if !lines.is_empty() {
                            new_ops.push(BeatOp::LogicalAppend(lines));
                        }
                    }
                    cur_head = pre_kf_head;
                }
            }

            for op in &rec.ops {
                match op {
                    BeatOp::LogicalAdvance {
                        count,
                        open_tail_bytes,
                    } => {
                        let lines = slice_lines(&player, cur_head, *count, *open_tail_bytes);
                        cur_head = cur_head.saturating_add(*count);
                        cur_tail_bytes = open_tail_bytes.unwrap_or_else(|| {
                            lines.last().map_or(0, |l| l.text.len() as u32)
                        });
                        if !lines.is_empty() {
                            new_ops.push(BeatOp::LogicalAppend(lines));
                        }
                    }
                    BeatOp::LogicalTailAdvance {
                        delta_bytes,
                        hard_newline,
                    } => {
                        if cur_head > 0 {
                            if let Some(line) = player.get_line((cur_head - 1) as usize) {
                                let start = (cur_tail_bytes as usize).min(line.text.len());
                                let end = start
                                    .saturating_add(*delta_bytes as usize)
                                    .min(line.text.len());
                                if line.text.is_char_boundary(start)
                                    && line.text.is_char_boundary(end)
                                {
                                    let utf8 = line.text[start..end].to_owned();
                                    let base = start as u32;
                                    let stop = end as u32;
                                    let spans: Vec<StyleSpan> = line
                                        .spans
                                        .iter()
                                        .filter_map(|s| {
                                            let a = s.offset.max(base);
                                            let b = s.offset.saturating_add(s.byte_len).min(stop);
                                            (b > a).then(|| StyleSpan {
                                                offset: a - base,
                                                byte_len: b - a,
                                                ..*s
                                            })
                                        })
                                        .collect();
                                    new_ops.push(BeatOp::LogicalExtend {
                                        utf8,
                                        spans,
                                        hard_newline: *hard_newline,
                                    });
                                }
                            }
                        }
                        cur_tail_bytes = cur_tail_bytes.saturating_add(*delta_bytes);
                    }
                    BeatOp::LogicalAppend(ls) => {
                        player.logical_head = cur_head;
                        let _ = player.apply_op_forward(op);
                        cur_head = cur_head.saturating_add(ls.len() as u64);
                        cur_tail_bytes = ls.last().map_or(0, |l| l.text.len() as u32);
                        new_ops.push(op.clone());
                    }
                    BeatOp::LogicalPatch { .. }
                    | BeatOp::LogicalSplice { .. }
                    | BeatOp::LogicalTruncate { .. }
                    | BeatOp::LogicalExtend { .. } => {
                        player.logical_head = cur_head;
                        let _ = player.apply_op_forward(op);
                        if matches!(op, BeatOp::LogicalExtend { .. }) {
                            cur_tail_bytes = player.logical_tail_bytes;
                        }
                        new_ops.push(op.clone());
                    }
                    BeatOp::LogicalReflow { op: rop, .. } => {
                        player.logical_head = cur_head;
                        if player.apply_op_forward(op).is_ok() {
                            cur_head = player.logical_head;
                            cur_tail_bytes = player.logical_tail_bytes;
                        } else {
                            cur_head = (cur_head as i64 + i64::from(rop.new_lines)
                                - i64::from(rop.old_lines))
                            .max(0) as u64;
                        }
                        new_ops.push(op.clone());
                    }
                    BeatOp::ThaltSwitch { .. } => {
                        player.logical_head = cur_head;
                        let _ = player.apply_op_forward(op);
                        cur_head = player.logical_head;
                        cur_tail_bytes = player.logical_tail_bytes;
                        new_ops.push(op.clone());
                    }
                    _ => new_ops.push(op.clone()),
                }
            }
            if let Some(kf) = &rec.keyframe {
                cur_head = kf.logical_line_head;
                cur_tail_bytes = kf.logical_tail_bytes;
            } else if let Some(d) = &rec.differential {
                cur_head = d.logical_line_head;
                cur_tail_bytes = d.logical_tail_bytes;
            }
            wire_rec.ops = new_ops;

            let mut frame_bytes = Vec::new();
            wire_rec.encode(&mut frame_bytes);
            out.push(WireFrame::TimedFrame {
                kind: TimedFrameKind::Live,
                abs_tick: Tick::from_beat(abs_beat).0,
                snapshot_gen,
                dict_bytes: Vec::new(),
                frame_bytes,
            });
        }
    }

    out.push(resync_tail);
    out
}

fn slice_lines(
    player: &PinotPlayer,
    start: u64,
    count: u64,
    open_tail_bytes: Option<u32>,
) -> Vec<super::logical::LineRecord> {
    let mut lines = Vec::with_capacity(count as usize);
    for i in 0..count {
        let id = (start + i) as usize;
        let mut line = player.get_line(id).cloned().unwrap_or_default();
        if i + 1 == count {
            if let Some(tb) = open_tail_bytes {
                let tb = tb as usize;
                if tb < line.text.len() && line.text.is_char_boundary(tb) {
                    line.text.truncate(tb);
                    line.hard_newline = false;
                }
            }
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pinot::{logical::LineRecord, recorder::PinotRecorder, vt::PinotVt, Codec};

    #[test]
    fn forward_catchup_matches_final_logical_state_across_edits() {
        let mut rec = PinotRecorder::new(12, 40, Codec::Stored);
        let mut vt = PinotVt::new(12, 40);
        vt.feed(&mut rec, b"line-0\r\nline-1\r\nline-2\r\n");
        rec.commit_beat(0).unwrap();
        rec.logical_patch(1, LineRecord::plain("line-1-patched", true));
        rec.commit_beat(1).unwrap();
        rec.logical_patch(1, LineRecord::plain("line-1-spliced", true));
        rec.commit_beat(2).unwrap();
        rec.logical_truncate(2);
        rec.commit_beat(3).unwrap();
        vt.feed(&mut rec, b"line-3\r\n");
        rec.commit_beat(4).unwrap();
        let arch = rec.finish();
        let welcome = Welcome {
            rows: 12,
            cols: 40,
            term_modes: 0,
            h_spatial: 0,
            logical_lines: arch.logical.len() as u64,
            epoch: 0,
            active_thalt: 0,
        };
        let tail = WireFrame::TimedFrame {
            kind: TimedFrameKind::LiveResync,
            abs_tick: Tick::from_beat(4).0,
            snapshot_gen: 1,
            dict_bytes: Vec::new(),
            frame_bytes: Vec::new(),
        };
        let frames = build_catchup_wire_frames(&arch, welcome, 1, tail);
        let live_count = frames
            .iter()
            .filter(|f| matches!(f, WireFrame::TimedFrame { kind: TimedFrameKind::Live, .. }))
            .count();
        assert_eq!(live_count, 5);
        assert!(matches!(frames.first(), Some(WireFrame::Welcome(_))));
        assert!(matches!(
            frames.last(),
            Some(WireFrame::TimedFrame { kind: TimedFrameKind::LiveResync, .. })
        ));
    }
}
