//! Two-keyframe windowed fixed-slot substitute glyph table.
//!
//! Active non-ASCII slots (`slot = 0, 1, 2, ...`, `L_GLYPH = 96 + slot`) are
//! never renumbered while alive. An empty string `""` denotes a freed (`0`)
//! slot available for reuse after the next Full Keyframe barrier.
//!
//! At Full Keyframe `m.0` (`advance_full_keyframe`), keep every slot used in
//! `(m-1).0`, seen anywhere in `((m-1).0 .. m.0)`, or present on `m.0`. Only
//! slots unused across the entire two-keyframe span `[(m-1).0 .. m.0]` are
//! freed (`""`). Spare Keyframes (`m.1`, `m.2`, ...) never free any slots.

use super::layers::{Screen, L_GLYPH};
use super::spinner::SpinnerSpec;
use super::{get_varint, put_varint};
use std::collections::HashMap;

pub const GLYPH_FIRST_NON_ASCII: u32 = 96;
pub const GLYPH_SENIOR_END: u32 = GLYPH_FIRST_NON_ASCII + 128;
pub const MAX_GRAPHEME_BYTES: usize = 4096;
pub const MAX_GLYPH_ENTRIES: usize = 262_144;

/// Immutable fixed-slot glyph table snapshot (`""` entries mark free slots).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
            return ASCII_TABLE[(id - 1) as usize];
        }
        let idx = (id - GLYPH_FIRST_NON_ASCII) as usize;
        self.entries.get(idx).map_or("", String::as_str)
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, u64::from(self.epoch));
        encode_string_list(&self.entries, out);
    }

    pub fn decode(src: &[u8]) -> Option<(Self, usize)> {
        let (epoch, off) = get_varint(src)?;
        let (entries, n) = decode_string_list(&src[off..])?;
        Some((
            Self {
                epoch: epoch as u32,
                entries,
            },
            off + n,
        ))
    }
}

pub(crate) fn encode_string_list(entries: &[String], out: &mut Vec<u8>) {
    put_varint(out, entries.len() as u64);
    for s in entries {
        put_varint(out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    }
}

pub(crate) fn decode_string_list(src: &[u8]) -> Option<(Vec<String>, usize)> {
    let (count, mut off) = get_varint(src)?;
    let count = usize::try_from(count).ok()?;
    if count > MAX_GLYPH_ENTRIES {
        return None;
    }
    let mut entries = Vec::with_capacity(count.min(1024));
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
    Some((entries, off))
}

const ASCII_TABLE: [&str; 95] = [
    " ", "!", "\"", "#", "$", "%", "&", "'", "(", ")", "*", "+", ",", "-", ".", "/",
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", ":", ";", "<", "=", ">", "?",
    "@", "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O",
    "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z", "[", "\\", "]", "^", "_",
    "`", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o",
    "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "{", "|", "}", "~",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphTable {
    entries: Vec<String>,
    spinners: Vec<Option<SpinnerSpec>>,
    /// Slots present on the previous Full Keyframe (`(m-1).0`).
    prev_used: Vec<bool>,
    /// Slots seen anywhere during `((m-1).0 .. m.0]` or on `m.0`.
    curr_used: Vec<bool>,
    /// Number of entries frozen at the latest Full Keyframe.
    kf_base: usize,
    index: HashMap<String, u32>,
    index_pending: bool,
    pub epoch: u32,
    pub kf_major: u32,
    pub kf_minor: u16,
    pending_additions: Vec<(u32, String)>,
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
            spinners: Vec::new(),
            prev_used: Vec::new(),
            curr_used: Vec::new(),
            kf_base: 0,
            index: HashMap::new(),
            index_pending: false,
            epoch: 0,
            kf_major: 0,
            kf_minor: 0,
            pending_additions: Vec::new(),
        }
    }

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

    #[inline]
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    #[inline]
    pub const fn kf_base_len(&self) -> usize {
        self.kf_base
    }

    /// Post-keyframe newcomer strings minted since the active Full Keyframe.
    #[inline]
    pub fn newcomers(&self) -> &[String] {
        &self.entries[self.kf_base.min(self.entries.len())..]
    }

    pub fn clear_for_keyframe(&mut self) {
        self.entries.clear();
        self.spinners.clear();
        self.prev_used.clear();
        self.curr_used.clear();
        self.kf_base = 0;
        self.index.clear();
        self.index_pending = false;
        self.pending_additions.clear();
    }

    /// Define the next sequential keyframe glyph during `0xF5` keyframe load.
    pub fn push_keyframe_glyph(&mut self, text: String) -> u32 {
        let id = self.next_id();
        self.spinners.push(SpinnerSpec::parse(&text));
        self.entries.push(text);
        self.prev_used.push(false);
        self.curr_used.push(true);
        self.kf_base = self.entries.len();
        self.index_pending = true;
        id
    }

    /// Append pre-recorded newcomer strings `[kf_base ..]` after loading a Full Keyframe.
    pub fn append_newcomers(&mut self, newcomers: &[String]) {
        if newcomers.is_empty() {
            return;
        }
        self.entries.truncate(self.kf_base);
        self.spinners.truncate(self.kf_base);
        self.entries.extend_from_slice(newcomers);
        self.spinners.extend(newcomers.iter().map(|s| SpinnerSpec::parse(s)));
        self.prev_used.resize(self.entries.len(), false);
        self.curr_used.resize(self.entries.len(), true);
        self.index.clear();
        self.index_pending = true;
    }

    /// Mark an already-interned glyph ID as used during the current keyframe span.
    #[inline]
    pub fn touch_id(&mut self, id: u32) {
        if let Some(i) = id.checked_sub(GLYPH_FIRST_NON_ASCII) {
            let slot = i as usize;
            if slot < self.entries.len() {
                self.mark_curr_used(slot);
            }
        }
    }

    /// Read-only lookup of an already-interned glyph ID without mutating state.
    pub fn lookup_id(&self, text: &str) -> Option<u32> {
        if text.is_empty() {
            return None;
        }
        let bytes = text.as_bytes();
        if bytes.len() == 1 && (0x20..=0x7e).contains(&bytes[0]) {
            return Some(u32::from(bytes[0] - 0x1f));
        }
        if !self.index_pending {
            return self.index.get(text).copied();
        }
        self.entries
            .iter()
            .position(|e| e == text)
            .map(|i| GLYPH_FIRST_NON_ASCII + i as u32)
    }

    #[inline]
    pub(super) fn intern_at(&mut self, text: &str, old: u32) -> u32 {
        if let Some(i) = old.checked_sub(GLYPH_FIRST_NON_ASCII) {
            let slot = i as usize;
            if self.entries.get(slot).is_some_and(|s| s == text) {
                self.mark_curr_used(slot);
                return old;
            }
        }
        self.intern(text)
    }

    #[inline]
    fn mark_curr_used(&mut self, slot: usize) {
        if slot >= self.curr_used.len() {
            self.curr_used.resize(slot + 1, false);
        }
        self.curr_used[slot] = true;
    }

    /// Intern a grapheme cluster returning its fixed-slot `L_GLYPH` ID.
    /// Free (`""`) slots are reused only when unused in both `prev_used` and
    /// `curr_used`, preserving constant slot IDs across the entire `[m.0 .. (m+1).0]` span.
    pub fn intern(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let bytes = text.as_bytes();
        if bytes.len() == 1 && (0x20..=0x7e).contains(&bytes[0]) {
            return u32::from(bytes[0] - 0x1f);
        }
        let clamped = if self.entries.len() >= MAX_GLYPH_ENTRIES
            && !self.entries.iter().any(String::is_empty)
        {
            "\u{FFFD}"
        } else {
            clamp_utf8(text, MAX_GRAPHEME_BYTES)
        };
        self.ensure_index();
        if let Some(&id) = self.index.get(clamped) {
            if let Some(i) = id.checked_sub(GLYPH_FIRST_NON_ASCII) {
                self.mark_curr_used(i as usize);
            }
            return id;
        }
        let owned = clamped.to_owned();
        let reuse = self.entries.iter().enumerate().position(|(s, entry)| {
            entry.is_empty()
                && !self.prev_used.get(s).copied().unwrap_or(false)
                && !self.curr_used.get(s).copied().unwrap_or(false)
        });
        let slot = match reuse {
            Some(s) => {
                self.entries[s].clone_from(&owned);
                self.spinners[s] = SpinnerSpec::parse(&owned);
                s
            }
            None => {
                let s = self.entries.len();
                self.spinners.push(SpinnerSpec::parse(&owned));
                self.entries.push(owned.clone());
                self.prev_used.push(false);
                self.curr_used.push(false);
                s
            }
        };
        let id = GLYPH_FIRST_NON_ASCII + slot as u32;
        self.mark_curr_used(slot);
        self.index.insert(owned.clone(), id);
        self.pending_additions.push((id, owned));
        id
    }

    /// Raw stored wire entry string (including `\x1f...` Spinner Glyph definitions).
    pub fn raw_entry(&self, id: u32) -> &str {
        if id == 0 {
            return "";
        }
        if id <= 95 {
            return ASCII_TABLE[(id - 1) as usize];
        }
        self.entries
            .get((id - GLYPH_FIRST_NON_ASCII) as usize)
            .map_or("", String::as_str)
    }

    /// Resolve display text without a clock (Spinner Glyphs return `frames[phase0]`).
    pub fn resolve(&self, id: u32) -> &str {
        if id == 0 {
            return "";
        }
        if id <= 95 {
            return ASCII_TABLE[(id - 1) as usize];
        }
        let slot = (id - GLYPH_FIRST_NON_ASCII) as usize;
        if let Some(Some(sp)) = self.spinners.get(slot) {
            return sp.resolve_at(0);
        }
        self.entries.get(slot).map_or("", String::as_str)
    }

    /// Resolve display text at absolute playback time `elapsed_ns`.
    #[inline]
    pub fn resolve_at(&self, id: u32, elapsed_ns: u64) -> &str {
        if id == 0 {
            return "";
        }
        if id <= 95 {
            return ASCII_TABLE[(id - 1) as usize];
        }
        let slot = (id - GLYPH_FIRST_NON_ASCII) as usize;
        if let Some(Some(sp)) = self.spinners.get(slot) {
            return sp.resolve_at(elapsed_ns);
        }
        self.entries.get(slot).map_or("", String::as_str)
    }

    pub fn take_additions(&mut self) -> Vec<(u32, String)> {
        std::mem::take(&mut self.pending_additions)
    }

    pub fn snapshot(&self) -> GlyphSnapshot {
        GlyphSnapshot {
            epoch: self.kf_major,
            entries: self.entries.clone(),
        }
    }

    pub fn restore_snapshot(&mut self, snap: &GlyphSnapshot) {
        self.epoch = snap.epoch;
        self.kf_major = snap.epoch;
        self.entries.clone_from(&snap.entries);
        self.spinners = self.entries.iter().map(|s| SpinnerSpec::parse(s)).collect();
        self.prev_used = self.entries.iter().map(|s| !s.is_empty()).collect();
        self.curr_used = vec![false; self.entries.len()];
        self.kf_base = self.entries.len();
        self.index.clear();
        self.index_pending = true;
        self.pending_additions.clear();
    }

    fn ensure_index(&mut self) {
        if self.index_pending {
            self.index.clear();
            self.index.reserve(self.entries.len());
            for (i, text) in self.entries.iter().enumerate() {
                if !text.is_empty() {
                    self.index
                        .insert(text.clone(), GLYPH_FIRST_NON_ASCII + i as u32);
                }
            }
            self.index_pending = false;
        }
    }

    pub fn apply_additions(&mut self, start_id: u32, items: &[String]) {
        for (i, text) in items.iter().enumerate() {
            let id = start_id + i as u32;
            let Some(idx) = id.checked_sub(GLYPH_FIRST_NON_ASCII) else {
                continue;
            };
            let idx = idx as usize;
            if idx == self.entries.len() {
                self.spinners.push(SpinnerSpec::parse(text));
                self.entries.push(text.clone());
                self.prev_used.push(false);
                self.curr_used.push(!text.is_empty());
                if !self.index_pending && !text.is_empty() {
                    self.index.insert(text.clone(), id);
                }
            } else if idx < self.entries.len() {
                self.ensure_index();
                self.spinners[idx] = SpinnerSpec::parse(text);
                let old = std::mem::replace(&mut self.entries[idx], text.clone());
                if !old.is_empty() {
                    self.index.remove(&old);
                }
                if !text.is_empty() {
                    self.index.insert(text.clone(), id);
                    self.mark_curr_used(idx);
                }
            } else if idx < MAX_GLYPH_ENTRIES {
                while self.entries.len() < idx {
                    self.entries.push(String::new());
                    self.spinners.push(None);
                    self.prev_used.push(false);
                    self.curr_used.push(false);
                }
                self.spinners.push(SpinnerSpec::parse(text));
                self.entries.push(text.clone());
                self.prev_used.push(false);
                self.curr_used.push(!text.is_empty());
                self.index.clear();
                self.index_pending = true;
            }
        }
    }

    /// Advance the two-keyframe window at Full Keyframe `m.0`.
    /// Never renumbers alive slots. Frees only slots unused in `(m-1).0`,
    /// `((m-1).0 .. m.0)`, and `m.0`. Returns `self.snapshot()` for storage.
    pub fn advance_full_keyframe(&mut self, grid: &Screen) -> GlyphSnapshot {
        let len = self.entries.len();
        let mut grid_used = vec![false; len];
        for cell in &grid.data {
            let id = cell[L_GLYPH];
            if id >= GLYPH_FIRST_NON_ASCII {
                let slot = (id - GLYPH_FIRST_NON_ASCII) as usize;
                if slot < len {
                    grid_used[slot] = true;
                    self.mark_curr_used(slot);
                }
            }
        }
        if self.kf_major > 0 {
            self.ensure_index();
            for s in 0..len {
                let keep = self.prev_used.get(s).copied().unwrap_or(false)
                    || self.curr_used.get(s).copied().unwrap_or(false);
                if !keep && !self.entries[s].is_empty() {
                    let old = std::mem::take(&mut self.entries[s]);
                    self.spinners[s] = None;
                    self.index.remove(&old);
                }
            }
        }
        while self.entries.last().is_some_and(String::is_empty) {
            self.entries.pop();
            self.spinners.pop();
        }
        let new_len = self.entries.len();
        grid_used.resize(new_len, false);
        self.prev_used = grid_used;
        self.curr_used = vec![false; new_len];
        self.kf_base = new_len;
        self.kf_major = self.kf_major.saturating_add(1);
        self.kf_minor = 0;
        self.epoch = self.kf_major;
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
