//! §10 and §13.3: the reader. It opens an archive at its last commit and
//! gives the screen as it was at any moment.

use crate::btree::{Tree, TREE_CATALOG, TREE_SPATIAL_TIMELINE};
use crate::commit::{recover, recover_earlier, Commit, Recovered};
use crate::component::{ComponentReader, BEAT_GROUP, STATE_ANCHOR};
use crate::gop::{GopRecord, Numbered, RunRecord, SpanRecord, REPR_SPATIAL};
use crate::journal::decode_journal;
use crate::io::Storage;
use crate::record::{read_file_header, read_record, FILE_HEADER_LEN, KIND_GOP, KIND_RUN, KIND_SPAN};
use crate::reader_playhead::{beat_at, Playhead};
use crate::state::State;
use crate::btree::{OBJECT_RUN, OBJECT_SPAN};
use crate::checked::Touched;
use crate::{Error, Result};

/// Precision of a spatial seek during playback: the transaction at the
/// moment, the start of its beat, or the start of its portion of a second.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SeekTier {
    Journal,
    Beat,
    Anchor,
}

/// A playback position after commit recovery. Logical spans need a
/// viewport size from the caller before the reader can lay out the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub selected_ns: u64,
    pub run_id: u64,
    pub span_id: u64,
    pub representation: u8,
    pub gop_index: Option<u64>,
    pub beat: u32,
    pub events_applied: u32,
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

/// A screen the reader lends during playback (`playback_frame`). The reader
/// moves one working screen from moment to moment in place, and lends it
/// until its next call.
pub struct Frame<'a> {
    pub state: &'a State,
    /// False when this is the screen the previous frame lent, unchanged.
    pub changed: bool,
}

/// Where a seek landed. The screen stays where the reader keeps it: in the
/// playhead, or held when it is not played from a second.
pub(crate) struct Landing {
    pub span_id: u64,
    pub gop_index: Option<u64>,
    pub beat: u32,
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
    pub(crate) line_leaf: crate::btree::LeafCache,
    playhead: Option<Playhead>,
    /// A screen not played from a second: a span's first screen, or a
    /// logical viewport. Its generation tells one held screen from another.
    held: Option<(State, u64)>,
    /// Where the last landing left its screen, and which screen the last
    /// frame lent, as (generation, revision).
    landed: Option<bool>,
    lent: Option<(u64, u64)>,
    generations: u64,
}

impl<S: Storage> Reader<S> {
    pub fn open(io: S) -> Result<Reader<S>> {
        read_file_header(&io)?;
        let mut reader = Reader { io, end: FILE_HEADER_LEN, commit: Commit::default(), commit_offset: 0,
                                  latest_seen_end: FILE_HEADER_LEN, components: ComponentReader::default(), line_leaf: Default::default(), playhead: None,
                                  held: None, landed: None, lent: None, generations: 0 };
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
        (self.playhead, self.held, self.landed) = (None, None, None);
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

    /// Select the span at the playhead. A gap holds the preceding screen.
    /// After recovery the caller must check the selected run and time.
    pub fn position(&mut self, target_ns: u64, tier: SeekTier) -> Result<Position> {
        self.seek_with_recovery(target_ns, |reader, at| {
            let span = reader.span_at_or_before(at)?;
            let mut pos = Position { selected_ns: at, run_id: span.run_id, span_id: span.span_id,
                representation: span.representation, gop_index: None, beat: 0, events_applied: 0 };
            if span.representation == REPR_SPATIAL {
                let landing = reader.place(at.min(span.end_ns), tier)?;
                pos.span_id = landing.span_id;
                pos.gop_index = landing.gop_index;
                pos.beat = landing.beat;
                pos.events_applied = landing.events_applied;
            }
            Ok(pos)
        })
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

    /// The journal of one beat of a second: every transaction, in order.
    /// `gop_offset` is where the second's record is.
    pub fn journal(&mut self, gop: &GopRecord, gop_offset: u64, beat: u32) -> Result<Vec<Numbered>> {
        let slot = gop.beats.get(beat as usize).ok_or(Error::InvalidArg)?;
        if slot.event_count == 0 {
            return Ok(Vec::new());
        }
        // §12.3: the portion's journals start at `group_at`, one blob for
        // each beat that has one, in beat order.
        let group = self.components.read(&self.io, gop.group_offset, gop_offset, BEAT_GROUP)?;
        let mut r = crate::wire::Reader::new(group.get(gop.group_at as usize..).ok_or(Error::Corrupt)?);
        for _ in gop.active(0..beat as usize) {
            r.blob()?;
        }
        let journal = decode_journal(r.blob()?)?;
        if journal.len() as u64 != slot.event_count {
            return Err(Error::Corrupt);
        }
        Ok(journal)
    }

    /// Moves `state` across one beat: forward applies its journal, back
    /// undoes it, last transaction first.
    /// Plays one beat's journal forward or back, noting in `touched` what it
    /// touched for the caller to check (A16).
    pub(crate) fn step(&mut self, state: &mut State, touched: &mut Touched, gop: &GopRecord, gop_offset: u64, beat: u32,
                       forward: bool) -> Result<()> {
        let journal = self.journal(gop, gop_offset, beat)?;
        let corrupt = |_| Error::Corrupt;
        if forward {
            journal.iter().try_for_each(|(_, tx)| touched.play(tx, state, true)).map_err(corrupt)
        } else {
            journal.iter().rev().try_for_each(|(_, tx)| touched.play(tx, state, false)).map_err(corrupt)
        }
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

    /// The spatial screen or the reflowed logical viewport at a moment, as
    /// a copy. `playback_frame` lends it instead.
    pub fn playback_viewport(&mut self, time_ns: u64, cols: u32, rows: u32) -> Result<State> {
        Ok(self.playback_frame(time_ns, cols, rows)?.state.clone())
    }

    /// The spatial screen or the reflowed logical viewport at a moment,
    /// lent until the next call (A16). Playing on from the last frame
    /// changes the reader's working screen in place, so a frame costs the
    /// changes between the two moments and copies nothing.
    pub fn playback_frame(&mut self, time_ns: u64, cols: u32, rows: u32) -> Result<Frame<'_>> {
        self.seek_with_recovery(time_ns, |reader, at| {
            let span = reader.span_at_or_before(at)?;
            if span.representation == REPR_SPATIAL {
                reader.place(at.min(span.end_ns), SeekTier::Journal).map(drop)
            } else {
                let viewport = reader.layout_viewport(0, 0, cols, rows, Some(at))?;
                reader.hold(viewport);
                Ok(())
            }
        })?;
        let id = self.landed_screen().ok_or(Error::NotFound)?.1;
        let changed = self.lent.replace(id) != Some(id);
        Ok(Frame { state: self.landed_screen().ok_or(Error::NotFound)?.0, changed })
    }

    /// The screen the last seek landed on, and which one it is.
    pub(crate) fn landed_screen(&self) -> Option<(&State, (u64, u64))> {
        match self.landed? {
            true => self.held.as_ref().map(|(state, generation)| (state, (*generation, 0))),
            false => self.playhead.as_ref().map(Playhead::screen),
        }
    }

    /// Keeps `state` as the landed screen, as the same screen as before when
    /// nothing in it changed.
    fn hold(&mut self, state: State) {
        if self.held.as_ref().is_none_or(|(held, _)| *held != state) {
            self.held = Some((state, self.next_generation()));
        }
        self.landed = Some(true);
    }

    pub(crate) fn next_generation(&mut self) -> u64 {
        self.generations += 1;
        self.generations
    }

    /// The screen at `time_ns` (§13.3, then §10.1 and §10.2).
    pub fn seek_time(&mut self, time_ns: u64) -> Result<Seek> {
        self.seek_tier(time_ns, SeekTier::Journal)
    }

    pub fn seek_tier(&mut self, time_ns: u64, tier: SeekTier) -> Result<Seek> {
        self.seek_with_recovery(time_ns, |reader, at| reader.seek_tier_once(at, tier))
    }

    pub(crate) fn seek_tier_once(&mut self, time_ns: u64, tier: SeekTier) -> Result<Seek> {
        let landing = self.place(time_ns, tier)?;
        let state = self.landed_screen().ok_or(Error::NotFound)?.0.clone();
        Ok(Seek { state, span_id: landing.span_id, gop_index: landing.gop_index, beat: landing.beat,
                  events_applied: landing.events_applied })
    }

    /// Moves the reader's screen to `time_ns` and says where it landed.
    pub(crate) fn place(&mut self, time_ns: u64, tier: SeekTier) -> Result<Landing> {
        self.landed = None;
        let mut kept = self.playhead.take();
        if let Some(playhead) = kept.as_mut() {
            if playhead.contains(time_ns) {
                let landing = playhead.seek(self, time_ns, tier)?;
                (self.playhead, self.landed) = (kept, Some(false));
                return Ok(landing);
            }
        }
        let Some((gop, at, span)) = self.gop_at(time_ns)? else {
            // Before the span's first written second: the screen it opened with.
            let span_id = self.timeline().floor(&self.io, self.end, (time_ns, u64::MAX))?.ok_or(Error::NotFound)?.aux;
            let span = self.span(span_id)?;
            let state = self.capture(span.initial_state_offset, self.end)?;
            self.hold(state);
            return Ok(Landing { span_id, gop_index: None, beat: 0, events_applied: 0 });
        };
        if time_ns == span.start_ns {
            let state = self.capture(span.initial_state_offset, self.end)?;
            self.hold(state);
            return Ok(Landing { span_id: span.span_id, gop_index: Some(0), beat: 0, events_applied: 0 });
        }
        // The screen of the portion played last, carried into this one when
        // it is the next or the one before; rebuilt from a checkpoint when not.
        let carried = match kept {
            Some(playhead) => playhead.carry(self, gop, at)?,
            None => None,
        };
        let after = time_ns >= gop.end_ns;
        let mut playhead = match carried {
            Some(playhead) => playhead,
            None => {
                let beat = if after { gop.beat_count() } else { beat_at(&gop, time_ns, tier) };
                Playhead::open(self, gop, at, span.start_ns, beat)?
            }
        };
        debug_assert_eq!(playhead.offset(), at);
        // After this portion, with nothing written since: seconds in which
        // nothing was recorded have no record (amendment A6), so the screen
        // is as this portion left it.
        let landing = if after { playhead.at_end(self)? } else { playhead.seek(self, time_ns, tier)? };
        (self.playhead, self.landed) = (Some(playhead), Some(false));
        Ok(landing)
    }
}
