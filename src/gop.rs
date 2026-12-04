//! §12.3: the bytes of the run, span and second ("GOP") records. A beat's
//! journal is in `journal.rs`.

use crate::txn::Transaction;
use crate::wire::{put_blob, put_i32, put_u32, put_u64, Reader};
use crate::{Error, Result, BEATS_PER_GOP};

/// A transaction with the number that orders it among everything the
/// session recorded (§3.4).
pub type Numbered = (u64, Transaction);

pub const TRANSPORT_PIPE: u8 = 0;
pub const TRANSPORT_PTY: u8 = 1;
pub const REPR_LOGICAL: u8 = 0;
pub const REPR_SPATIAL: u8 = 1;
/// §3.4: the end of something that has not ended.
pub const STILL_OPEN: u64 = u64::MAX;

/// §3.2 and §12.3: one execution of the process.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RunRecord {
    pub run_id: u64,
    pub start_ns: u64,
    pub end_ns: u64,
    pub transport: u8,
    /// 0 running, 1 exited, 2 signalled, 3 unknown.
    pub exit_kind: u8,
    pub exit_value: i32,
    /// Informational, such as "xterm-256color".
    pub terminal_model: Vec<u8>,
}

impl RunRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(34 + self.terminal_model.len());
        [self.run_id, self.start_ns, self.end_ns].iter().for_each(|v| put_u64(&mut out, *v));
        out.push(self.transport);
        out.push(self.exit_kind);
        put_i32(&mut out, self.exit_value);
        put_blob(&mut out, &self.terminal_model);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<RunRecord> {
        let mut r = Reader::new(bytes);
        let run = RunRecord {
            run_id: r.u64()?,
            start_ns: r.u64()?,
            end_ns: r.u64()?,
            transport: r.u8()?,
            exit_kind: r.u8()?,
            exit_value: r.i32()?,
            terminal_model: r.blob()?.to_vec(),
        };
        r.finish()?;
        if run.run_id == 0
            || run.start_ns == STILL_OPEN
            || run.transport > TRANSPORT_PTY
            || run.exit_kind > 3
            || run.end_ns < run.start_ns
            || (run.exit_kind == 0 && run.end_ns < STILL_OPEN)
        {
            return Err(Error::Corrupt);
        }
        Ok(run)
    }
}

/// §3.3 and §12.3: a stretch of one run recorded one way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SpanRecord {
    pub span_id: u64,
    pub run_id: u64,
    pub start_ns: u64,
    pub end_ns: u64,
    pub representation: u8,
    /// For a spatial span, the capture it opens with; 0 for a logical one.
    pub initial_state_offset: u64,
}

impl SpanRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(41);
        [self.span_id, self.run_id, self.start_ns, self.end_ns].iter().for_each(|v| put_u64(&mut out, *v));
        out.push(self.representation);
        put_u64(&mut out, self.initial_state_offset);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<SpanRecord> {
        let mut r = Reader::new(bytes);
        let span = SpanRecord {
            span_id: r.u64()?,
            run_id: r.u64()?,
            start_ns: r.u64()?,
            end_ns: r.u64()?,
            representation: r.u8()?,
            initial_state_offset: r.u64()?,
        };
        r.finish()?;
        let spatial = span.representation == REPR_SPATIAL;
        if span.span_id == 0
            || span.run_id == 0
            || span.start_ns == STILL_OPEN
            || span.representation > REPR_SPATIAL
            || span.end_ns < span.start_ns
            || spatial != (span.initial_state_offset != 0)
        {
            return Err(Error::Corrupt);
        }
        Ok(span)
    }
}

/// What a second's record says of one beat: how many transactions its
/// journal holds, 0 for a beat in which nothing happened.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BeatRef {
    pub event_count: u64,
}

/// A sealed portion of a second, ending early at a checkpoint when needed.
/// Its beats' journals are in a `BEAT_GROUP` component, which may hold the
/// journals of the seconds before it too (§12.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GopRecord {
    pub span_id: u64,
    pub gop_index: u64,
    pub start_ns: u64,
    pub end_ns: u64,
    pub left_anchor_offset: u64,
    pub right_anchor_offset: u64,
    /// The record of the portion before this one since the left checkpoint,
    /// or 0 when this one follows the checkpoint directly.
    pub previous_group: u64,
    /// The `BEAT_GROUP` component, and where in its bytes this portion's
    /// journals begin.
    pub group_offset: u64,
    pub group_at: u64,
    pub beats: [BeatRef; BEATS_PER_GOP as usize],
}

impl GopRecord {
    const HEADER_LEN: usize = 72;
    const SLOT_LEN: usize = 5;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let head = [self.span_id, self.gop_index, self.start_ns, self.end_ns, self.left_anchor_offset,
                    self.right_anchor_offset, self.previous_group, self.group_offset, self.group_at];
        head.iter().for_each(|v| put_u64(&mut out, *v));
        for (index, b) in self.beats.iter().enumerate() {
            if b.event_count != 0 {
                out.push(index as u8);
                put_u32(&mut out, b.event_count as u32);
            }
        }
        out
    }

    /// §12.3: the head, then a slot for each beat that has a journal.
    pub fn decode(bytes: &[u8]) -> Result<GopRecord> {
        let mut r = Reader::new(bytes);
        let mut head = [0u64; 9];
        for value in &mut head {
            *value = r.u64()?;
        }
        let mut beats = [BeatRef::default(); BEATS_PER_GOP as usize];
        let slots = bytes.len().checked_sub(Self::HEADER_LEN).ok_or(Error::Corrupt)?;
        if slots == 0 || slots % Self::SLOT_LEN != 0 || slots / Self::SLOT_LEN > beats.len() {
            return Err(Error::Corrupt);
        }
        let mut next = 0;
        for _ in 0..slots / Self::SLOT_LEN {
            let index = r.u8()? as usize;
            if index < next || index >= beats.len() {
                return Err(Error::Corrupt);
            }
            next = index + 1;
            // A slot is a beat with a journal: an empty one has no slot.
            let event_count = u64::from(r.u32()?);
            if event_count == 0 {
                return Err(Error::Corrupt);
            }
            beats[index] = BeatRef { event_count };
        }
        r.finish()?;
        let gop = GopRecord { span_id: head[0], gop_index: head[1], start_ns: head[2], end_ns: head[3],
                              left_anchor_offset: head[4], right_anchor_offset: head[5], previous_group: head[6],
                              group_offset: head[7], group_at: head[8], beats };
        let length = gop.end_ns.checked_sub(gop.start_ns).ok_or(Error::Corrupt)?;
        if gop.span_id == 0 || length == 0 || length > crate::SECOND_NS || gop.left_anchor_offset == 0 || gop.group_offset == 0 {
            return Err(Error::Corrupt);
        }
        let active = gop.beat_count() as usize;
        if gop.beats[active..].iter().any(|b| b.event_count != 0) {
            return Err(Error::Corrupt);
        }
        Ok(gop)
    }

    /// The beats in `range` that have a journal.
    pub(crate) fn active(&self, range: std::ops::Range<usize>) -> impl DoubleEndedIterator<Item = u32> + '_ {
        let start = range.start;
        self.beats[range].iter().enumerate().filter(|(_, b)| b.event_count != 0).map(move |(i, _)| (start + i) as u32)
    }

    /// §9.3: how many beats the second has; 16 unless it is a span's last.
    pub fn beat_count(&self) -> u32 {
        (self.end_ns - self.start_ns).div_ceil(crate::BEAT_NS) as u32
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn event_time(&self, beat: u32, event: usize, total: usize) -> u64 {
        let start = self.start_ns + u64::from(beat) * crate::BEAT_NS;
        let duration = (self.end_ns - start).min(crate::BEAT_NS) as u128;
        start + (((2 * event as u128 + 1) * duration) / (2 * total as u128)) as u64
    }

    pub(crate) fn beat_in_second(&self, span_start: u64, beat: u32) -> u32 {
        ((self.start_ns - span_start) % crate::SECOND_NS / crate::BEAT_NS) as u32 + beat
    }
}
