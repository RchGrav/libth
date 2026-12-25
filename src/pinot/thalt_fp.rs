//! 1D normalized half-primary-buffer fingerprints and the 16-slot LRU cache
//! for live `CSI 3 J` (`thalt`) track matching.

use super::logical::LineRecord;
use std::collections::HashMap;

pub const MAX_CACHED_HISTORIES: usize = 16;

#[inline]
pub(super) fn half_buffer_cap(rows: u16, cols: u16) -> usize {
    ((usize::from(rows) * usize::from(cols)) / 2).max(64)
}

/// Normalize text into a 1D byte stream replacing control bytes (`< 0x20` or
/// `0x7f`) and consecutive ASCII whitespace with a single `' '` (`0x20`).
pub(super) fn normalize_1d_bytes(lines: &[LineRecord], limit: Option<usize>) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut prev_space = true;
    let mut total_len = 0usize;
    for (li, line) in lines.iter().enumerate() {
        if line.truncated {
            continue;
        }
        if li > 0 && !prev_space {
            total_len += 1;
            if limit.is_none_or(|m| out.len() < m) {
                out.push(b' ');
            }
            prev_space = true;
        }
        for &b in line.text.as_bytes() {
            if b <= b' ' || b == 0x7f {
                if !prev_space {
                    total_len += 1;
                    if limit.is_none_or(|m| out.len() < m) {
                        out.push(b' ');
                    }
                    prev_space = true;
                }
            } else {
                total_len += 1;
                if limit.is_none_or(|m| out.len() < m) {
                    out.push(b);
                }
                prev_space = false;
            }
        }
    }
    if prev_space && !out.is_empty() && out.last() == Some(&b' ') {
        out.pop();
        total_len = total_len.saturating_sub(1);
    }
    (out, total_len)
}

/// 1D normalized signature bounded to at most `half_cap` bytes (`head` + `tail`
/// halves when total normalized content exceeds `half_cap`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Fingerprint1D {
    head: Vec<u8>,
    tail: Vec<u8>,
    pub(super) total_len: usize,
}

impl Fingerprint1D {
    pub(super) fn from_lines(lines: &[LineRecord], half_cap: usize) -> Self {
        let cap = half_cap.max(64);
        let (full, total_len) = normalize_1d_bytes(lines, None);
        if full.len() <= cap {
            return Self {
                head: full,
                tail: Vec::new(),
                total_len,
            };
        }
        let head_len = cap / 2;
        let tail_len = cap - head_len;
        Self {
            head: full[..head_len].to_vec(),
            tail: full[full.len() - tail_len..].to_vec(),
            total_len,
        }
    }

    pub(super) fn normalized_len(lines: &[LineRecord]) -> usize {
        normalize_1d_bytes(lines, Some(0)).1
    }
}

/// Tracks the `<= 16` most recently used scrollback history IDs and their 1D
/// normalized half-buffer fingerprints for live `CSI 3 J` matching.
#[derive(Clone, Debug, Default)]
pub(super) struct ThaltLruCache {
    order: Vec<u32>,
    fingerprints: HashMap<u32, Fingerprint1D>,
}

impl ThaltLruCache {
    pub(super) fn touch_with_fp(&mut self, slot: u32, fp: Fingerprint1D) -> Option<u32> {
        self.fingerprints.insert(slot, fp);
        self.order.retain(|&s| s != slot);
        self.order.push(slot);
        if self.order.len() > MAX_CACHED_HISTORIES {
            let evicted = self.order.remove(0);
            self.fingerprints.remove(&evicted);
            return Some(evicted);
        }
        None
    }

    pub(super) fn touch(&mut self, slot: u32) -> Option<u32> {
        self.order.retain(|&s| s != slot);
        self.order.push(slot);
        if self.order.len() > MAX_CACHED_HISTORIES {
            let evicted = self.order.remove(0);
            self.fingerprints.remove(&evicted);
            return Some(evicted);
        }
        None
    }

    pub(super) fn resident_slots(&self) -> &[u32] {
        &self.order
    }
}
