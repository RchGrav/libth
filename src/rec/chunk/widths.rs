//! Inspect widths without applying cell changes.
use super::*;

impl Chunk {
    /// Terminal widths across this chunk as `(time_ns, cols)` pairs, from
    /// each slice's keyframe and every resize move, without decoding frames.
    pub(crate) fn widths(&self) -> Result<Vec<(u64, u16)>> {
        let mut out: Vec<(u64, u16)> = Vec::new();
        let push = |out: &mut Vec<(u64, u16)>, t: u64, cols: u16| {
            if out.last().is_some_and(|&(pt, _)| pt == t) {
                out.pop();
            }
            if out.last().is_none_or(|&(_, w)| w != cols) {
                out.push((t, cols));
            }
        };
        for slice in 0..self.slices() {
            let end = self.offsets.get(slice + 1).map_or(self.body_len, |&o| o as usize);
            let mut rd = Rd::new(&self.raw[..end]);
            rd.i = self.offsets[slice] as usize;
            let cols = Frame::skip(&mut rd)?;
            let slice_ns = self.start_ns + slice as u64 * u64::from(SLICE_BEATS) * BEAT_NS;
            push(&mut out, slice_ns, cols);
            let mut beat = 0u32;
            while !rd.end() {
                let op = rd.byte()?;
                match op {
                    0..=223 | OP_NEXT_ROW | OP_BELL | OP_ONE | OP_BLANK => {}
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
                    OP_DEFINE | OP_EXTRA | OP_BITMAP_GS => {
                        let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        rd.take(n)?;
                    }
                    OP_MOUSE => {
                        crate::rec::mouse::skip_beat(&mut rd)?;
                    }
                    OP_RESIZE => {
                        let _rows = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        let cols = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        push(&mut out, slice_ns + u64::from(beat) * BEAT_NS, cols);
                    }
                    OP_CURSOR | OP_SCREEN => {
                        rd.byte()?;
                    }
                    OP_SLICE => break,
                    _ => return Err(Error::Corrupt),
                }
            }
        }
        Ok(out)
    }

}
