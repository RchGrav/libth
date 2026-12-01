use crate::gop::{BeatRef, GopRecord};
use crate::io::Storage;
use crate::reader::Reader;
use crate::record::{read_record, KIND_GOP};
use crate::state::State;
use crate::{Error, Result, BEATS_PER_GOP, MAX_KEYFRAME_SECONDS};

const MAX_PATCHES: usize = (MAX_KEYFRAME_SECONDS * BEATS_PER_GOP) as usize;

fn patches(beats: &[BeatRef], owner: u64) -> impl DoubleEndedIterator<Item = (u64, u64)> + '_ {
    beats.iter().filter(|b| b.patch_offset != 0).map(move |b| (b.patch_offset, owner))
}

struct Path {
    checkpoint: u64,
    owner: u64,
    patches: Vec<(u64, u64)>,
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
        let mut path = Path { checkpoint: gop.left_anchor_offset, owner,
                              patches: patches(&gop.beats[..beat], owner).rev().collect() };
        let (mut child, mut at) = (*gop, owner);
        while child.previous_patch_group != 0 {
            let prior_at = child.previous_patch_group;
            let prior = self.read_group(prior_at, at)?;
            let count = path.patches.len();
            path.patches.extend(patches(&prior.beats, prior_at).rev());
            if prior.span_id != gop.span_id || prior.end_ns > child.start_ns
                || prior.left_anchor_offset != path.checkpoint || prior.right_anchor_offset != 0
                || path.patches.len() == count || path.patches.len() >= MAX_PATCHES {
                return Err(Error::Corrupt);
            }
            (child, at) = (prior, prior_at);
        }
        Ok(path)
    }

    // Search nearby committed groups only while undoing their patches could
    // cost less than replaying the preceding checkpoint's patches.
    fn following_checkpoint(&self, gop: &GopRecord, owner: u64, beat: usize, budget: usize) -> Result<Option<Path>> {
        let mut path = Path { checkpoint: gop.right_anchor_offset, owner,
                              patches: patches(&gop.beats[beat..], owner).collect() };
        if path.patches.len() >= budget {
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
                path.patches.extend(patches(&next.beats, entry.target));
                (path.checkpoint, path.owner) = (next.right_anchor_offset, entry.target);
                Ok(())
            })();
            result.is_ok() && path.checkpoint == 0 && path.patches.len() < budget
        })?;
        result?;
        Ok((path.checkpoint != 0 && path.patches.len() < budget).then_some(path))
    }

    /// Reconstructs the state at a beat boundary. Only nonempty patches are
    /// decoded. A later committed checkpoint can be used by undoing patches.
    pub fn boundary(&mut self, gop: &GopRecord, owner: u64, beat: u32) -> Result<State> {
        if beat > gop.beat_count() {
            return Err(Error::InvalidArg);
        }
        if beat == gop.beat_count() && gop.right_anchor_offset != 0 {
            return self.capture(gop.right_anchor_offset, owner);
        }
        let left = self.preceding_checkpoint(gop, owner, beat as usize)?;
        let right = self.following_checkpoint(gop, owner, beat as usize, left.patches.len())?;
        let undo = right.is_some();
        let path = right.unwrap_or(left);
        let mut state = self.capture(path.checkpoint, path.owner)?;
        for (offset, owner) in path.patches.into_iter().rev() {
            let changes = self.patch(offset, owner)?;
            if undo {
                changes.iter().rev().try_for_each(|change| change.undo(&mut state)).map_err(|_| Error::Corrupt)?;
            } else {
                changes.iter().try_for_each(|change| change.apply(&mut state)).map_err(|_| Error::Corrupt)?;
            }
        }
        state.validate()?;
        Ok(state)
    }
}
