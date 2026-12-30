//! `1`-bit-per-screen-row-per-beat (`16 Hz`) search bitmaps (`~1 MB/hr` at 140
//! rows, `288 KB/hr` at 40 rows), scroll-coupled row match shift registers,
//! separate sub-beat operation references, and bounded keystroke stack.
//! Zero permanent duplicate text archive is stored.
use super::Hit;
use crate::pinot::{
    color::attr::WIDE_TRAIL,
    glyphs::GlyphTable,
    layers::{Screen, L_GLYPH},
};
use crate::BEAT_NS;

#[inline]
pub(crate) fn cell_sig(cell: &[u32; 6]) -> u32 {
    if cell[3] & WIDE_TRAIL != 0 {
        u32::MAX
    } else {
        cell[L_GLYPH]
    }
}

pub(crate) fn extract_spatial_row_folded(
    grid: &Screen,
    glyphs: &GlyphTable,
    row: u16,
    raw_buf: &mut String,
    fold_buf: &mut Vec<u8>,
) {
    raw_buf.clear();
    let cols = usize::from(grid.cols);
    let start = grid.idx(row, 0);
    for cell in &grid.data[start..start + cols] {
        let sig = cell_sig(cell);
        if sig == u32::MAX {
            continue;
        }
        if sig == 0 {
            raw_buf.push(' ');
        } else {
            raw_buf.push_str(glyphs.resolve(sig));
        }
    }
    let trimmed = raw_buf.trim_end().len();
    raw_buf.truncate(trimmed);
    fold_into(raw_buf, true, fold_buf);
}

#[inline]
pub(crate) fn row_matches_folded(raw: &str, needle: &[u8], fold_buf: &mut Vec<u8>) -> bool {
    if needle.is_empty() {
        return !raw.trim().is_empty();
    }
    fold_into(raw, true, fold_buf);
    fast_contains(fold_buf, needle)
}

/// Fold text to stripped lowercase letters, single spaces, and numerals.
pub(crate) fn fold_into(raw: &str, trim_end_space: bool, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(raw.len());
    if raw.is_ascii() {
        for &b in raw.as_bytes() {
            if b.is_ascii_alphanumeric() {
                out.push(b.to_ascii_lowercase());
            } else if b.is_ascii_whitespace() && !out.is_empty() && out.last() != Some(&b' ') {
                out.push(b' ');
            }
        }
    } else {
        let mut buf = [0u8; 4];
        for c in raw.chars() {
            if c.is_alphanumeric() {
                for lc in c.to_lowercase() {
                    out.extend_from_slice(lc.encode_utf8(&mut buf).as_bytes());
                }
            } else if c.is_whitespace() && !out.is_empty() && out.last() != Some(&b' ') {
                out.push(b' ');
            }
        }
    }
    if trim_end_space && out.last() == Some(&b' ') {
        out.pop();
    }
}

pub(crate) fn fold_query(raw: &str) -> String {
    let mut v = Vec::new();
    fold_into(raw, false, &mut v);
    String::from_utf8(v).unwrap_or_default()
}

/// Fast SWAR 64-bit first+last byte substring match on folded bytes.
#[inline]
pub(crate) fn fast_contains(haystack: &[u8], needle: &[u8]) -> bool {
    let n = needle.len();
    if n == 0 {
        return true;
    }
    if n > haystack.len() {
        return false;
    }
    let first = needle[0];
    if n == 1 {
        return haystack.contains(&first);
    }
    let last = needle[n - 1];
    let mid = &needle[1..n - 1];
    let end = haystack.len() - n + 1;
    let f_splat = u64::from(first) * 0x0101_0101_0101_0101;
    let l_splat = u64::from(last) * 0x0101_0101_0101_0101;
    let mut i = 0usize;
    while i + 8 <= end {
        let wf = u64::from_le_bytes(haystack[i..i + 8].try_into().unwrap()) ^ f_splat;
        let wl = u64::from_le_bytes(haystack[i + n - 1..i + n + 7].try_into().unwrap()) ^ l_splat;
        let mf = (wf.wrapping_sub(0x0101_0101_0101_0101)) & !wf & 0x8080_8080_8080_8080;
        let ml = (wl.wrapping_sub(0x0101_0101_0101_0101)) & !wl & 0x8080_8080_8080_8080;
        let mut mask = mf & ml;
        while mask != 0 {
            let pos = i + (mask.trailing_zeros() / 8) as usize;
            if &haystack[pos + 1..pos + n - 1] == mid {
                return true;
            }
            mask &= mask - 1;
        }
        i += 8;
    }
    while i < end {
        if haystack[i] == first && haystack[i + n - 1] == last && &haystack[i + 1..i + n - 1] == mid
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Register-resident screen-row match bitset (up to `256` rows inline; spills
/// only for terminals taller than 256 rows). Shifts match bits directly alongside
/// scrolling terminal rows so unchanged rows are never re-evaluated.
#[derive(Clone, Default)]
pub(crate) struct RowShiftRegister {
    inline: [u64; 4],
    extra: Vec<u64>,
}

impl RowShiftRegister {
    #[inline]
    pub fn clear(&mut self) {
        self.inline = [0; 4];
        self.extra.fill(0);
    }

    #[inline]
    pub fn get(&self, row: u16) -> bool {
        let r = row as usize;
        let w = r >> 6;
        let bit = 1u64 << (r & 63);
        if w < 4 {
            (self.inline[w] & bit) != 0
        } else {
            self.extra.get(w - 4).is_some_and(|&v| (v & bit) != 0)
        }
    }

    #[inline]
    pub fn set(&mut self, row: u16, matched: bool) {
        let r = row as usize;
        let w = r >> 6;
        let bit = 1u64 << (r & 63);
        if w < 4 {
            if matched {
                self.inline[w] |= bit;
            } else {
                self.inline[w] &= !bit;
            }
        } else {
            if matched && self.extra.len() <= w - 4 {
                self.extra.resize(w - 3, 0);
            }
            if let Some(slot) = self.extra.get_mut(w - 4) {
                if matched {
                    *slot |= bit;
                } else {
                    *slot &= !bit;
                }
            }
        }
    }

    pub fn truncate(&mut self, rows: u16) {
        let r = rows as usize;
        let max_w = 4 + self.extra.len();
        for row in r..(max_w * 64) {
            self.set(row as u16, false);
        }
    }

    /// Scroll `[0..rows)` up by `k` rows (`row r` moves to `r - k`), clearing
    /// the newly vacated bottom `k` rows `[rows - k .. rows)`.
    pub fn shift_up(&mut self, rows: u16, k: usize) {
        if k == 0 || rows == 0 {
            return;
        }
        let n = rows as usize;
        if k >= n {
            self.truncate(0);
            return;
        }
        for dst in 0..(n - k) {
            let val = self.get((dst + k) as u16);
            self.set(dst as u16, val);
        }
        for dst in (n - k)..n {
            self.set(dst as u16, false);
        }
    }

    /// Circular-rotate rows `[top..=bot]` by signed `k` (matching `Screen::rotate_rows`).
    pub fn rotate_region(&mut self, top: u16, bot: u16, k: i16) {
        if top >= bot || k == 0 {
            return;
        }
        let span = usize::from(bot - top + 1);
        let shift = k.rem_euclid(span as i16) as usize;
        if shift == 0 {
            return;
        }
        let mut saved = vec![false; span];
        for (i, slot) in saved.iter_mut().enumerate() {
            *slot = self.get(top + i as u16);
        }
        for (i, &val) in saved.iter().enumerate() {
            // `Screen::rotate_rows(top, bot, k)` moves row `top + (i + shift) % span` -> `top + i` when `k > 0`.
            let src = (i + shift) % span;
            let _ = val;
            self.set(top + i as u16, saved[src]);
        }
    }
}

/// Separate precise reference for intra-beat sub-beat or scroll-burst matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SubBeatRef {
    pub hit: Hit,
    pub local_beat: u16,
    pub row: u16,
}

/// Packed `1`-bit-per-screen-row-per-beat (`16 Hz`) bitmap for one Pinot chunk.
#[derive(Clone, Default)]
pub(crate) struct ChunkRowBitmap {
    pub base_ns: u64,
    pub base_beat: u64,
    pub num_beats: u32,
    pub rows: u16,
    /// `1` bit per `(local_beat, screen_row)` (`len == (num_beats * rows + 63) / 64`, or empty if 0 hits).
    pub bits: Vec<u64>,
    /// `1` bit per active recorded frame beat where at least 1 screen row matched.
    pub active_frame_beats: Vec<u64>,
    /// Distinct occurrence anchors for `Next`/`Prev` navigation.
    pub episodes: Vec<Hit>,
    /// Separate precise operation references for sub-beat / intra-beat matches.
    pub subbeat_refs: Vec<SubBeatRef>,
}

impl ChunkRowBitmap {
    pub fn new(base_ns: u64, base_beat: u64, num_beats: u32, rows: u16) -> Self {
        Self {
            base_ns,
            base_beat,
            num_beats,
            rows,
            ..Self::default()
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bits.is_empty() && self.subbeat_refs.is_empty() && self.episodes.is_empty()
    }

    #[inline]
    pub fn bitmap_words_required(num_beats: u32, rows: u16) -> usize {
        (num_beats as usize)
            .saturating_mul(rows as usize)
            .div_ceil(64)
    }

    /// Exact bitmap byte footprint for `num_beats` at `rows` (`57,600` beats = 1 hour).
    #[cfg(test)]
    pub fn exact_hourly_bytes(rows: u16) -> usize {
        (57_600usize * usize::from(rows)) / 8
    }

    fn ensure_allocated(&mut self) {
        if self.bits.is_empty() && self.num_beats > 0 && self.rows > 0 {
            self.bits
                .resize(Self::bitmap_words_required(self.num_beats, self.rows), 0);
        }
    }

    #[inline]
    pub fn get(&self, local_beat: u32, row: u16) -> bool {
        if self.bits.is_empty() || local_beat >= self.num_beats || row >= self.rows {
            return false;
        }
        let idx = (local_beat as usize) * (self.rows as usize) + (row as usize);
        (self.bits[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    /// Write screen-row bits (`primary` on `0..h_log`, `spatial` on `h_log..h_log+sp_rows`)
    /// across stationary `16 Hz` beats `[b_start .. b_end)`.
    pub fn write_beat_span(
        &mut self,
        b_start: u32,
        b_end: u32,
        h_log: u16,
        primary: &RowShiftRegister,
        sp_rows: u16,
        spatial: &RowShiftRegister,
    ) -> bool {
        let total = (h_log + sp_rows).min(self.rows);
        let mut any = false;
        for r in 0..h_log.min(self.rows) {
            if primary.get(r) {
                any = true;
                break;
            }
        }
        if !any {
            for r in 0..sp_rows.min(self.rows.saturating_sub(h_log)) {
                if spatial.get(r) {
                    any = true;
                    break;
                }
            }
        }
        if !any || b_start >= b_end || b_start >= self.num_beats {
            return false;
        }
        self.ensure_allocated();
        let hi = b_end.min(self.num_beats);
        let stride = self.rows as usize;
        for r in 0..total {
            let matched = if r < h_log {
                primary.get(r)
            } else {
                spatial.get(r - h_log)
            };
            if !matched {
                continue;
            }
            for b in b_start..hi {
                let idx = (b as usize) * stride + (r as usize);
                self.bits[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
        true
    }

    pub fn mark_active_frame(&mut self, local_beat: u32) {
        if local_beat >= self.num_beats {
            return;
        }
        let w = (local_beat as usize) >> 6;
        if self.active_frame_beats.len() <= w {
            self.active_frame_beats.resize(w + 1, 0);
        }
        self.active_frame_beats[w] |= 1u64 << (local_beat & 63);
    }

    pub fn emit_frame_times(&self, out: &mut Vec<u64>) {
        for (w, &word) in self.active_frame_beats.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                let lb = (w * 64 + bit) as u64;
                if lb < u64::from(self.num_beats) {
                    let ts = self
                        .base_ns
                        .saturating_add((self.base_beat + lb).saturating_mul(BEAT_NS));
                    if out.last().copied() != Some(ts) {
                        out.push(ts);
                    }
                }
                m &= m - 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hourly_bitmap_sizes_match_exact_16hz_row_beat_budget() {
        // 16 Hz * 3600 s = 57,600 beats/hour * rows / 8 bytes:
        assert_eq!(ChunkRowBitmap::exact_hourly_bytes(40), 288_000);
        assert_eq!(ChunkRowBitmap::exact_hourly_bytes(70), 504_000);
        assert_eq!(ChunkRowBitmap::exact_hourly_bytes(100), 720_000);
        assert_eq!(ChunkRowBitmap::exact_hourly_bytes(140), 1_008_000);
        assert_eq!(ChunkRowBitmap::exact_hourly_bytes(144), 1_036_800);
        // 15 four-minute (3840-beat) chunks = 1 hour:
        assert_eq!(
            15 * ChunkRowBitmap::bitmap_words_required(3840, 140) * 8,
            1_008_000
        );
    }

    #[test]
    fn row_shift_register_scrolls_and_rotates_match_bits_without_reevaluation() {
        let mut reg = RowShiftRegister::default();
        reg.set(3, true);
        reg.set(7, true);
        reg.shift_up(10, 2);
        assert!(reg.get(1));
        assert!(reg.get(5));
        assert!(!reg.get(3));
        assert!(!reg.get(7));

        reg.rotate_region(1, 5, 1);
        assert!(reg.get(4)); // row 5 rotated up by 1 into row 4
        assert!(reg.get(5)); // row 1 wrapped around to bottom row 5
    }
}
