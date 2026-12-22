//! Inspect widths without applying cell changes.
use super::*;

impl Chunk {
    /// Terminal widths across this chunk as `(time_ns, cols)` pairs, from
    /// each slice's keyframe and every resize move, without decoding frames.
    pub(crate) fn widths(&self) -> Result<Vec<(u64, u16)>> {
        let mut out: Vec<(u64, u16)> = Vec::new();
        self.scan_timing(|t, cols| {
            if out.last().is_some_and(|&(pt, _)| pt == t) {
                out.pop();
            }
            if out.last().is_none_or(|&(_, w)| w != cols) {
                out.push((t, cols));
            }
        })?;
        Ok(out)
    }

    pub(super) fn scan_timing(&self, mut width: impl FnMut(u64, u16)) -> Result<u32> {
        self.scan(&mut width, |_| {})
    }

    /// Ordered change beats, collected only when IdleSkip is enabled.
    pub(crate) fn activity(&self) -> Result<&[u16]> {
        if self.activity.get().is_none() {
            let mut beats = Vec::new();
            self.scan(|_, _| {}, |b| beats.push(b))?;
            let _ = self.activity.set(beats);
        }
        Ok(self.activity.get().expect("activity initialized"))
    }

    fn scan(&self, mut width: impl FnMut(u64, u16), mut active: impl FnMut(u16)) -> Result<u32> {
        let mut rd = Rd::new(&self.raw[..self.body_len]);
        rd.i = self.offsets[0] as usize;
        width(self.start_ns, Frame::skip(&mut rd)?);
        let mut beat = 0u32;
        let mut last = None;
        while !rd.end() {
            let op = rd.byte()?;
            if !matches!(op, OP_BEAT | OP_BEATS | OP_SLICE | OP_DEFINE | OP_XOR | OP_ONE)
                && last != Some(beat) {
                active(beat as u16);
                last = Some(beat);
            }
            match op {
                0..=223 | OP_NEXT_ROW | OP_BELL | OP_ONE | OP_XOR => {}
                OP_BEAT => beat = beat.checked_add(1).ok_or(Error::Corrupt)?,
                OP_BEATS => beat = beat.checked_add(rd.var32()?).ok_or(Error::Corrupt)?,
                OP_MOVE => {
                    rd.var()?;
                    rd.var()?;
                }
                228..=232 | OP_REPEAT | OP_PAGE | OP_GLYPH => {
                    rd.var()?;
                }
                OP_SCROLL | OP_SCROLL_ROWS => {
                    for _ in 0..if op == OP_SCROLL_ROWS { 4 } else { 3 } {
                        rd.var()?;
                    }
                }
                OP_DEFINE | OP_EXTRA => {
                    let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    rd.take(n)?;
                }
                OP_MOUSE => {
                    crate::rec::mouse::skip_beat(&mut rd)?;
                }
                OP_RESIZE => {
                    let _rows = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let cols = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let ns = self
                        .start_ns
                        .checked_add(u64::from(beat) * BEAT_NS)
                        .ok_or(Error::Corrupt)?;
                    width(ns, cols);
                }
                OP_CURSOR | OP_SCREEN => {
                    rd.byte()?;
                }
                OP_SLICE => break,
                _ => return Err(Error::Corrupt),
            }
            if beat >= SLICE_BEATS {
                return Err(Error::Corrupt);
            }
        }
        Ok(beat + 1)
    }
}
