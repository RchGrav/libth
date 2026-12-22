//! Sample usage once per eight beats. Rank, decay by old slot, then pack.
use super::layers::{Screen, L_GLYPH};
use super::{get_varint, put_varint};
use std::collections::HashMap;

pub const GLYPH_FIRST_NON_ASCII: u32 = 96;
pub const GLYPH_SENIOR_END: u32 = GLYPH_FIRST_NON_ASCII + 128;
pub const MAX_GRAPHEME_BYTES: usize = 4096;
const MAX_PREV_EPOCHS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphEntry {
    pub text: String,
    score: u8,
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
    sampled: u64,
    index: HashMap<String, u32>,
    index_pending: bool,
    pub epoch: u32,
    pending_additions: Vec<(u32, String)>,
    prev_epochs: Vec<(u32, Vec<String>)>,
    pub(super) screen_epochs: [u32; 2],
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
            sampled: 0,
            index: HashMap::new(),
            index_pending: false,
            epoch: 0,
            pending_additions: Vec::new(),
            prev_epochs: Vec::new(),
            screen_epochs: [0; 2],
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
            .map_or(0, |e| u16::from(e.score & 127))
    }

    /// Reuse a matching non-ASCII cell without hashing the same box glyph
    /// again. Keep the frequency accounting used by glyph compaction.
    #[inline]
    pub(super) fn intern_at(&mut self, text: &str, old: u32) -> u32 {
        if let Some(i) = old.checked_sub(GLYPH_FIRST_NON_ASCII) {
            if let Some(entry) = self.entries.get_mut(i as usize) {
                if entry.text == text {
                    entry.score |= 128;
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
                e.score |= 128;
            }
            return id;
        }
        let id = self.next_id();
        let owned = clamped.to_owned();
        self.entries.push(GlyphEntry {
            text: owned.clone(),
            score: 128,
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
                entry.score = 0;
            } else {
                self.entries.push(GlyphEntry { text: text.clone(), score: 0 });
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
                    score: 0,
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
            score: 0,
        });
        self.index.insert(owned.clone(), id);
        self.pending_additions.push((id, owned));
        id
    }

    /// Remap a `Screen`'s `L_GLYPH` plane from `from_epoch` into `self.epoch`.
    pub fn remap_screen_from_epoch(&mut self, from_epoch: u32, screen: &mut Screen) {
        if from_epoch == self.epoch {
            return;
        }
        let old_entries = self
            .prev_epochs
            .iter()
            .find(|(ep, _)| *ep == from_epoch)
            .map(|(_, entries)| entries.clone());
        let cells = screen.data.len();
        if let Some(old) = old_entries {
            let mut cache = vec![u32::MAX; old.len()];
            for cell in 0..cells {
                let id = screen.data[cell][L_GLYPH];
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
                        screen.data[cell][L_GLYPH] = mapped;
                    }
                }
            }
        } else {
            let max_valid = self.next_id();
            for cell in 0..cells {
                let id = screen.data[cell][L_GLYPH];
                if id >= max_valid {
                    screen.data[cell][L_GLYPH] = 0;
                }
            }
        }
    }

    /// Re-index the previous picture before a sequential XOR in a new generation.
    pub(super) fn remap_to(&self,next:&GlyphSnapshot,grid:&mut Screen)->crate::Result<()> {
        if self.epoch==next.epoch{return Ok(())}
        let names:HashMap<_,_>=next.entries.iter().enumerate().map(|(i,s)|(s.as_str(),i as u32+GLYPH_FIRST_NON_ASCII)).collect();
        for cell in &mut grid.data {
            let id=cell[L_GLYPH];
            if id<GLYPH_FIRST_NON_ASCII {continue}
            let mapped=names.get(self.resolve(id)).ok_or(crate::Error::Corrupt)?;
            cell[L_GLYPH] = *mapped;
        }
        Ok(())
    }

    /// Idle windows accrue no credit. The bounded 7-bit score decays to zero
    /// in at most seven silent minute boundaries, even in the senior tier.
    pub(super) fn sample(&mut self, beat:u64, grid:&mut Screen) {
        let window=beat/8;
        if window<=self.sampled {return}
        for e in self.entries.iter_mut().take(256) {
            let score=e.score & 127;
            e.score=(score+(e.score>>7)).min(127);
        }
        let minutes=window/120-self.sampled/120;
        self.sampled=window;
        for _ in 0..minutes.min(8) {
            if self.entries.is_empty(){break}
            self.pack(grid);
        }
    }

    fn pack(&mut self,grid:&mut Screen){
        let mut order:Vec<usize>=(0..self.entries.len().min(256)).collect();
        order.sort_unstable_by_key(|&i|(std::cmp::Reverse(self.entries[i].score),i));
        order.truncate(128);
        let same=order.len()==self.entries.len() && order.iter().copied().eq(0..order.len());
        for &i in &order {
            self.entries[i].score >>= match i {0..=63=>1,64..=127=>2,_=>7};
        }
        if same {return}
        let old=self.epoch;
        self.record_prev_epoch();
        self.epoch=self.epoch.wrapping_add(1);
        self.entries=order.into_iter().map(|i|self.entries[i].clone()).collect();
        self.index.clear();
        self.index_pending=true;
        self.pending_additions.clear();
        self.remap_screen_from_epoch(old,grid);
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
