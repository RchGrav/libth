//! §4 and §9, with amendments A1 and A2: changes collected into beats and
//! seconds, and each second sealed once it is safely past.
//!
//! This is the part of the writer that needs no file. It takes transactions
//! as they happen and gives back whole seconds: the full capture at each
//! end, and for each of the sixteen beats its journal (every step, in order)
//! and its patch (the net change). The archive stores the journals; the
//! writer uses the patches to build the capture at a checkpoint, and does
//! not store them (§6.4). Writing them to an archive is the container's
//! work (phase 3).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::change::{diff, Change};
use crate::state::State;
use crate::sweep::{cleared, sweep_beat, take_for_capture, Step};
use crate::txn::{record_steps, to_changes, Transaction, EVENT_UPDATE};
use crate::{Error, Result, BEATS_PER_GOP, BEAT_NS, SECOND_NS};

/// A2: a second is sealed this long after it ends. Why two seconds and not
/// the one beat the sweep needs: the slack costs little memory, keeps the
/// sweep simple, and leaves room for it to look further if a rule ever
/// needs it.
pub const DEFAULT_SEAL_DELAY_NS: u64 = 2 * SECOND_NS;

pub struct SealedBeat {
    /// §6.4: the net change across the beat, one change per key, in key
    /// order. Empty when the beat changed nothing. Kept in memory only.
    pub patch: Vec<Change>,
    /// §6.2: every transaction of the beat, in order.
    pub journal: Vec<Transaction>,
}

/// One sealed second (a "GOP", §4.1).
pub struct SealedGop {
    pub gop_index: u64,
    pub start_ns: u64,
    pub end_ns: u64,
    /// The full capture at each end. A second in which nothing changed has
    /// the same capture at both: the two are one allocation, so the writer
    /// can store it once.
    pub left: Arc<State>,
    pub right: Arc<State>,
    /// Sixteen beats, or fewer for the last second of a span (§9.3).
    pub beats: Vec<SealedBeat>,
}

/// One recorded transaction while its second is still open.
#[derive(Default)]
struct Pending {
    event_kind: u8,
    effects: Vec<u8>,
    steps: Vec<Step>,
}

pub struct SpanRecorder {
    start_ns: u64,
    delay_ns: u64,
    last_ns: u64,
    /// The screen after everything recorded so far.
    live: State,
    /// The screen at the start of the first second not yet sealed.
    base: Arc<State>,
    next_gop: u64,
    skip_idle: bool,
    /// The open seconds' transactions, by second and beat. Beats in which
    /// nothing happened are absent.
    pending: BTreeMap<(u64, u32), Vec<Pending>>,
}

impl SpanRecorder {
    /// `initial` is the screen when the span opens. `delay_ns` must be at
    /// least one beat: sealing looks one beat past the second it seals.
    pub fn new(start_ns: u64, mut initial: State, delay_ns: u64) -> Result<SpanRecorder> {
        initial.normalize_spatial_blanks().map_err(|_| Error::InvalidArg)?;
        initial.validate().map_err(|_| Error::InvalidArg)?;
        if delay_ns < BEAT_NS {
            return Err(Error::InvalidArg);
        }
        let base = Arc::new(initial.clone());
        Ok(SpanRecorder { start_ns, delay_ns, last_ns: start_ns, live: initial, base, next_gop: 0, skip_idle: false, pending: BTreeMap::new() })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn skip_idle(mut self) -> Self {
        self.skip_idle = true;
        self
    }

    fn skip_to_pending(&mut self, limit: u64) {
        if self.skip_idle {
            self.next_gop = self.pending.first_key_value().map_or(limit, |(&(gop, _), _)| gop.min(limit));
        }
    }

    pub fn state(&self) -> &State {
        &self.live
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// §3.5: which second and which beat a moment falls in.
    fn place(&self, time_ns: u64) -> (u64, u32) {
        let rel = time_ns - self.start_ns;
        (rel / SECOND_NS, ((rel % SECOND_NS) / BEAT_NS) as u32)
    }

    /// Records one transaction at `time_ns`. Time never goes back (§3.4).
    pub fn record(&mut self, time_ns: u64, tx: &Transaction) -> Result<()> {
        if time_ns < self.last_ns {
            return Err(Error::InvalidArg);
        }
        let steps = record_steps(&mut self.live, tx)?;
        self.last_ns = time_ns;
        // §6.3, the silent drop rule: what changed nothing leaves no trace.
        if !steps.is_empty() || !tx.effects.is_empty() {
            let pending = Pending { event_kind: tx.event_kind, effects: tx.effects.clone(), steps };
            self.pending.entry(self.place(time_ns)).or_default().push(pending);
        }
        Ok(())
    }

    /// Tells the recorder the time, and gives back every second that is now
    /// old enough to seal. Call it when idle too, or nothing is sealed while
    /// the screen is still.
    pub fn advance(&mut self, time_ns: u64) -> Result<Vec<SealedGop>> {
        if time_ns < self.last_ns {
            return Err(Error::InvalidArg);
        }
        self.last_ns = time_ns;
        let mut sealed = Vec::new();
        let elapsed = (time_ns - self.start_ns).saturating_sub(self.delay_ns);
        let limit = elapsed / SECOND_NS;
        self.skip_to_pending(limit);
        while self.next_gop < limit {
            sealed.push(self.seal(BEATS_PER_GOP, true)?);
            self.skip_to_pending(limit);
        }
        Ok(sealed)
    }

    /// Closes the span at `time_ns` and gives back every second still open.
    /// The last second is as long as the span left it (§9.3).
    pub fn end(mut self, time_ns: u64) -> Result<Vec<SealedGop>> {
        if time_ns < self.last_ns {
            return Err(Error::InvalidArg);
        }
        let mut span = time_ns - self.start_ns;
        if span == 0 && !self.pending.is_empty() {
            span = 1;
        }
        let gop_count = span.div_ceil(SECOND_NS);
        // A transaction exactly on a second boundary belongs to the last
        // beat when that instant closes the span.
        self.skip_to_pending(gop_count.saturating_sub(1));
        let mut sealed = Vec::new();
        while self.next_gop < gop_count {
            if self.skip_idle && self.pending.is_empty() {
                break;
            }
            let last = self.next_gop + 1 == gop_count;
            let length = if last { span - self.next_gop * SECOND_NS } else { SECOND_NS };
            let beat_count = length.div_ceil(BEAT_NS) as u32;
            if last {
                // What happened at the closing instant falls on the edge of
                // the last beat; it belongs to that beat.
                let late: Vec<(u64, u32)> = self.pending.range((self.next_gop, beat_count)..).map(|(k, _)| *k).collect();
                for key in late {
                    let moved = self.pending.remove(&key).unwrap();
                    self.pending.entry((self.next_gop, beat_count - 1)).or_default().extend(moved);
                }
            }
            let mut gop = self.seal(beat_count, !last)?;
            gop.end_ns = gop.start_ns + length;
            sealed.push(gop);
            if !last {
                self.skip_to_pending(gop_count - 1);
            }
        }
        Ok(sealed)
    }

    /// Seals the first open second. `look_ahead`: there is a beat after it,
    /// which the sweep may take from.
    fn seal(&mut self, beat_count: u32, look_ahead: bool) -> Result<SealedGop> {
        let g = self.next_gop;
        let mut beats: Vec<Vec<Pending>> = (0..beat_count).map(|b| self.pending.remove(&(g, b)).unwrap_or_default()).collect();
        let look_ahead = look_ahead && (!self.skip_idle || !beats[beat_count as usize - 1].is_empty());
        let mut ahead = if look_ahead { self.pending.remove(&(g + 1, 0)).unwrap_or_default() } else { Vec::new() };

        // Lay every step out in one window, each beat a range of it, so the
        // sweep can look from a beat into the next.
        let mut window = Vec::new();
        let mut ranges = Vec::new();
        for beat in beats.iter_mut().chain([&mut ahead]) {
            let from = window.len();
            window.extend(beat.iter_mut().map(|p| std::mem::take(&mut p.steps)));
            ranges.push(from..window.len());
        }
        let b = beat_count as usize;
        // Which screens are cleared, from the steps as recorded: the sweep
        // moves fills between steps and must not change what counts.
        let clear = cleared(&self.base, &window);
        for beat in 0..b {
            sweep_beat(&mut window[..ranges[beat + 1].end], ranges[beat].clone(), &clear);
        }
        let taken = take_for_capture(&mut window[ranges[b].clone()], clear[ranges[b].start]);
        let mut steps = window.into_iter();
        for pending in beats.iter_mut().chain([&mut ahead]).flatten() {
            pending.steps = steps.next().unwrap();
        }
        if !taken.is_empty() {
            // What the capture took is recorded as the last thing before it,
            // so that replaying the second lands exactly on the capture.
            beats[b - 1].push(Pending { event_kind: EVENT_UPDATE, effects: Vec::new(), steps: taken });
        }
        if !ahead.is_empty() {
            self.pending.insert((g + 1, 0), ahead);
        }

        let left = self.base.clone();
        let mut screen = (*left).clone();
        let mut sealed = Vec::with_capacity(b);
        for beat in beats {
            let before = (!beat.is_empty()).then(|| screen.clone());
            let mut journal = Vec::new();
            for pending in beat {
                let changes = to_changes(pending.steps);
                if changes.is_empty() && pending.effects.is_empty() {
                    continue; // emptied by the sweep
                }
                let tx = Transaction { event_kind: pending.event_kind, changes, effects: pending.effects };
                // The steps were made from this very screen; one that does
                // not fit means the recorder itself has gone wrong.
                tx.apply(&mut screen).map_err(|_| Error::Corrupt)?;
                journal.push(tx);
            }
            let patch = before.map(|b| diff(&b, &screen)).unwrap_or_default();
            sealed.push(SealedBeat { patch, journal });
        }
        let right = if screen != *left { Arc::new(screen) } else { left.clone() };
        self.base = right.clone();
        self.next_gop += 1;
        let start_ns = self.start_ns.checked_add(g.checked_mul(SECOND_NS).ok_or(Error::InvalidArg)?).ok_or(Error::InvalidArg)?;
        let end_ns = start_ns.checked_add(SECOND_NS).ok_or(Error::InvalidArg)?;
        Ok(SealedGop { gop_index: g, start_ns, end_ns, left, right, beats: sealed })
    }
}
