//! §10 and §13.3: the reader. It opens an archive at its last commit and
//! gives the screen as it was at any moment.

use crate::btree::{Tree, TREE_CATALOG, TREE_SPATIAL_TIMELINE};
use crate::change::Change;
use crate::commit::{recover, recover_earlier, Commit, Recovered};
use crate::component::{ComponentReader, BEAT_JOURNAL, BEAT_PATCH, STATE_ANCHOR};
use crate::gop::{decode_journal, decode_patch, GopRecord, Numbered, RunRecord, SpanRecord, REPR_SPATIAL};
use crate::io::Storage;
use crate::record::{read_file_header, read_record, FILE_HEADER_LEN, KIND_GOP, KIND_RUN, KIND_SPAN};
use crate::reader_playhead::Playhead;
use crate::state::State;
use crate::btree::{OBJECT_RUN, OBJECT_SPAN};
use crate::{Error, Result};

/// Where a seek landed.
/// Precision of a spatial seek during playback.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SeekTier {
    Journal,
    Patch,
    Anchor,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Seek {
    /// The screen at the moment asked for.
    pub state: State,
    pub span_id: u64,
    /// The second it fell in, or `None` before the span's first second was
    /// written.
    pub gop_index: Option<u64>,
    pub beat: u32,
    /// How many of that beat's transactions had happened by then.
    pub events_applied: u32,
}

pub struct Reader<S: Storage> {
    pub(crate) io: S,
    /// Bytes past this were never committed, and are not read.
    pub(crate) end: u64,
    pub(crate) commit: Commit,
    commit_offset: u64,
    latest_seen_end: u64,
    pub(crate) components: ComponentReader,
    playhead: Option<Playhead>,
}

impl<S: Storage> Reader<S> {
    pub fn open(io: S) -> Result<Reader<S>> {
        read_file_header(&io)?;
        let mut reader = Reader { io, end: FILE_HEADER_LEN, commit: Commit::default(), commit_offset: 0,
                                  latest_seen_end: FILE_HEADER_LEN, components: ComponentReader::default(), playhead: None };
        reader.refresh()?;
        Ok(reader)
    }

    /// Looks again for the last commit: how a reader in another process
    /// sees what a live writer has added.
    pub fn refresh(&mut self) -> Result<()> {
        if let Some(found) = recover(&self.io)?.filter(|f| f.committed_end > self.latest_seen_end) {
            self.latest_seen_end = found.committed_end;
            self.use_commit(found);
        }
        Ok(())
    }

    fn use_commit(&mut self, found: Recovered) {
        self.playhead = None;
        (self.end, self.commit_offset, self.commit) = (found.committed_end, found.commit_offset, found.commit);
    }

    pub(crate) fn seek_with_recovery<T>(&mut self, mut time_ns: u64, mut read: impl FnMut(&mut Self, u64) -> Result<T>) -> Result<T> {
        if self.end < self.latest_seen_end {
            time_ns = time_ns.min(self.commit.committed_through_ns);
        }
        loop {
            match read(self, time_ns) {
                Err(Error::Corrupt) if self.commit_offset != 0 => {
                    let Some(previous) = recover_earlier(&self.io, self.commit_offset, self.commit.previous_commit_offset)? else {
                        return Err(Error::Corrupt);
                    };
                    self.components.forget();
                    self.use_commit(previous);
                    time_ns = time_ns.min(self.commit.committed_through_ns);
                }
                answer => return answer,
            }
        }
    }

    /// Everything up to this moment is in the archive.
    pub fn committed_through_ns(&self) -> u64 {
        self.commit.committed_through_ns
    }

    fn catalog(&self) -> Tree {
        Tree { kind: TREE_CATALOG, root: self.commit.catalog_root }
    }

    pub(crate) fn catalog_entry(&self, object: u64, id: u64) -> Result<Option<crate::btree::Entry>> {
        self.catalog().get(&self.io, self.end, (object, id))
    }

    pub(crate) fn timeline(&self) -> Tree {
        Tree { kind: TREE_SPATIAL_TIMELINE, root: self.commit.spatial_timeline_root }
    }

    /// The record the catalog names for an object, checked to be of `kind`.
    fn object(&self, object: u64, id: u64, kind: u16) -> Result<Vec<u8>> {
        let entry = self.catalog().get(&self.io, self.end, (object, id))?.ok_or(Error::NotFound)?;
        let (header, payload) = read_record(&self.io, entry.target, self.end)?;
        if header.kind != kind {
            return Err(Error::Corrupt);
        }
        Ok(payload)
    }

    pub fn run(&self, run_id: u64) -> Result<RunRecord> {
        let run = RunRecord::decode(&self.object(OBJECT_RUN, run_id, KIND_RUN)?)?;
        if run.run_id != run_id {
            return Err(Error::Corrupt);
        }
        Ok(run)
    }

    /// Runs have consecutive IDs from one. The last committed ID is the count.
    pub fn committed_run_count(&self) -> Result<u64> {
        Ok(self.catalog().floor(&self.io, self.end, (OBJECT_RUN, u64::MAX))?
            .filter(|entry| entry.key.0 == OBJECT_RUN)
            .map_or(0, |entry| entry.key.1))
    }

    pub fn span(&self, span_id: u64) -> Result<SpanRecord> {
        let span = SpanRecord::decode(&self.object(OBJECT_SPAN, span_id, KIND_SPAN)?)?;
        if span.span_id != span_id {
            return Err(Error::Corrupt);
        }
        Ok(span)
    }

    pub(crate) fn capture(&mut self, offset: u64, named_by: u64) -> Result<State> {
        State::decode_anchor(&self.components.read(&self.io, offset, named_by, STATE_ANCHOR)?)
    }

    pub(crate) fn patch(&mut self, offset: u64, named_by: u64) -> Result<Vec<Change>> {
        decode_patch(&self.components.read(&self.io, offset, named_by, BEAT_PATCH)?)
    }

    /// The journal of one beat of a second: every transaction, in order.
    /// `gop_offset` is where the second's record is.
    pub fn journal(&mut self, gop: &GopRecord, gop_offset: u64, beat: u32) -> Result<Vec<Numbered>> {
        let slot = gop.beats.get(beat as usize).ok_or(Error::InvalidArg)?;
        if slot.journal_offset == 0 {
            return Ok(Vec::new());
        }
        let journal = decode_journal(&self.components.read(&self.io, slot.journal_offset, gop_offset, BEAT_JOURNAL)?)?;
        if journal.len() as u64 != slot.event_count {
            return Err(Error::Corrupt);
        }
        Ok(journal)
    }

    /// The second that holds `time_ns`, or the last one written before it,
    /// with where its record is. `None` when the span had written no second
    /// by then.
    pub fn gop_at(&mut self, time_ns: u64) -> Result<Option<(GopRecord, u64, SpanRecord)>> {
        let Some(entry) = self.timeline().floor(&self.io, self.end, (time_ns, u64::MAX))? else { return Err(Error::NotFound) };
        // The catalog has the span's record of authority: the one with its
        // end, once it has ended (§13.3).
        let span = self.span(entry.aux)?;
        if span.representation != REPR_SPATIAL || time_ns > span.end_ns {
            return Err(Error::NotFound); // no screen was being recorded then
        }
        let (header, payload) = read_record(&self.io, entry.target, self.end)?;
        match header.kind {
            KIND_SPAN => Ok(None),
            KIND_GOP => {
                let gop = GopRecord::decode(&payload)?;
                let elapsed = gop.start_ns.checked_sub(span.start_ns).ok_or(Error::Corrupt)?;
                let second_left = crate::SECOND_NS - elapsed % crate::SECOND_NS;
                // A zero-duration span can hold changes at its sole instant.
                let end = if span.start_ns == span.end_ns {
                    span.end_ns.saturating_add(1)
                } else {
                    span.end_ns
                };
                if gop.span_id != span.span_id
                    || gop.start_ns != entry.key.0
                    || gop.end_ns > end
                    || elapsed % crate::BEAT_NS != 0
                    || elapsed / crate::SECOND_NS != gop.gop_index
                    || gop.end_ns - gop.start_ns > second_left
                {
                    return Err(Error::Corrupt);
                }
                Ok(Some((gop, entry.target, span)))
            }
            _ => Err(Error::Corrupt),
        }
    }

    /// The spatial screen or the reflowed logical viewport at a moment.
    pub fn playback_viewport(&mut self, time_ns: u64, cols: u32, rows: u32) -> Result<State> {
        self.seek_with_recovery(time_ns, |reader, at| {
            let span = reader.span_at_or_before(at)?;
            if span.representation == REPR_SPATIAL {
                Ok(reader.seek_tier_once(at.min(span.end_ns), SeekTier::Journal)?.state)
            } else {
                reader.layout_viewport(0, 0, cols, rows, Some(at))
            }
        })
    }

    /// The screen at `time_ns` (§13.3, then §10.1 and §10.2).
    pub fn seek_time(&mut self, time_ns: u64) -> Result<Seek> {
        self.seek_tier(time_ns, SeekTier::Journal)
    }

    pub fn seek_tier(&mut self, time_ns: u64, tier: SeekTier) -> Result<Seek> {
        self.seek_with_recovery(time_ns, |reader, at| reader.seek_tier_once(at, tier))
    }

    pub(crate) fn seek_tier_once(&mut self, time_ns: u64, tier: SeekTier) -> Result<Seek> {
        if let Some(mut playhead) = self.playhead.take() {
            if playhead.contains(time_ns) {
                let seek = playhead.seek(self, time_ns, tier)?;
                self.playhead = Some(playhead);
                return Ok(seek);
            }
        }
        let Some((gop, at, span)) = self.gop_at(time_ns)? else {
            // Before the span's first written second: the screen it opened with.
            let span_id = self.timeline().floor(&self.io, self.end, (time_ns, u64::MAX))?.ok_or(Error::NotFound)?.aux;
            let span = self.span(span_id)?;
            let state = self.capture(span.initial_state_offset, self.end)?;
            return Ok(Seek { state, span_id, gop_index: None, beat: 0, events_applied: 0 });
        };
        if time_ns == span.start_ns {
            let state = self.capture(span.initial_state_offset, self.end)?;
            return Ok(Seek { state, span_id: span.span_id, gop_index: Some(0), beat: 0, events_applied: 0 });
        }
        let beats = gop.beat_count();
        if time_ns >= gop.end_ns {
            // After this second, with nothing written since: seconds in
            // which nothing was recorded have no record (amendment A6), so
            // the screen is as this second left it.
            let state = self.boundary(&gop, at, beats)?;
            return Ok(Seek { state, span_id: span.span_id, gop_index: Some(gop.gop_index),
                             beat: gop.beat_in_second(span.start_ns, beats), events_applied: 0 });
        }
        let mut playhead = Playhead::open(self, gop, at, span.start_ns, time_ns, tier)?;
        let seek = playhead.seek(self, time_ns, tier)?;
        self.playhead = Some(playhead);
        Ok(seek)
    }
}
