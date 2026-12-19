//! A run starts after a glyph and repeats "left one, write a glyph".
//! Store the glyph XORs with a bounded repeat count. Unpack
//! before applying offsets so live and sealed move addresses agree.
use super::{Error, Rd, Result, OP_MOVE};

pub(super) const FLAG: u8 = 0x80;
const LEFT: [u8; 3] = [OP_MOVE, 0, 1];

// Bound the extra space a sealed body may ask for before parsing frames.
fn limit(stored: usize) -> usize {
    stored
        .saturating_mul(128)
        .saturating_add(65536)
        .min(super::MAX_RAW)
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct Overwrites {
    bytes: Vec<u8>,
    through: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl Overwrites {
    pub(crate) fn observe(&mut self, body: &[u8], at: usize) {
        if at < self.through || !body[at + 1..].starts_with(&LEFT) {
            return;
        }
        let after = &body[at + 1..];
        let count = after
            .as_chunks::<4>()
            .0
            .iter()
            .take_while(|m| m[..3] == LEFT && m[3] < 224)
            .count();
        if count < 4 {
            return;
        }
        // The first overwrite can cross from a preexisting cell into
        // a periodic animation. Leave that transition literal if needed.
        let xor = |i: usize| body[at + i * 4] ^ body[at + (i + 1) * 4];
        let (prefix, period) = (0..=usize::from(count > 4))
            .find_map(|start| {
                (1..=32.min((count - start) / 2))
                    .find(|&p| (start + p..count).all(|i| xor(i) == xor(i - p)))
                    .map(|period| (start, period))
            })
            .unwrap_or((0, count));
        let count = count - prefix;
        let out = &mut self.bytes;
        if out.is_empty() {
            super::put_var(out, body.len() as u64);
        }
        let first = at + prefix * 4;
        super::put_var(out, (first + 1 - self.through) as u64);
        out.extend_from_slice(&body[self.through..=first]);
        self.through = first + 1 + count * 4;
        super::put_var(out, count as u64);
        // Stay within the decoder's bounded expansion even for long runs.
        let period = period * count.div_ceil(32).div_ceil(period);
        super::put_var(out, period as u64);
        out.extend((prefix..prefix + period).map(xor));
    }

    pub(super) fn finish(mut self, body: Vec<u8>) -> (Vec<u8>, u8) {
        if self.through != 0 {
            let tail = &body[self.through..];
            super::put_var(&mut self.bytes, tail.len() as u64);
            self.bytes.extend_from_slice(tail);
            if self.bytes.len() < body.len() && body.len() <= limit(self.bytes.len()) {
                return (self.bytes, FLAG);
            }
        }
        (body, 0)
    }
}

pub(super) fn expand(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut rd = Rd::new(bytes);
    let size = rd.var32()? as usize;
    if size > limit(bytes.len()) || size <= bytes.len() {
        return Err(Error::Corrupt);
    }
    let mut out = Vec::new();
    loop {
        let n = rd.var32()? as usize;
        if n > size - out.len() {
            return Err(Error::Corrupt);
        }
        out.extend_from_slice(rd.take(n)?);
        if rd.end() {
            return if out.len() == size {
                Ok(out)
            } else {
                Err(Error::Corrupt)
            };
        }
        let count = rd.var32()? as usize;
        let period = rd.var32()? as usize;
        if n == 0 || count < 4 || count > (size - out.len()) / 4 || !(1..=count).contains(&period) {
            return Err(Error::Corrupt);
        }
        let mut glyph = *out.last().ok_or(Error::Corrupt)?;
        let deltas = rd.take(period)?;
        for &delta in deltas.iter().cycle().take(count) {
            glyph ^= delta;
            if glyph >= 224 {
                return Err(Error::Corrupt);
            }
            out.extend_from_slice(&LEFT);
            out.push(glyph);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_bytes_and_partial_cycles_keep_every_move_address() {
        let mut body = vec![1, 2, 3];
        let mut runs = Overwrites::default();
        let mut starts = vec![];
        for count in [4, 61, 1777] {
            body.extend_from_slice(&[226, 2, 1, 6]);
            let start = body.len() - 1;
            for i in 0..count {
                body.extend_from_slice(&LEFT);
                body.push((i % 7) as u8);
            }
            starts.push(start);
        }
        body.extend_from_slice(&[227, 240]);
        for start in starts {
            runs.observe(&body, start);
        }
        let (bytes, flag) = runs.finish(body.clone());
        assert_eq!(flag, FLAG);
        assert_eq!(expand(&bytes).unwrap(), body);
        for k in 0..bytes.len() {
            assert!(expand(&bytes[..k]).is_err());
        }
    }
}
