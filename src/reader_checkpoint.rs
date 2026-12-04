use crate::checked::Touched;
use crate::gop::GopRecord;
use crate::io::Storage;
use crate::reader::Reader;
use crate::record::{read_record, KIND_GOP};
use crate::state::State;
use crate::{Error, Result, BEATS_PER_GOP, MAX_KEYFRAME_SECONDS};

/// The most beats between two checkpoints: a path longer than this is
/// damage, not a recording.
const MAX_STEPS: usize = (MAX_KEYFRAME_SECONDS * BEATS_PER_GOP) as usize;

/// The beats of `gop` in `range` that changed something, each with the
/// record it is in.
fn steps(gop: &GopRecord, owner: u64, range: std::ops::Range<usize>) -> impl DoubleEndedIterator<Item = (GopRecord, u64, u32)> + '_ {
    gop.active(range).map(move |beat| (*gop, owner, beat))
}

/// A checkpoint and the beats between it and the moment wanted, nearest the
/// moment first.
struct Path {
    checkpoint: u64,
    owner: u64,
    steps: Vec<(GopRecord, u64, u32)>,
}

impl<S: Storage> Reader<S> {
    fn read_group(&self, offset: u64, end: u64) -> Result<GopRecord> {
        let (header, payload) = read_record(&self.io, offset, end)?;
        if header.kind != KIND_GOP {
            return Err(Error::Corrupt);
        }
        GopRecord::decode(&payload)
    }

    fn preceding_checkpoint(&self, gop: &GopRecord, owner: u64, beat: usize) -> Result<Path> {
        let mut path = Path { checkpoint: gop.left_anchor_offset, owner, steps: steps(gop, owner, 0..beat).rev().collect() };
        let (mut child, mut at) = (*gop, owner);
        while child.previous_group != 0 {
            let prior_at = child.previous_group;
            let prior = self.read_group(prior_at, at)?;
            let count = path.steps.len();
            path.steps.extend(steps(&prior, prior_at, 0..prior.beats.len()).rev());
            if prior.span_id != gop.span_id || prior.end_ns > child.start_ns
                || prior.left_anchor_offset != path.checkpoint || prior.right_anchor_offset != 0
                || path.steps.len() == count || path.steps.len() > MAX_STEPS {
                return Err(Error::Corrupt);
            }
            (child, at) = (prior, prior_at);
        }
        Ok(path)
    }

    // Search nearby committed groups only while undoing their beats could
    // cost less than replaying the beats since the preceding checkpoint.
    fn following_checkpoint(&self, gop: &GopRecord, owner: u64, beat: usize, budget: usize) -> Result<Option<Path>> {
        let mut path = Path { checkpoint: gop.right_anchor_offset, owner, steps: steps(gop, owner, beat..gop.beats.len()).collect() };
        if path.steps.len() >= budget {
            return Ok(None);
        }
        if path.checkpoint != 0 {
            return Ok(Some(path));
        }
        let mut result = Ok(());
        let mut groups = 0;
        let mut through = gop.end_ns;
        self.timeline().scan(&self.io, self.end, (gop.end_ns, 0), &mut |entry| {
            if entry.aux != gop.span_id || groups >= MAX_KEYFRAME_SECONDS {
                return false;
            }
            groups += 1;
            result = (|| {
                let next = self.read_group(entry.target, self.end)?;
                if next.span_id != gop.span_id || next.start_ns != entry.key.0 || next.start_ns < through
                    || next.left_anchor_offset != gop.left_anchor_offset {
                    return Err(Error::Corrupt);
                }
                through = next.end_ns;
                path.steps.extend(steps(&next, entry.target, 0..next.beats.len()));
                (path.checkpoint, path.owner) = (next.right_anchor_offset, entry.target);
                Ok(())
            })();
            result.is_ok() && path.checkpoint == 0 && path.steps.len() < budget
        })?;
        result?;
        Ok((path.checkpoint != 0 && path.steps.len() < budget).then_some(path))
    }

    /// Reconstructs the state at a beat boundary from the nearest checkpoint,
    /// replaying the journals since the one before, or undoing those up to a
    /// later committed one when that is fewer beats.
    pub fn boundary(&mut self, gop: &GopRecord, owner: u64, beat: u32) -> Result<State> {
        if beat > gop.beat_count() {
            return Err(Error::InvalidArg);
        }
        if beat == gop.beat_count() && gop.right_anchor_offset != 0 {
            return self.capture(gop.right_anchor_offset, owner);
        }
        let left = self.preceding_checkpoint(gop, owner, beat as usize)?;
        let right = self.following_checkpoint(gop, owner, beat as usize, left.steps.len())?;
        let forward = right.is_none();
        let path = right.unwrap_or(left);
        let mut state = self.capture(path.checkpoint, path.owner)?;
        // The capture was checked whole as it was read; then what the steps
        // touched is checked (A16).
        let mut touched = Touched::default();
        for (group, owner, beat) in path.steps.into_iter().rev() {
            self.step(&mut state, &mut touched, &group, owner, beat, forward)?;
        }
        touched.check(&state)?;
        Ok(state)
    }
}
