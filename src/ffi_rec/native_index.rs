//! Maintain visual row offsets for the loaded logical arena. Frame positions
//! are exclusive beat bounds, clamped to the archive as it was at index time:
//! a new record can land exactly at the old end-of-recording seek position.
use super::{metrics, wrap_into, Error, Native, PinotPlayer, Result};
use crate::pinot::{block::BeatOp, BLOCK_BEATS};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Position {
    pub(super) width: u16,
    slot: u32,
    head: usize,
    tail: u32,
    end: u64,
    partial: bool,
}

const BLOCK: u64 = BLOCK_BEATS as u64;

fn undo_mark(p: &PinotPlayer, end: u64) -> Option<u64> {
    let beat = p.prev_active_beat(end.checked_sub(1)?)?;
    let block = p.archive.find_block((beat / BLOCK) as u32)?;
    let rec = block.get_beat((beat % BLOCK) as u16)?;
    rec.keyframe
        .as_ref()
        .map(|k| k.undo_arena_offset)
        .or_else(|| rec.differential.as_ref().map(|d| d.undo_arena_offset))
}

impl Position {
    fn reusable(self, p: &PinotPlayer, next: Self) -> usize {
        if self.width != next.width || self.slot != next.slot || self.partial || next.partial {
            return 0;
        }
        // An open tail may grow before the append or become the last visible
        // line again on rewind. Its old byte cap no longer describes the row.
        let mut keep = if self.head != next.head || self.tail != next.tail {
            self.head.min(next.head).saturating_sub(1)
        } else {
            self.head
        };
        if keep == 0
            || self.end == next.end
            || p.archive.undo.is_empty()
            || undo_mark(p, self.end) == undo_mark(p, next.end)
        {
            return keep;
        }
        // Only changes to existing lines move the undo watermark. Look at
        // those records in either seek direction, without decoding undo data.
        let lo = self.end.min(next.end);
        let hi = self.end.max(next.end);
        let blocks = &p.archive.blocks;
        let first = blocks.partition_point(|b| u64::from(b.block_index) < lo / BLOCK);
        for block in &blocks[first..] {
            let base = u64::from(block.block_index) * BLOCK;
            if base >= hi {
                break;
            }
            let records = &block.records;
            let begin = records.partition_point(|r| base + u64::from(r.beat_in_block) < lo);
            let end = records.partition_point(|r| base + u64::from(r.beat_in_block) < hi);
            metrics::visited(end - begin);
            for op in records[begin..end].iter().flat_map(|r| &r.ops) {
                let id = match op {
                    BeatOp::LogicalPatch { target_line_id, .. }
                    | BeatOp::LogicalSplice { target_line_id, .. } => *target_line_id,
                    BeatOp::LogicalTruncate { new_count, .. } => *new_count,
                    BeatOp::LogicalReflow { op, .. } => op.start_line,
                    BeatOp::ThaltSwitch { .. } => return 0,
                    _ => continue,
                };
                keep = keep.min(id as usize);
            }
        }
        keep
    }
}

impl Native {
    pub(in crate::ffi_rec) fn update_offsets(&mut self, width: u16) -> Result<()> {
        let p = &self.player;
        let next = Position {
            width,
            slot: p.active_thalt,
            head: usize::try_from(p.logical_head).map_err(|_| Error::Corrupt)?,
            tail: p.logical_tail_bytes,
            end: (p.pos.beat() + 1).min(p.archive.total_beats),
            partial: self.position.is_none(),
        };
        if !self.offsets.is_empty() && self.index_key == next {
            return Ok(());
        }
        if self.offsets.capacity() <= next.head {
            // Never use an unchecked archive head as a reservation size.
            let base = if next.slot == 0 {
                Some(&p.archive.logical)
            } else {
                p.archive.alts.get((next.slot - 1) as usize)
            };
            if next.head > base.map_or(0, |a| a.lines.len()) + p.line_overlay.len() {
                return Err(Error::Corrupt);
            }
            self.offsets.reserve(next.head + 1 - self.offsets.len());
            metrics::allocated(self.offsets.capacity() * std::mem::size_of::<usize>());
        }
        let keep = if self.offsets.is_empty() {
            self.offsets.push(0);
            0
        } else {
            self.index_key.reusable(p, next)
        };
        self.offsets.truncate(keep + 1);
        let mut n = self.offsets[keep];
        metrics::indexed(next.head - keep);
        let mut rows = Vec::new();
        for id in keep..next.head {
            let Some(line) = p.get_line(id) else {
                self.offsets.clear();
                return Err(Error::Corrupt);
            };
            if !line.truncated {
                let cap = (id + 1 == next.head).then_some(next.tail as usize);
                n += if cap.unwrap_or(line.text.len()) <= width as usize {
                    1
                } else {
                    wrap_into(&mut rows, id as u64, line, width, cap);
                    rows.len()
                };
            }
            self.offsets.push(n);
        }
        self.index_key = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ffi_rec::metrics::snapshot,
        pinot::{compose::wrap_line, logical::LineRecord, recorder::PinotRecorder, Codec, BEAT_NS},
    };

    fn check(n: &mut Native, beat: u64, width: u16, expected_work: u64) {
        let before = snapshot();
        n.seek(beat * BEAT_NS, false).unwrap();
        n.index(8, width).unwrap();
        let work = snapshot() - before;
        assert_eq!(
            work.lines_indexed, expected_work,
            "beat {beat}, width {width}"
        );

        // Compare all offsets, not only the end count. A stale prefix also
        // breaks selecting an interior row when the same total is retained.
        let p = &n.player;
        let mut rows = 0;
        assert_eq!(n.offsets.len(), p.logical_head as usize + 1);
        for id in 0..p.logical_head {
            let line = p.get_line(id as usize).unwrap();
            assert_eq!(n.offsets[id as usize], rows, "beat {beat}, id {id}");
            if !line.truncated {
                let cap = (id + 1 == p.logical_head).then_some(p.logical_tail_bytes as usize);
                rows += wrap_line(id, line, width, cap).len();
            }
        }
        assert_eq!(n.offsets.last(), Some(&rows));
    }

    #[test]
    fn page_begins_on_a_continuation_and_reuses_the_same_projection() {
        let mut rec = PinotRecorder::new(2, 16, Codec::Stored);
        for text in ["ABCDEFGHIJKLMNO", "x", "y", "z"] {
            rec.logical_append(LineRecord::plain(text, true));
        }
        rec.commit_beat(0).unwrap();
        let mut n = Native::from_archive(rec.finish(), 0, 0).unwrap();
        let mut state = crate::state::State::new(5, 2).unwrap();
        let count = n.count(Some((2, 5))).unwrap();
        let mut previous = None;
        for (start, text, wrapped) in [
            (0, "ABCDE", false),
            (1, "FGHIJ", true),
            (2, "KLMNO", true),
            (3, "x", false),
        ] {
            let before = snapshot();
            n.scroll(&mut state, count - start, 2, 5).unwrap();
            assert_eq!(n.first_wrapped(), wrapped);
            assert_eq!((snapshot() - before).lines_indexed, 0);
            let ptr = n.scrolled.data.as_ptr();
            if let Some(prior) = previous {
                assert_eq!(ptr, prior);
            }
            previous = Some(ptr);
            let mut row = Vec::new();
            for col in 0..5 {
                row.extend_from_slice(&state.cell_ref(0, 0, col).unwrap().text);
            }
            assert_eq!(row, text.as_bytes());
        }
    }

    #[test]
    fn append_patch_truncate_rewind_and_resize_reuse_the_unchanged_prefix() {
        let mut rec = PinotRecorder::new(8, 20, Codec::Stored);
        for _ in 0..4096 {
            rec.logical_append(LineRecord::plain("same", true));
        }
        rec.commit_beat(0).unwrap();
        rec.logical_append(LineRecord::plain("open", false));
        rec.commit_beat(1).unwrap();
        rec.logical_append_tail(" 界界界界", Default::default(), false);
        rec.commit_beat(2).unwrap();
        rec.logical_patch(4094, LineRecord::plain("longer than one row", true));
        rec.commit_beat(3).unwrap();
        rec.logical_truncate(4093);
        rec.commit_beat(245).unwrap();
        let mut n = Native::from_archive(rec.finish(), 0, 0).unwrap();
        check(&mut n, 0, 8, 4096);
        check(&mut n, 1, 8, 2);
        check(&mut n, 2, 8, 1);
        check(&mut n, 3, 8, 3);
        check(&mut n, 245, 8, 4);
        check(&mut n, 245, 8, 0);
        check(&mut n, 2, 8, 4);
        check(&mut n, 1, 8, 1);
        check(&mut n, 0, 8, 1);
        check(&mut n, 245, 8, 4);
        check(&mut n, 245, 12, 4097);
        check(&mut n, 246, 12, 0);
    }
}
