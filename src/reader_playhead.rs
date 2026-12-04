//! Reuse the screen during playback: within a second by stepping beats, and
//! into the second before or after by carrying the screen across, so only a
//! jump rebuilds it from a checkpoint. Switch tiers by moving to the
//! requested beat boundary before applying any journal events. The screen
//! changes in place and is lent, not copied (A16).

use crate::checked::Touched;
use crate::gop::{GopRecord, Numbered};
use crate::io::Storage;
use crate::reader::{Landing, Reader, SeekTier};
use crate::state::State;
use crate::{Error, Result, BEAT_NS};

pub(crate) struct Playhead {
    gop: GopRecord,
    offset: u64,
    span_start: u64,
    state: State,
    beat: u32,
    journal: Option<Vec<Numbered>>,
    event_count: usize,
    /// Which screen this is: a new playhead's screen is a new generation,
    /// and each change to it a new revision.
    generation: u64,
    revision: u64,
    /// What has changed since the screen was last checked (A16).
    touched: Touched,
}

pub(crate) fn beat_at(gop: &GopRecord, time_ns: u64, tier: SeekTier) -> u32 {
    if tier == SeekTier::Anchor { 0 } else { ((time_ns - gop.start_ns) / BEAT_NS) as u32 }
}

impl Playhead {
    pub(crate) fn open<S: Storage>(reader: &mut Reader<S>, gop: GopRecord, offset: u64, span_start: u64, beat: u32) -> Result<Self> {
        let state = reader.boundary(&gop, offset, beat)?;
        let generation = reader.next_generation();
        Ok(Self { gop, offset, span_start, state, beat, journal: None, event_count: 0, generation, revision: 0,
                  touched: Touched::default() })
    }

    pub(crate) fn screen(&self) -> (&State, (u64, u64)) {
        (&self.state, (self.generation, self.revision))
    }

    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }

    /// The playhead for `gop`, the portion recorded right after or right
    /// before this one, with the screen carried across the boundary between
    /// them: the screen a portion ends with is the one the next begins with,
    /// as nothing is recorded between them. `None` when `gop` is not a
    /// neighbor in the same span.
    pub(crate) fn carry<S: Storage>(mut self, reader: &mut Reader<S>, gop: GopRecord, offset: u64) -> Result<Option<Self>> {
        if offset == self.offset {
            return Ok(Some(self));
        }
        if gop.span_id != self.gop.span_id {
            return Ok(None);
        }
        let (after, before) = (gop.start_ns >= self.gop.end_ns, gop.end_ns <= self.gop.start_ns);
        let neighbor = |reader: &mut Reader<S>, later: &GopRecord, earlier: u64| -> Result<bool> {
            Ok(match reader.gop_at(later.start_ns - 1) {
                Ok(found) => found.is_some_and(|(_, at, _)| at == earlier),
                Err(Error::NotFound) => false,
                Err(err) => return Err(err),
            })
        };
        let beat = if after && neighbor(reader, &gop, self.offset)? {
            self.move_to_beat(reader, self.gop.beat_count())?;
            0
        } else if before && neighbor(reader, &self.gop, offset)? {
            self.move_to_beat(reader, 0)?;
            gop.beat_count()
        } else {
            return Ok(None);
        };
        Ok(Some(Self { gop, offset, span_start: self.span_start, state: self.state, beat, journal: None, event_count: 0,
                       generation: self.generation, revision: self.revision, touched: self.touched }))
    }

    /// The screen this portion ends with: what a moment after it shows until
    /// the next portion begins (amendment A6).
    pub(crate) fn at_end<S: Storage>(&mut self, reader: &mut Reader<S>) -> Result<Landing> {
        let beats = self.gop.beat_count();
        self.move_to_beat(reader, beats)?;
        self.touched.check(&self.state)?;
        Ok(self.landing(beats, 0))
    }

    fn landing(&self, beat: u32, events_applied: usize) -> Landing {
        Landing { span_id: self.gop.span_id, gop_index: Some(self.gop.gop_index),
                  beat: self.gop.beat_in_second(self.span_start, beat), events_applied: events_applied as u32 }
    }

    pub(crate) fn contains(&self, time_ns: u64) -> bool {
        time_ns > self.span_start && time_ns >= self.gop.start_ns && time_ns < self.gop.end_ns
    }

    fn apply_events(&mut self, count: usize) -> Result<()> {
        let Some(journal) = &self.journal else { return Ok(()) };
        let corrupt = |_| Error::Corrupt;
        if count > self.event_count {
            for (_, tx) in &journal[self.event_count..count] {
                self.touched.play(tx, &mut self.state, true).map_err(corrupt)?;
            }
        } else {
            for (_, tx) in journal[count..self.event_count].iter().rev() {
                self.touched.play(tx, &mut self.state, false).map_err(corrupt)?;
            }
        }
        if count != self.event_count {
            self.revision += 1;
        }
        self.event_count = count;
        Ok(())
    }

    fn move_to_beat<S: Storage>(&mut self, reader: &mut Reader<S>, beat: u32) -> Result<()> {
        self.apply_events(0)?;
        self.journal = None;
        while self.beat != beat {
            let forward = self.beat < beat;
            let step = if forward { self.beat } else { self.beat - 1 };
            reader.step(&mut self.state, &mut self.touched, &self.gop, self.offset, step, forward)?;
            self.revision += 1;
            self.beat = if forward { self.beat + 1 } else { self.beat - 1 };
        }
        Ok(())
    }

    pub(crate) fn seek<S: Storage>(&mut self, reader: &mut Reader<S>, time_ns: u64, tier: SeekTier) -> Result<Landing> {
        let beat = beat_at(&self.gop, time_ns, tier);
        if beat != self.beat {
            self.move_to_beat(reader, beat)?;
        }
        let mut count = 0;
        if tier == SeekTier::Journal {
            if self.journal.is_none() {
                self.journal = Some(reader.journal(&self.gop, self.offset, beat)?);
            }
            let n = self.journal.as_ref().map_or(0, Vec::len);
            if n > 0 {
                // A journal event falls at floor((2i + 1) * duration / (2N)).
                // Count how many have fallen without walking the events again.
                let start = self.gop.start_ns + u64::from(beat) * BEAT_NS;
                let duration = (self.gop.end_ns - start).min(BEAT_NS) as u128;
                let elapsed = (time_ns - start) as u128;
                let limit = ((elapsed + 1) * 2 * n as u128 - 1) / duration;
                count = limit.div_ceil(2) as usize;
            }
        }
        self.apply_events(count)?;
        self.touched.check(&self.state)?;
        Ok(self.landing(beat, count))
    }
}
