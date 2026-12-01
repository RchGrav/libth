//! §6.2, §6.4 and §12.3: the bytes of a beat's journal and patch, and of the
//! run, span and second ("GOP") records.

use crate::change::Change;
use crate::key::Key;
use crate::txn::{Transaction, EFFECT_SYNC_RELEASE, EVENT_VIEWPORT_RECONSTRUCT};
use crate::wire::{put_blob, put_i32, put_u16, put_u32, put_u64, Reader};
use crate::{Error, Result, BEATS_PER_GOP};

/// A transaction with the number that orders it among everything the
/// session recorded (§3.4).
pub type Numbered = (u64, Transaction);

/// §6.2. The journal of one beat: every transaction, in order.
pub fn encode_journal(journal: &[Numbered]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, journal.len() as u32);
    for (ordinal, tx) in journal {
        put_u64(&mut out, *ordinal);
        out.push(tx.event_kind);
        put_u32(&mut out, tx.changes.len() as u32);
        tx.changes.iter().for_each(|c| c.encode(&mut out));
        put_u16(&mut out, tx.effects.len() as u16);
        out.extend_from_slice(&tx.effects);
    }
    out
}

pub fn decode_journal(bytes: &[u8]) -> Result<Vec<Numbered>> {
    let mut r = Reader::new(bytes);
    let count = r.u32()? as usize;
    // A transaction is at least 15 bytes: a count the bytes cannot hold is
    // refused before anything is allocated for it (§16).
    if count == 0 || count > r.remaining() / 15 {
        return Err(Error::Corrupt);
    }
    let mut out = Vec::with_capacity(count);
    let mut prev_ord: Option<u64> = None;
    for _ in 0..count {
        let (ordinal, event_kind, changes) = (r.u64()?, r.u8()?, r.u32()? as usize);
        if prev_ord.is_some_and(|p| ordinal <= p) || event_kind > EVENT_VIEWPORT_RECONSTRUCT || changes > r.remaining() {
            return Err(Error::Corrupt);
        }
        prev_ord = Some(ordinal);
        let changes = (0..changes).map(|_| Change::decode(&mut r, true)).collect::<Result<Vec<_>>>()?;
        let effects = r.u16()? as usize;
        let effects = r.bytes(effects)?.to_vec();
        if effects.iter().any(|e| *e > EFFECT_SYNC_RELEASE) {
            return Err(Error::Corrupt);
        }
        out.push((ordinal, Transaction { event_kind, changes, effects }));
    }
    r.finish()?;
    Ok(out)
}

/// §6.4. The patch of one beat: its net change, one change per key.
pub fn encode_patch(patch: &[Change]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, patch.len() as u32);
    patch.iter().for_each(|c| c.encode(&mut out));
    out
}

pub fn decode_patch(bytes: &[u8]) -> Result<Vec<Change>> {
    let mut r = Reader::new(bytes);
    let count = r.u32()? as usize;
    if count == 0 || count > r.remaining() {
        return Err(Error::Corrupt);
    }
    let mut out: Vec<Change> = Vec::with_capacity(count);
    let key_of = |c: &Change| match c {
        Change::Xor { key, .. } | Change::Replace { key, .. } => Some(*key),
        Change::RowShift(_) => None,
    };
    let mut last: Option<Key> = None;
    for _ in 0..count {
        let change = Change::decode(&mut r, false)?;
        let key = key_of(&change);
        // §16.4: strictly increasing keys.
        if key <= last {
            return Err(Error::Corrupt);
        }
        last = key;
        out.push(change);
    }
    r.finish()?;
    Ok(out)
}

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

/// What a second's record says of one beat. All zero for a beat in which
/// nothing happened.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BeatRef {
    pub patch_offset: u64,
    pub journal_offset: u64,
    pub event_count: u64,
}

/// A sealed portion of a second, ending early at a checkpoint when needed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GopRecord {
    pub span_id: u64,
    pub gop_index: u64,
    pub start_ns: u64,
    pub end_ns: u64,
    pub left_anchor_offset: u64,
    pub right_anchor_offset: u64,
    pub previous_patch_group: u64,
    pub beats: [BeatRef; BEATS_PER_GOP as usize],
}

impl GopRecord {
    const LEGACY_LEN: usize = 432;
    const HEADER_LEN: usize = 56;
    const SLOT_LEN: usize = 25;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let head = [self.span_id, self.gop_index, self.start_ns, self.end_ns, self.left_anchor_offset,
                    self.right_anchor_offset, self.previous_patch_group];
        head.iter().for_each(|v| put_u64(&mut out, *v));
        for (index, b) in self.beats.iter().enumerate() {
            if b.journal_offset == 0 {
                continue;
            }
            out.push(index as u8);
            [b.patch_offset, b.journal_offset, b.event_count].iter().for_each(|v| put_u64(&mut out, *v));
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<GopRecord> {
        let mut r = Reader::new(bytes);
        let head = [r.u64()?, r.u64()?, r.u64()?, r.u64()?, r.u64()?, r.u64()?];
        let mut beats = [BeatRef::default(); BEATS_PER_GOP as usize];
        let legacy = bytes.len() == Self::LEGACY_LEN;
        let (previous_patch_group, count) = if legacy {
            (0, beats.len())
        } else {
            let payload = bytes.len().checked_sub(Self::HEADER_LEN).ok_or(Error::Corrupt)?;
            if payload == 0 || payload % Self::SLOT_LEN != 0 || payload / Self::SLOT_LEN > beats.len() {
                return Err(Error::Corrupt);
            }
            (r.u64()?, payload / Self::SLOT_LEN)
        };
        let mut next = 0;
        for slot in 0..count {
            let index = if legacy { slot } else { r.u8()? as usize };
            if index < next || index >= beats.len() {
                return Err(Error::Corrupt);
            }
            next = index + 1;
            let b = BeatRef { patch_offset: r.u64()?, journal_offset: r.u64()?, event_count: r.u64()? };
            // A journal and its count go together; a patch needs a journal.
            if (b.journal_offset == 0) != (b.event_count == 0)
                || (b.patch_offset != 0 && b.journal_offset == 0)
                || b.event_count > u32::MAX as u64
                || (!legacy && b.journal_offset == 0)
            {
                return Err(Error::Corrupt);
            }
            beats[index] = b;
        }
        r.finish()?;
        let gop = GopRecord { span_id: head[0], gop_index: head[1], start_ns: head[2], end_ns: head[3],
                              left_anchor_offset: head[4], right_anchor_offset: head[5], previous_patch_group, beats };
        let length = gop.end_ns.checked_sub(gop.start_ns).ok_or(Error::Corrupt)?;
        if gop.span_id == 0 || length == 0 || length > crate::SECOND_NS || gop.left_anchor_offset == 0
            || (legacy && gop.right_anchor_offset == 0) {
            return Err(Error::Corrupt);
        }
        let active = gop.beat_count() as usize;
        if gop.beats[active..].iter().any(|b| b.patch_offset != 0 || b.journal_offset != 0 || b.event_count != 0) {
            return Err(Error::Corrupt);
        }
        Ok(gop)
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
