//! Byte planes are allocated on the first nonzero write. Plain text uses
//! one glyph plane. A large character map adds a glyph bank, separately
//! from the byte that selects the glyph in that bank. Unused buffers,
//! default colours and unused attributes require no cell allocation.
use std::ops::Range;

#[derive(Clone, Debug, Default)]
pub struct Layer {
    len: usize,
    planes: Vec<Vec<u8>>,
}

impl Layer {
    pub fn new(len: usize) -> Self {
        Self {
            len,
            planes: Vec::new(),
        }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn bytes(&self) -> usize {
        self.planes.iter().map(Vec::capacity).sum()
    }

    #[inline]
    pub fn get(&self, index: usize) -> u32 {
        match self.planes.as_slice() {
            [] => 0,
            [byte] => u32::from(byte[index]),
            [byte, bank] => u32::from(byte[index]) | u32::from(bank[index]) << 8,
            pages => pages
                .iter()
                .rev()
                .fold(0, |v, p| (v << 8) | u32::from(p[index])),
        }
    }

    #[inline]
    fn reserve_value(&mut self, value: u32) {
        while self.planes.len() * 8 < (32 - value.leading_zeros()) as usize {
            self.planes.push(vec![0; self.len]);
        }
    }

    #[inline]
    pub fn set(&mut self, index: usize, mut value: u32) {
        self.reserve_value(value);
        for p in &mut self.planes {
            p[index] = value as u8;
            value >>= 8;
        }
    }

    pub fn fill(&mut self, range: Range<usize>, mut value: u32) {
        self.reserve_value(value);
        for p in &mut self.planes {
            p[range.clone()].fill(value as u8);
            value >>= 8;
        }
    }

    pub fn copy(&mut self, dst: usize, src: &Self, range: Range<usize>) {
        while self.planes.len() < src.planes.len() {
            self.planes.push(vec![0; self.len]);
        }
        for (i, p) in self.planes.iter_mut().enumerate() {
            let out = &mut p[dst..dst + range.len()];
            if let Some(bytes) = src.planes.get(i) {
                out.copy_from_slice(&bytes[range.clone()]);
            } else {
                out.fill(0);
            }
        }
    }

    pub fn equal(&self, a: usize, b: usize, len: usize) -> bool {
        self.planes.iter().all(|p| p[a..a + len] == p[b..b + len])
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.len).map(|i| self.get(i))
    }

    pub fn scroll(&mut self, range: Range<usize>, n: usize, up: bool, keep: bool) -> Self {
        let mut gone = Layer::new(if keep { n } else { 0 });
        if keep {
            let at = if up { range.start } else { range.end - n };
            gone.copy(0, self, at..at + n);
        }
        for p in &mut self.planes {
            let r = &mut p[range.clone()];
            let tail = r.len() - n;
            if up {
                r.copy_within(n.., 0);
                r[tail..].fill(0);
            } else {
                r.copy_within(..tail, n);
                r[..n].fill(0);
            }
        }
        gone
    }
}

impl PartialEq for Layer {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len
            && (self.planes == other.planes
                || (self.planes.len() != other.planes.len() && self.iter().eq(other.iter())))
    }
}
impl Eq for Layer {}
