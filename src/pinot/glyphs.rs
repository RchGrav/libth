//! Section 3.2 unified `L_GLYPH` table with prime 7-bit senior slots (`96..=127`),
//! aged-frequency (`freq >>= 1`) + seniority eviction, `< 128` downward compaction,
//! upper byte-plane reclamation, and epoch-scoped snapshots.

use super::layers::{Screen, L_GLYPH};
use super::{get_varint, put_varint};
use std::collections::HashMap;

pub const GLYPH_FIRST_NON_ASCII: u32 = 96;
pub const GLYPH_SENIOR_END: u32 = 128; // exclusive: 96..=127 (32 prime 7-bit slots)
pub const GLYPH_BYTE_END: u32 = 256; // exclusive: 96..=255 fits in Plane 0
pub const MAX_GRAPHEME_BYTES: usize = 4096;
pub const HOT_MIN_FREQ: u16 = 2;
const MAX_PREV_EPOCHS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphEntry {
    pub text: String,
    pub freq: u16,
    pub seniority: u16,
}

/// Epoch-scoped immutable glyph snapshot for `PRIMARY_HISTORY` decoding and seeks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphSnapshot {
    pub epoch: u32,
    pub entries: Vec<String>,
}

impl GlyphSnapshot {
    pub fn resolve(&self, id: u32) -> &str {
        if id == 0 {
            return "";
        }
        if id <= 95 {
            // SAFETY: 0x20..=0x7e are all single-byte ASCII.
            return ASCII_TABLE[(id - 1) as usize];
        }
        let idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
        self.entries.get(idx).map_or("", String::as_str)
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, u64::from(self.epoch));
        put_varint(out, self.entries.len() as u64);
        for s in &self.entries {
            put_varint(out, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
    }

    pub fn decode(src: &[u8]) -> Option<(Self, usize)> {
        let (epoch, mut off) = get_varint(src)?;
        let (count, n) = get_varint(&src[off..])?;
        off += n;
        let count = usize::try_from(count).ok()?;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let (len, m) = get_varint(&src[off..])?;
            off += m;
            let len = usize::try_from(len).ok()?;
            if len > MAX_GRAPHEME_BYTES || off + len > src.len() {
                return None;
            }
            let s = std::str::from_utf8(&src[off..off + len]).ok()?.to_owned();
            off += len;
            entries.push(s);
        }
        Some((Self { epoch: epoch as u32, entries }, off))
    }
}

const ASCII_TABLE: [&str; 95] = [
    " ", "!", "\"", "#", "$", "%", "&", "'", "(", ")", "*", "+", ",", "-", ".", "/",
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", ":", ";", "<", "=", ">", "?",
    "@", "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O",
    "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z", "[", "\\", "]", "^", "_",
    "`", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o",
    "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "{", "|", "}", "~",
];

#[derive(Clone, Debug)]
pub struct GlyphTable {
    entries: Vec<GlyphEntry>,
    index: HashMap<String, u32>,
    index_pending: bool,
    pub epoch: u32,
    pending_additions: Vec<(u32, String)>,
    prev_epochs: Vec<(u32, Vec<String>)>,
    pub(super) screen_epochs: [u32; 3],
}

impl Default for GlyphTable {
    fn default() -> Self {
        Self::new()
    }
}

impl GlyphTable {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
            index_pending: false,
            epoch: 0,
            pending_additions: Vec::new(),
            prev_epochs: Vec::new(),
            screen_epochs: [0; 3],
        }
    }

    /// Next ID that would be assigned to a newly seen non-ASCII grapheme.
    #[inline]
    pub fn next_id(&self) -> u32 {
        GLYPH_FIRST_NON_ASCII + self.entries.len() as u32
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Current entry frequency (returns 0 for ASCII/blank/out-of-range).
    pub fn freq(&self, id: u32) -> u16 {
        id.checked_sub(GLYPH_FIRST_NON_ASCII)
            .and_then(|i| self.entries.get(i as usize))
            .map_or(0, |e| e.freq)
    }

    /// Reuse a matching non-ASCII cell without hashing the same box glyph
    /// again. Keep the frequency accounting used by glyph compaction.
    #[inline]
    pub(super) fn intern_at(&mut self, text: &str, old: u32) -> u32 {
        if let Some(i) = old.checked_sub(GLYPH_FIRST_NON_ASCII) {
            if let Some(entry) = self.entries.get_mut(i as usize) {
                if entry.text == text {
                    entry.freq = entry.freq.saturating_add(1);
                    return old;
                }
            }
        }
        self.intern(text)
    }

    /// Intern a grapheme cluster (`<= 4096 B`) returning its unified `L_GLYPH` ID.
    pub fn intern(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let bytes = text.as_bytes();
        if bytes.len() == 1 && (0x20..=0x7e).contains(&bytes[0]) {
            return u32::from(bytes[0] - 0x1f);
        }
        let clamped = clamp_utf8(text, MAX_GRAPHEME_BYTES);
        self.ensure_index();
        if let Some(&id) = self.index.get(clamped) {
            if let Some(e) = self.entries.get_mut((id - GLYPH_FIRST_NON_ASCII) as usize) {
                e.freq = e.freq.saturating_add(1);
            }
            return id;
        }
        let id = self.next_id();
        let owned = clamped.to_owned();
        self.entries.push(GlyphEntry {
            text: owned.clone(),
            freq: 1,
            seniority: 0,
        });
        self.index.insert(owned.clone(), id);
        self.pending_additions.push((id, owned));
        id
    }

    /// Resolve a unified `L_GLYPH` ID to its UTF-8 string.
    pub fn resolve(&self, id: u32) -> &str {
        if id == 0 {
            return "";
        }
        if id <= 95 {
            return ASCII_TABLE[(id - 1) as usize];
        }
        self.entries
            .get((id - GLYPH_FIRST_NON_ASCII) as usize)
            .map_or("", |e| e.text.as_str())
    }

    /// Drain intra-epoch dictionary additions for wire `DN_DICT`.
    pub fn take_additions(&mut self) -> Vec<(u32, String)> {
        std::mem::take(&mut self.pending_additions)
    }

    /// Capture an epoch snapshot for archiving / `PRIMARY_HISTORY` decoding.
    pub fn snapshot(&self) -> GlyphSnapshot {
        GlyphSnapshot {
            epoch: self.epoch,
            entries: self.entries.iter().map(|e| e.text.clone()).collect(),
        }
    }

    /// Replace current entries from a decoded epoch snapshot.
    pub fn restore_snapshot(&mut self, snap: &GlyphSnapshot) {
        self.epoch = snap.epoch;
        self.entries.truncate(snap.entries.len());
        self.index.clear();
        self.index_pending = true;
        self.pending_additions.clear();
        self.prev_epochs.clear();
        for (i, text) in snap.entries.iter().enumerate() {
            if let Some(entry) = self.entries.get_mut(i) {
                entry.text.clone_from(text);
                entry.freq = 1;
                entry.seniority = 1;
            } else {
                self.entries.push(GlyphEntry { text: text.clone(), freq: 1, seniority: 1 });
            }
        }
    }

    // Spatial playback resolves IDs directly. Build the reverse map only
    // when interning text or replacing a previously assigned ID.
    fn ensure_index(&mut self) {
        if self.index_pending {
            self.index.reserve(self.entries.len());
            for (i, e) in self.entries.iter().enumerate() {
                self.index.insert(e.text.clone(), GLYPH_FIRST_NON_ASCII + i as u32);
            }
            self.index_pending = false;
        }
    }

    /// Apply intra-epoch additions `(start_id, entries)` from wire `DN_DICT`.
    pub fn apply_additions(&mut self, start_id: u32, items: &[String]) {
        for (i, text) in items.iter().enumerate() {
            let id = start_id + i as u32;
            let idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
            if idx == self.entries.len() {
                self.entries.push(GlyphEntry {
                    text: text.clone(),
                    freq: 1,
                    seniority: 0,
                });
                if !self.index_pending { self.index.insert(text.clone(), id); }
            } else if idx < self.entries.len() {
                self.ensure_index();
                let old = std::mem::replace(&mut self.entries[idx].text, text.clone());
                self.index.remove(&old);
                self.index.insert(text.clone(), id);
            }
        }
    }

    /// True iff `next_id >= 128` AND compacting on a Full Keyframe would
    /// actually evict at least one off-screen glyph (preventing perpetual 1s
    /// Full-Keyframe cliffs when `>= 33` non-ASCII glyphs remain live).
    pub fn has_evictable_above_senior(&self, screens: &[Screen]) -> bool {
        if self.next_id() <= GLYPH_SENIOR_END {
            return false;
        }
        let count = self.entries.len();
        let mut live = vec![false; count];
        let mut live_count = 0usize;
        for screen in screens {
            if screen.layers[L_GLYPH].planes.is_empty() {
                continue;
            }
            for cell in 0..screen.cells() {
                let id = screen.layers[L_GLYPH].get(cell);
                if id >= GLYPH_FIRST_NON_ASCII {
                    let idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
                    if idx < count && !live[idx] {
                        live[idx] = true;
                        live_count += 1;
                    }
                }
            }
        }
        if live_count >= count {
            return false;
        }
        let senior_cap = (GLYPH_SENIOR_END - GLYPH_FIRST_NON_ASCII) as usize;
        let spare = senior_cap.saturating_sub(live_count);
        let offscreen_hot = (0..count)
            .filter(|&i| !live[i] && (self.entries[i].freq >> 1) >= HOT_MIN_FREQ)
            .count();
        let kept = live_count + offscreen_hot.min(spare);
        kept < count
    }

    fn record_prev_epoch(&mut self) {
        let old_texts: Vec<String> = self.entries.iter().map(|e| e.text.clone()).collect();
        if self.prev_epochs.len() >= MAX_PREV_EPOCHS {
            // Three VT surfaces can pin at most three of the 64 slots.
            let oldest = self.prev_epochs.iter()
                .position(|(epoch, _)| !self.screen_epochs.contains(epoch))
                .expect("history exceeds the number of screen pins");
            self.prev_epochs.remove(oldest);
        }
        self.prev_epochs.push((self.epoch, old_texts));
    }

    fn intern_no_boost(&mut self, text: &str) -> u32 {
        self.ensure_index();
        if let Some(&id) = self.index.get(text) {
            return id;
        }
        let id = self.next_id();
        let owned = text.to_owned();
        self.entries.push(GlyphEntry {
            text: owned.clone(),
            freq: 1,
            seniority: 0,
        });
        self.index.insert(owned.clone(), id);
        self.pending_additions.push((id, owned));
        id
    }

    /// Remap a `Screen`'s `L_GLYPH` plane from `from_epoch` into `self.epoch`.
    pub fn remap_screen_from_epoch(&mut self, from_epoch: u32, screen: &mut Screen) {
        if from_epoch == self.epoch || screen.layers[L_GLYPH].planes.is_empty() {
            return;
        }
        let old_entries = self
            .prev_epochs
            .iter()
            .find(|(ep, _)| *ep == from_epoch)
            .map(|(_, entries)| entries.clone());
        let cells = screen.cells();
        if let Some(old) = old_entries {
            let mut cache = vec![u32::MAX; old.len()];
            for cell in 0..cells {
                let id = screen.layers[L_GLYPH].get(cell);
                if id >= GLYPH_FIRST_NON_ASCII {
                    let old_idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
                    let mapped = if old_idx < old.len() {
                        if cache[old_idx] == u32::MAX {
                            cache[old_idx] = self.intern_no_boost(&old[old_idx]);
                        }
                        cache[old_idx]
                    } else {
                        0
                    };
                    if mapped != id {
                        screen.layers[L_GLYPH].set(cells, cell, mapped);
                    }
                }
            }
        } else {
            let max_valid = self.next_id();
            for cell in 0..cells {
                let id = screen.layers[L_GLYPH].get(cell);
                if id >= max_valid {
                    screen.layers[L_GLYPH].set(cells, cell, 0);
                }
            }
        }
        screen.layers[L_GLYPH].reclaim_zero_planes();
    }

    /// Full-Keyframe compaction (Section 3.2):
    /// 1. Age all `freq >>= 1`, count live presence across `screens[0..2]`.
    /// 2. Evict absent zero-freq glyphs; when `next_id >= 128`, aggressively
    ///    evict off-screen glyphs except hot senior glyphs fitting spare `< 128` slots.
    /// 3. Sort survivors descending by `(aged_freq + live_count)`, tie-break by
    ///    descending `seniority` then ascending old ID.
    /// 4. Remap `screens[0..2]`, reclaim upper planes when `max_id <= 255`, bump epoch.
    pub fn compact_on_keyframe(&mut self, screens: &mut [Screen]) -> GlyphSnapshot {
        let count = self.entries.len();
        if count == 0 {
            self.record_prev_epoch();
            self.epoch = self.epoch.wrapping_add(1);
            self.pending_additions.clear();
            return self.snapshot();
        }
        let high_pressure = self.next_id() >= GLYPH_SENIOR_END;
        let mut live = vec![0u32; count];
        for screen in screens.iter() {
            let layer = &screen.layers[L_GLYPH];
            if layer.planes.is_empty() {
                continue;
            }
            for cell in 0..screen.cells() {
                let id = layer.get(cell);
                if id >= GLYPH_FIRST_NON_ASCII {
                    let idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
                    if idx < count {
                        live[idx] = live[idx].saturating_add(1);
                    }
                }
            }
        }

        // Age frequencies first.
        for e in &mut self.entries {
            e.freq >>= 1;
        }

        // Collect live indices and candidate hot off-screen indices.
        let mut keep = vec![false; count];
        let mut live_count = 0usize;
        let mut offscreen_hot: Vec<usize> = Vec::new();
        for i in 0..count {
            if live[i] > 0 {
                keep[i] = true;
                live_count += 1;
            } else if high_pressure {
                if self.entries[i].freq >= HOT_MIN_FREQ {
                    offscreen_hot.push(i);
                }
            } else if self.entries[i].freq > 0 {
                keep[i] = true;
            }
        }

        if high_pressure {
            let senior_cap = (GLYPH_SENIOR_END - GLYPH_FIRST_NON_ASCII) as usize;
            let spare = senior_cap.saturating_sub(live_count);
            offscreen_hot.sort_by(|&a, &b| {
                let ea = &self.entries[a];
                let eb = &self.entries[b];
                eb.freq
                    .cmp(&ea.freq)
                    .then_with(|| eb.seniority.cmp(&ea.seniority))
                    .then_with(|| a.cmp(&b))
            });
            for idx in offscreen_hot.into_iter().take(spare) {
                keep[idx] = true;
            }
        }

        let mut order: Vec<usize> = (0..count).filter(|&i| keep[i]).collect();
        order.sort_by(|&a, &b| {
            let sa = u64::from(self.entries[a].freq) + u64::from(live[a]);
            let sb = u64::from(self.entries[b].freq) + u64::from(live[b]);
            sb.cmp(&sa)
                .then_with(|| self.entries[b].seniority.cmp(&self.entries[a].seniority))
                .then_with(|| a.cmp(&b))
        });

        let mut remap = vec![0u32; count];
        let mut new_entries = Vec::with_capacity(order.len());
        let mut new_index = HashMap::with_capacity(order.len());
        for (new_idx, old_idx) in order.into_iter().enumerate() {
            let new_id = GLYPH_FIRST_NON_ASCII + new_idx as u32;
            remap[old_idx] = new_id;
            let mut e = self.entries[old_idx].clone();
            e.seniority = e.seniority.saturating_add(1);
            new_index.insert(e.text.clone(), new_id);
            new_entries.push(e);
        }

        // Remap both screens and reclaim Plane 1+ whenever max_id <= 255.
        for screen in screens.iter_mut() {
            let cells = screen.cells();
            if screen.layers[L_GLYPH].planes.is_empty() {
                continue;
            }
            for cell in 0..cells {
                let id = screen.layers[L_GLYPH].get(cell);
                if id >= GLYPH_FIRST_NON_ASCII {
                    let old_idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
                    let mapped = remap.get(old_idx).copied().unwrap_or(0);
                    if mapped != id {
                        screen.layers[L_GLYPH].set(cells, cell, mapped);
                    }
                }
            }
            screen.layers[L_GLYPH].reclaim_zero_planes();
        }

        self.record_prev_epoch();
        self.entries = new_entries;
        self.index = new_index;
        self.index_pending = false;
        self.epoch = self.epoch.wrapping_add(1);
        self.pending_additions.clear();
        self.snapshot()
    }
}

fn clamp_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
