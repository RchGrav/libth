//! §9, §12.4 and §14: the writer. It joins the pieces: a run, a spatial span
//! inside it, the seconds the recorder seals, and the commits that make
//! them reachable.
//!
//! Logical text (§7) is in `lines.rs`: a span is spatial or logical.

use crate::beats::{SealedBeat, SealedGop, SpanRecorder, DEFAULT_SEAL_DELAY_NS};
use crate::btree::{Entry, Tree, TreeWriter, TREE_CATALOG, TREE_SPATIAL_TIMELINE};
use crate::commit::{recover, write_commit, Commit};
use crate::component::{write_beat_component, write_component, BEAT_JOURNAL, BEAT_PATCH, STATE_ANCHOR};
use crate::gop::{encode_journal, encode_patch, BeatRef, GopRecord, Numbered, RunRecord, SpanRecord, REPR_SPATIAL, STILL_OPEN};
use crate::io::Storage;
use crate::lines::LineBook;
use crate::record::{read_file_header, write_file_header, RecordWriter, FILE_HEADER_LEN, KIND_GOP, KIND_RUN, KIND_SPAN};
use crate::state::State;
use crate::txn::{Transaction, EVENT_RESIZE};
use crate::{Error, Result, BEATS_PER_GOP, BEAT_NS, SECOND_NS};

/// The catalog's kinds of object (§13.2).
pub const OBJECT_RUN: u64 = 1;
pub const OBJECT_SPAN: u64 = 2;

pub struct WriterConfig {
    /// Names a new archive. An archive that exists keeps the one it has.
    pub session_id: [u8; 16],
    /// zstd level, 1 to 22.
    pub zstd_level: i32,
    /// Amendment A2: how long after a second ends it is sealed and written.
    pub seal_delay_ns: u64,
    /// Minimum seconds between checkpoints triggered by screen changes.
    pub keyframe_seconds: u32,
}

impl Default for WriterConfig {
    fn default() -> Self {
        // Level 3 is zstd's own default: quick, and most of the gain.
        WriterConfig { session_id: [0; 16], zstd_level: 3, seal_delay_ns: DEFAULT_SEAL_DELAY_NS, keyframe_seconds: 1 }
    }
}

pub struct Writer<S: Storage> {
    pub(crate) io: S,
    pub(crate) cfg: WriterConfig,
    pub(crate) records: RecordWriter,
    pub(crate) catalog: TreeWriter,
    pub(crate) timeline: TreeWriter,
    pub(crate) committed: Commit,
    pub(crate) commit_offset: u64,
    pub(crate) committed_end: u64,
    /// The number of the last transaction written (§3.4).
    pub(crate) ordinal: u64,
    /// Everything up to this moment is written, though perhaps not yet
    /// committed.
    pub(crate) through_ns: u64,
    pub(crate) next_run: u64,
    pub(crate) next_span: u64,
    pub(crate) run: Option<RunRecord>,
    /// The open span, its recorder, and its most recent checkpoint.
    pub(crate) span: Option<SpanRecord>,
    pub(crate) recorder: Option<SpanRecorder>,
    anchor: u64,
    checkpoint_beat: u64,
    previous_patch_group: u64,
    pub(crate) last_ns: u64,
    /// Logical lines (§7): those still held, and the versions to write.
    pub(crate) book: LineBook,
}

impl<S: Storage> Writer<S> {
    /// Opens the archive in `io`, starting a new one when `io` is empty.
    /// What an earlier writer wrote and never committed is cut off (§14.3).
    pub fn open(mut io: S, cfg: WriterConfig) -> Result<Writer<S>> {
        if !matches!(cfg.keyframe_seconds, 1 | 2 | 4 | 8 | 16) {
            return Err(Error::InvalidArg);
        }
        let initial_size = io.size()?;
        if initial_size < FILE_HEADER_LEN {
            if initial_size > 0 {
                io.truncate(0)?;
            }
            write_file_header(&mut io, &cfg.session_id)?;
        }
        read_file_header(&io)?;
        let found = recover(&io)?;
        let committed_end = found.map_or(FILE_HEADER_LEN, |f| f.committed_end);
        if io.size()? > committed_end {
            io.truncate(committed_end)?;
        }
        let committed = found.map(|f| f.commit).unwrap_or_default();
        let catalog = TreeWriter::open(TREE_CATALOG, committed.catalog_root);
        // The last id of each kind is the last key of that kind.
        let last = |kind: u64| -> Result<u64> {
            Ok(catalog.tree().floor(&io, committed_end, (kind, u64::MAX))?.filter(|e| e.key.0 == kind).map_or(0, |e| e.key.1))
        };
        let (last_run, last_span) = (last(OBJECT_RUN)?, last(OBJECT_SPAN)?);
        let (next_run, next_span) = (last_run + 1, last_span + 1);
        let book = LineBook::open(&io, committed_end, &committed)?;
        let mut w = Writer {
            book,
            records: RecordWriter::new(found.map_or(1, |f| f.next_sequence)),
            timeline: TreeWriter::open(TREE_SPATIAL_TIMELINE, committed.spatial_timeline_root),
            catalog,
            commit_offset: found.map_or(0, |f| f.commit_offset),
            committed_end,
            ordinal: committed.last_observation_ordinal,
            through_ns: committed.committed_through_ns,
            last_ns: committed.committed_through_ns,
            committed,
            next_run,
            next_span,
            run: None,
            span: None,
            recorder: None,
            anchor: 0,
            checkpoint_beat: 0,
            previous_patch_group: 0,
            io,
            cfg,
        };
        w.close_interrupted(last_run, last_span)?;
        Ok(w)
    }

    pub(crate) fn set_keyframe_seconds(&mut self, seconds: u32) -> Result<()> {
        if self.span.is_some() || !matches!(seconds, 1 | 2 | 4 | 8 | 16) {
            return Err(Error::InvalidArg);
        }
        self.cfg.keyframe_seconds = seconds;
        Ok(())
    }

    /// Closes a run or span an earlier crashed writer left open (§3.2, §3.3).
    fn close_interrupted(&mut self, last_run: u64, last_span: u64) -> Result<()> {
        let mut dirty = false;
        if last_span > 0 {
            if let Some(e) = self.catalog.tree().get(&self.io, self.committed_end, (OBJECT_SPAN, last_span))? {
                let (_, payload) = crate::record::read_record(&self.io, e.target, self.committed_end)?;
                let mut span = SpanRecord::decode(&payload)?;
                if span.end_ns == STILL_OPEN {
                    span.end_ns = self.through_ns.max(span.start_ns);
                    self.through_ns = span.end_ns;
                    self.last_ns = self.last_ns.max(span.end_ns);
                    let at = self.records.append(&mut self.io, KIND_SPAN, &span.encode())?;
                    self.catalog.insert(&self.io, self.committed_end, Entry { key: (OBJECT_SPAN, span.span_id), target: at, aux: 0 })?;
                    dirty = true;
                }
            }
        }
        if last_run > 0 {
            if let Some(e) = self.catalog.tree().get(&self.io, self.committed_end, (OBJECT_RUN, last_run))? {
                let (_, payload) = crate::record::read_record(&self.io, e.target, self.committed_end)?;
                let mut run = RunRecord::decode(&payload)?;
                if run.end_ns == STILL_OPEN {
                    run.end_ns = self.through_ns.max(run.start_ns);
                    run.exit_kind = 3; // TH_EXIT_UNKNOWN
                    self.through_ns = run.end_ns;
                    self.last_ns = self.last_ns.max(run.end_ns);
                    self.put_run(&run)?;
                    dirty = true;
                }
            }
        }
        if dirty {
            self.commit()?;
        }
        Ok(())
    }

    pub(crate) fn at(&mut self, time_ns: u64) -> Result<()> {
        if time_ns < self.last_ns || time_ns == STILL_OPEN {
            return Err(Error::InvalidArg); // §3.4: time does not go back
        }
        self.last_ns = time_ns;
        Ok(())
    }

    fn put_run(&mut self, run: &RunRecord) -> Result<()> {
        let at = self.records.append(&mut self.io, KIND_RUN, &run.encode())?;
        self.catalog.insert(&self.io, self.committed_end, Entry { key: (OBJECT_RUN, run.run_id), target: at, aux: 0 })
    }

    /// One execution of the process begins (§3.2).
    pub fn begin_run(&mut self, time_ns: u64, transport: u8, terminal_model: &[u8]) -> Result<u64> {
        if self.run.is_some() || transport > 1 {
            return Err(Error::InvalidArg);
        }
        self.at(time_ns)?;
        let run = RunRecord { run_id: self.next_run, start_ns: time_ns, end_ns: STILL_OPEN, transport, exit_kind: 0, exit_value: 0, terminal_model: terminal_model.to_vec() };
        self.put_run(&run)?;
        self.through_ns = self.through_ns.max(time_ns);
        self.next_run += 1;
        self.run = Some(run.clone());
        Ok(run.run_id)
    }

    /// A stretch recorded as screens begins, from `initial` (§12.4).
    pub fn begin_spatial_span(&mut self, time_ns: u64, initial: State) -> Result<u64> {
        let run_id = self.run.as_ref().ok_or(Error::InvalidArg)?.run_id;
        if self.span.is_some() {
            return Err(Error::InvalidArg);
        }
        self.at(time_ns)?;
        let recorder = SpanRecorder::new(time_ns, initial, self.cfg.seal_delay_ns)?.skip_idle();
        let bytes = recorder.state().encode_anchor();
        let anchor = write_component(&mut self.io, &mut self.records, STATE_ANCHOR, &bytes, None, self.cfg.zstd_level)?;
        let record = SpanRecord { span_id: self.next_span, run_id, start_ns: time_ns, end_ns: STILL_OPEN, representation: REPR_SPATIAL, initial_state_offset: anchor };
        let sequence = self.records.next_sequence;
        let at = self.records.append(&mut self.io, KIND_SPAN, &record.encode())?;
        self.catalog.insert(&self.io, self.committed_end, Entry { key: (OBJECT_SPAN, record.span_id), target: at, aux: 0 })?;
        self.timeline.insert(&self.io, self.committed_end, Entry { key: (time_ns, sequence), target: at, aux: record.span_id })?;
        self.through_ns = self.through_ns.max(time_ns);
        self.next_span += 1;
        (self.span, self.recorder, self.anchor) = (Some(record), Some(recorder), anchor);
        self.checkpoint_beat = 0;
        self.previous_patch_group = 0;
        Ok(record.span_id)
    }

    /// The screen as the open span has it now.
    pub fn state(&self) -> Option<&State> {
        self.recorder.as_ref().map(|r| r.state())
    }

    pub fn record_transaction(&mut self, time_ns: u64, tx: &Transaction) -> Result<()> {
        if self.recorder.is_none() {
            return Err(Error::InvalidArg);
        }
        self.at(time_ns)?;
        self.recorder.as_mut().unwrap().record(time_ns, tx)?;
        self.seal_due(time_ns)
    }

    /// Tells the writer the time. Call it when the screen is still, too:
    /// seconds are sealed and written as time passes, not as changes come.
    pub fn advance_time(&mut self, time_ns: u64) -> Result<()> {
        self.at(time_ns)?;
        self.seal_due(time_ns)
    }

    /// Publishes elapsed idle time without adding a screen capture.
    pub fn publish_idle_time(&mut self, time_ns: u64) -> Result<()> {
        let start_ns = self.span.as_ref().ok_or(Error::InvalidArg)?.start_ns;
        self.advance_time(time_ns)?;
        if self.recorder.as_ref().is_some_and(SpanRecorder::has_pending) {
            return Ok(());
        }
        // Later events can still fill the current second. Publish up to its start.
        let through_ns = time_ns - (time_ns - start_ns) % SECOND_NS;
        if through_ns > self.committed.committed_through_ns {
            self.through_ns = self.through_ns.max(through_ns);
            self.commit()?;
        }
        Ok(())
    }

    fn seal_due(&mut self, time_ns: u64) -> Result<()> {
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

    fn write_gop(&mut self, mut gop: SealedGop) -> Result<bool> {
        self.through_ns = gop.end_ns;
        let interval = u64::from(self.cfg.keyframe_seconds * BEATS_PER_GOP);
        let mut first_beat = 0;
        let mut checkpoint_state = None;
        let mut wrote = false;
        while !gop.beats.is_empty() {
            let absolute = gop.gop_index * u64::from(BEATS_PER_GOP) + first_beat;
            let checkpoint = gop.beats.iter().enumerate().position(|(i, beat)| {
                beat.journal.iter().any(|tx| tx.event_kind == EVENT_RESIZE)
                    || (!beat.patch.is_empty() && absolute + i as u64 + 1 - self.checkpoint_beat >= interval)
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

    fn write_gop_part(&mut self, gop_index: u64, start_ns: u64, end_ns: u64,
                      sealed: Vec<SealedBeat>, checkpoint: Option<&State>) -> Result<bool> {
        if sealed.iter().all(|b| b.journal.is_empty()) {
            return Ok(false);
        }
        let span_id = self.span.as_ref().ok_or(Error::InvalidArg)?.span_id;
        let level = self.cfg.zstd_level;
        let right_offset = if let Some(state) = checkpoint {
            write_component(&mut self.io, &mut self.records, STATE_ANCHOR, &state.encode_anchor(), None, level)?
        } else { 0 };
        let mut beats = [BeatRef::default(); BEATS_PER_GOP as usize];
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
            slot.journal_offset = write_beat_component(&mut self.io, &mut self.records, BEAT_JOURNAL, &encode_journal(&journal), level)?;
            if !beat.patch.is_empty() {
                slot.patch_offset = write_beat_component(&mut self.io, &mut self.records, BEAT_PATCH, &encode_patch(&beat.patch), level)?;
            }
        }
        let record = GopRecord { span_id, gop_index, start_ns, end_ns, left_anchor_offset: self.anchor,
                                 right_anchor_offset: right_offset,
                                 previous_patch_group: self.previous_patch_group, beats };
        let sequence = self.records.next_sequence;
        let at = self.records.append(&mut self.io, KIND_GOP, &record.encode())?;
        self.timeline.insert(&self.io, self.committed_end, Entry { key: (start_ns, sequence), target: at, aux: record.span_id })?;
        if checkpoint.is_some() {
            self.anchor = right_offset;
            self.previous_patch_group = 0;
        } else if beats.iter().any(|beat| beat.patch_offset != 0) {
            self.previous_patch_group = at;
        }
        Ok(true)
    }

    /// The span ends: its open seconds are sealed and written, the last one
    /// cut to the span (§9.3), and its record gets its end.
    pub fn end_span(&mut self, time_ns: u64) -> Result<()> {
        if self.span.is_none() {
            return Err(Error::InvalidArg);
        }
        self.at(time_ns)?;
        // A logical span has no seconds: its lines are written by the commit.
        if let Some(recorder) = self.recorder.take() {
            for gop in recorder.end(time_ns)? {
                self.write_gop(gop)?;
            }
        }
        let mut record = self.span.take().ok_or(Error::InvalidArg)?;
        record.end_ns = time_ns;
        // §12.4: the ended record goes in the catalog only. The timeline
        // keeps pointing at the first record, which sorts before second 0.
        let at = self.records.append(&mut self.io, KIND_SPAN, &record.encode())?;
        self.catalog.insert(&self.io, self.committed_end, Entry { key: (OBJECT_SPAN, record.span_id), target: at, aux: 0 })?;
        self.through_ns = time_ns;
        self.commit()
    }

    pub fn end_run(&mut self, time_ns: u64, exit_kind: u8, exit_value: i32) -> Result<()> {
        if self.span.is_some() || self.run.is_none() || exit_kind == 0 || exit_kind > 3 {
            return Err(Error::InvalidArg);
        }
        self.at(time_ns)?;
        self.end_open_lines(time_ns);
        let mut run = self.run.take().unwrap();
        (run.end_ns, run.exit_kind, run.exit_value) = (time_ns, exit_kind, exit_value);
        self.put_run(&run)?;
        self.through_ns = time_ns;
        self.commit()
    }

    /// §14: makes everything written so far reachable. Nothing is, before.
    pub fn commit(&mut self) -> Result<()> {
        self.flush_lines()?;
        // In a logical span every line is written by now: the archive is
        // whole up to the last moment the writer was told.
        if self.span.as_ref().is_some_and(|s| s.representation == crate::gop::REPR_LOGICAL) {
            self.through_ns = self.through_ns.max(self.last_ns);
        }
        let catalog_root = self.catalog.flush(&mut self.io, &mut self.records)?;
        let spatial_timeline_root = self.timeline.flush(&mut self.io, &mut self.records)?;
        let logical_line_root = self.book.logical.flush(&mut self.io, &mut self.records)?;
        let text_timeline_root = self.book.text.flush(&mut self.io, &mut self.records)?;
        let commit = Commit {
            previous_commit_offset: self.commit_offset,
            catalog_root,
            spatial_timeline_root,
            logical_line_root,
            text_timeline_root,
            committed_through_ns: self.through_ns,
            last_observation_ordinal: self.ordinal,
        };
        let (commit_offset, committed_end) = write_commit(&mut self.io, &mut self.records, &commit)?;
        self.io.flush()?;
        self.catalog.settle(catalog_root);
        self.timeline.settle(spatial_timeline_root);
        self.book.logical.settle(logical_line_root);
        self.book.text.settle(text_timeline_root);
        (self.commit_offset, self.committed_end, self.committed) = (commit_offset, committed_end, commit);
        Ok(())
    }

    /// Asks the storage to make what is committed survive a power loss.
    pub fn sync(&mut self) -> Result<()> {
        self.io.sync()
    }

    pub fn catalog(&self) -> Tree {
        Tree { kind: TREE_CATALOG, root: self.committed.catalog_root }
    }

    pub fn storage(&self) -> &S {
        &self.io
    }

    pub fn into_storage(self) -> S {
        self.io
    }
}
