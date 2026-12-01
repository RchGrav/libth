//! Reuse the active group's state during playback. Switch tiers by moving
//! to the requested beat boundary before applying any journal events.

use crate::gop::{GopRecord, Numbered};
use crate::io::Storage;
use crate::reader::{Reader, Seek, SeekTier};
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
}

fn beat_at(gop: &GopRecord, time_ns: u64, tier: SeekTier) -> u32 {
    if tier == SeekTier::Anchor { 0 } else { ((time_ns - gop.start_ns) / BEAT_NS) as u32 }
}

impl Playhead {
    pub(crate) fn open<S: Storage>(reader: &mut Reader<S>, gop: GopRecord, offset: u64, span_start: u64,
                                  time_ns: u64, tier: SeekTier) -> Result<Self> {
        let beat = beat_at(&gop, time_ns, tier);
        let state = reader.boundary(&gop, offset, beat)?;
        Ok(Self { gop, offset, span_start, state, beat, journal: None, event_count: 0 })
    }

    pub(crate) fn contains(&self, time_ns: u64) -> bool {
        time_ns > self.span_start && time_ns >= self.gop.start_ns && time_ns < self.gop.end_ns
    }

    fn apply_events(&mut self, count: usize) -> Result<()> {
        let Some(journal) = &self.journal else { return Ok(()) };
        let corrupt = |_| Error::Corrupt;
        if count >= self.event_count {
            for (_, tx) in &journal[self.event_count..count] {
                tx.apply(&mut self.state).map_err(corrupt)?;
            }
        } else {
            for (_, tx) in journal[count..self.event_count].iter().rev() {
                tx.undo(&mut self.state).map_err(corrupt)?;
            }
        }
        self.event_count = count;
        Ok(())
    }

    fn move_to_beat<S: Storage>(&mut self, reader: &mut Reader<S>, beat: u32) -> Result<()> {
        self.apply_events(0)?;
        self.journal = None;
        let corrupt = |_| Error::Corrupt;
        while self.beat != beat {
            let forward = self.beat < beat;
            let step = if forward { self.beat } else { self.beat - 1 };
            let patch = self.gop.beats[step as usize].patch_offset;
            if patch != 0 {
                let changes = reader.patch(patch, self.offset)?;
                if forward {
                    changes.iter().try_for_each(|c| c.apply(&mut self.state)).map_err(corrupt)?;
                } else {
                    changes.iter().rev().try_for_each(|c| c.undo(&mut self.state)).map_err(corrupt)?;
                }
            }
            self.beat = if forward { self.beat + 1 } else { self.beat - 1 };
        }
        Ok(())
    }

    pub(crate) fn seek<S: Storage>(&mut self, reader: &mut Reader<S>, time_ns: u64, tier: SeekTier) -> Result<Seek> {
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
        self.state.validate()?;
        Ok(Seek { state: self.state.clone(), span_id: self.gop.span_id, gop_index: Some(self.gop.gop_index),
                  beat: self.gop.beat_in_second(self.span_start, beat), events_applied: count as u32 })
    }
}
