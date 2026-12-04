//! §9.1 and §12.4: the seconds a writer's recorder seals, written to the
//! archive. Each second's journals go into the current `BEAT_GROUP`, and a
//! checkpoint (a capture of the screen) ends the group when one is due.

use crate::beats::{SealedBeat, SealedGop};
use crate::btree::Entry;
use crate::component::{write_component, BEAT_GROUP, GROUP_PAGE_SIZE, STATE_ANCHOR};
use crate::gop::{BeatRef, GopRecord, Numbered};
use crate::journal::{encode_journal, journal_size};
use crate::io::Storage;
use crate::record::KIND_GOP;
use crate::state::State;
use crate::txn::EVENT_RESIZE;
use crate::wire::put_blob;
use crate::writer::Writer;
use crate::{Error, Result, BEATS_PER_GOP, BEAT_NS};

/// A checkpoint is due once the journals since the latest one take this
/// many times the bytes of its capture, whatever the keyframe interval: a
/// seek replays at most that much, and the captures add at most about
/// 1/CHECKPOINT_CAPTURES to the journals between them.
pub(crate) const CHECKPOINT_CAPTURES: u64 = 32;

impl<S: Storage> Writer<S> {
    pub(crate) fn seal_due(&mut self, time_ns: u64) -> Result<()> {
        let Some(recorder) = self.recorder.as_mut() else { return Ok(()) };
        let sealed = recorder.advance(time_ns)?;
        let mut wrote = false;
        for gop in sealed {
            wrote |= self.write_gop(gop)?;
        }
        // A commit at each second written (filled in; the review of
        // 2026-11-27, finding 4): a reader in another process sees a second
        // as soon as it is whole, and a crash costs no second already sealed.
        if wrote {
            self.commit()?;
        }
        Ok(())
    }

    pub(crate) fn write_gop(&mut self, mut gop: SealedGop) -> Result<bool> {
        self.through_ns = gop.end_ns;
        let interval = u64::from(self.cfg.keyframe_seconds * BEATS_PER_GOP);
        let mut first_beat = 0;
        let mut checkpoint_state = None;
        let mut wrote = false;
        while !gop.beats.is_empty() {
            let absolute = gop.gop_index * u64::from(BEATS_PER_GOP) + first_beat;
            let mut bytes = 0;
            let checkpoint = gop.beats.iter().enumerate().position(|(i, beat)| {
                bytes += journal_size(&beat.journal);
                beat.journal.iter().any(|tx| tx.event_kind == EVENT_RESIZE)
                    || (!beat.journal.is_empty()
                        && (absolute + i as u64 + 1 - self.checkpoint_beat >= interval || self.checkpoint_due(bytes)))
            });
            let count = checkpoint.map_or(gop.beats.len(), |i| i + 1);
            let beats: Vec<_> = gop.beats.drain(..count).collect();
            let anchor = if checkpoint.is_none() {
                None
            } else if gop.beats.is_empty() {
                Some(gop.right.as_ref())
            } else {
                let state = checkpoint_state.get_or_insert_with(|| (*gop.left).clone());
                for change in beats.iter().flat_map(|beat| &beat.patch) {
                    change.apply(state).map_err(|_| Error::Corrupt)?;
                }
                Some(&*state)
            };
            let start = gop.start_ns + first_beat * BEAT_NS;
            let end = (start + count as u64 * BEAT_NS).min(gop.end_ns);
            wrote |= self.write_gop_part(gop.gop_index, start, end, beats, anchor)?;
            if checkpoint.is_some() {
                self.checkpoint_beat = absolute + count as u64;
            }
            first_beat += count as u64;
        }
        Ok(wrote)
    }

    /// Whether a checkpoint is due once `pending` more journal bytes are
    /// written: the journals since the latest one would take
    /// `CHECKPOINT_CAPTURES` times the bytes of its capture.
    pub(crate) fn checkpoint_due(&self, pending: u64) -> bool {
        self.journal_bytes + pending >= CHECKPOINT_CAPTURES * self.capture_bytes
    }

    /// Adds a portion of a second. Its journals join the group held, which
    /// is written when the portion ends at a checkpoint, when the group
    /// reaches a page, or at once when the writer does not group.
    pub(crate) fn write_gop_part(&mut self, gop_index: u64, start_ns: u64, end_ns: u64,
                      sealed: Vec<SealedBeat>, checkpoint: Option<&State>) -> Result<bool> {
        if sealed.iter().all(|b| b.journal.is_empty()) {
            return Ok(false);
        }
        let span_id = self.span.as_ref().ok_or(Error::InvalidArg)?.span_id;
        let mut beats = [BeatRef::default(); BEATS_PER_GOP as usize];
        let at = self.group.len() as u64;
        for (slot, beat) in beats.iter_mut().zip(sealed) {
            if beat.journal.is_empty() {
                continue;
            }
            // A transaction gets its number when it is written, after the
            // sweep: one the sweep emptied never takes a number.
            let journal: Vec<Numbered> = beat
                .journal
                .into_iter()
                .map(|tx| {
                    self.ordinal += 1;
                    (self.ordinal, tx)
                })
                .collect();
            slot.event_count = journal.len() as u64;
            put_blob(&mut self.group, &encode_journal(&journal));
        }
        self.journal_bytes += self.group.len() as u64 - at;
        self.pending.push(PendingPart { span_id, gop_index, start_ns, end_ns, at, beats });
        if checkpoint.is_some() || !self.cfg.grouped || self.group.len() >= GROUP_PAGE_SIZE {
            self.flush_group(checkpoint)?;
        }
        Ok(true)
    }

    /// Writes the journals held as one group, then the capture when the last
    /// portion held ends at a checkpoint, then the portions' records: a
    /// record comes after everything it names (§16.1).
    pub(crate) fn flush_group(&mut self, checkpoint: Option<&State>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let level = self.cfg.zstd_level;
        let group = write_component(&mut self.io, &mut self.records, BEAT_GROUP, &self.group, level)?;
        self.group.clear();
        let right = match checkpoint {
            Some(state) => {
                let bytes = state.encode_anchor();
                (self.journal_bytes, self.capture_bytes) = (0, bytes.len() as u64);
                write_component(&mut self.io, &mut self.records, STATE_ANCHOR, &bytes, level)?
            }
            None => 0,
        };
        let parts = std::mem::take(&mut self.pending);
        let last = parts.len() - 1;
        for (index, part) in parts.into_iter().enumerate() {
            let right_anchor_offset = if index == last { right } else { 0 };
            let record = GopRecord { span_id: part.span_id, gop_index: part.gop_index, start_ns: part.start_ns,
                                     end_ns: part.end_ns, left_anchor_offset: self.anchor, right_anchor_offset,
                                     previous_group: self.previous_group, group_offset: group, group_at: part.at,
                                     beats: part.beats };
            let sequence = self.records.next_sequence;
            let at = self.records.append(&mut self.io, KIND_GOP, &record.encode())?;
            self.timeline.insert(&self.io, self.committed_end, Entry { key: (part.start_ns, sequence), target: at, aux: part.span_id })?;
            if right_anchor_offset != 0 {
                (self.anchor, self.previous_group) = (right, 0);
            } else {
                self.previous_group = at;
            }
        }
        Ok(())
    }
}

/// A portion of a second whose record waits for its group to be written.
pub(crate) struct PendingPart {
    span_id: u64,
    gop_index: u64,
    start_ns: u64,
    end_ns: u64,
    /// Where its journals begin in the group.
    at: u64,
    beats: [BeatRef; BEATS_PER_GOP as usize],
}
