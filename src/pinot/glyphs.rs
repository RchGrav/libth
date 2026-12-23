//! Keyframe-scoped substitute glyph table.
//!
//! Full Keyframes define their active non-ASCII glyphs inline on first sight
//! (`0xF5`), populating `slot = 0, 1, 2, ...` (`L_GLYPH = 96 + slot`) and
//! naturally evicting dead glyphs at the keyframe barrier. Any new glyph
//! printed between two Full Keyframes appends sequentially (`#K, #(K+1), ...`)
//! without moving existing substitutes, keeping the XOR chain stable until the
//! next Full Keyframe barrier.

use super::layers::{Screen, L_GLYPH};
use super::{get_varint, put_varint};
use std::collections::HashMap;

pub const GLYPH_FIRST_NON_ASCII: u32 = 96;
pub const GLYPH_SENIOR_END: u32 = GLYPH_FIRST_NON_ASCII + 128;
pub const MAX_GRAPHEME_BYTES: usize = 4096;
pub const MAX_GLYPH_ENTRIES: usize = 262_144;

/// Immutable glyph table snapshot used on live resync / `DN_DICT` wire frames.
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
    /// Number of entries defined inline by the active Full Keyframe (`0..kf_base`).
    /// Entries `kf_base..entries.len()` are newcomers minted since that keyframe.
    kf_base: usize,
    index: HashMap<String, u32>,
    index_pending: bool,
    pub epoch: u32,
    pending_additions: Vec<(u32, String)>,
    last_repack: Option<(u32, Vec<String>, Vec<u32>)>,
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
            kf_base: 0,
            index: HashMap::new(),
            index_pending: false,
            epoch: 0,
            pending_additions: Vec::new(),
            last_repack: None,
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
        self.kf_base = 0;
        self.index.clear();
        self.index_pending = false;
        self.pending_additions.clear();
        self.last_repack = None;
    }

    /// Define the next sequential keyframe glyph during `0xF5` keyframe load.
    pub fn push_keyframe_glyph(&mut self, text: String) -> u32 {
        let id = self.next_id();
        self.entries.push(text);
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
        self.entries.extend_from_slice(newcomers);
        self.index.clear();
        self.index_pending = true;
    }

    #[inline]
    pub(super) fn intern_at(&mut self, text: &str, old: u32) -> u32 {
        if let Some(i) = old.checked_sub(GLYPH_FIRST_NON_ASCII) {
            if self.entries.get(i as usize).is_some_and(|s| s == text) {
                return old;
            }
        }
        self.intern(text)
    }

    /// Intern a grapheme cluster returning its unified `L_GLYPH` substitute ID.
    pub fn intern(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let bytes = text.as_bytes();
        if bytes.len() == 1 && (0x20..=0x7e).contains(&bytes[0]) {
            return u32::from(bytes[0] - 0x1f);
        }
        let clamped = if self.entries.len() >= MAX_GLYPH_ENTRIES {
            "\u{FFFD}"
        } else {
            clamp_utf8(text, MAX_GRAPHEME_BYTES)
        };
        self.ensure_index();
        if let Some(&id) = self.index.get(clamped) {
            return id;
        }
        let id = self.next_id();
        let owned = clamped.to_owned();
        self.entries.push(owned.clone());
        self.index.insert(owned.clone(), id);
        self.pending_additions.push((id, owned));
        id
    }

    /// Intern without recording a wire `pending_additions` entry (used when
    /// remapping an internal VT surface right before a Full Keyframe barrier).
    pub(super) fn intern_silent(&mut self, text: &str) -> u32 {
        let before = self.pending_additions.len();
        let id = self.intern(text);
        self.pending_additions.truncate(before);
        id
    }

    pub fn resolve(&self, id: u32) -> &str {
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

    pub fn take_additions(&mut self) -> Vec<(u32, String)> {
        std::mem::take(&mut self.pending_additions)
    }

    pub fn snapshot(&self) -> GlyphSnapshot {
        GlyphSnapshot {
            epoch: self.epoch,
            entries: self.entries.clone(),
        }
    }

    pub fn restore_snapshot(&mut self, snap: &GlyphSnapshot) {
        self.epoch = snap.epoch;
        self.entries.clone_from(&snap.entries);
        self.kf_base = self.entries.len();
        self.index.clear();
        self.index_pending = true;
        self.pending_additions.clear();
        self.last_repack = None;
    }

    fn ensure_index(&mut self) {
        if self.index_pending {
            self.index.clear();
            self.index.reserve(self.entries.len());
            for (i, text) in self.entries.iter().enumerate() {
                self.index
                    .insert(text.clone(), GLYPH_FIRST_NON_ASCII + i as u32);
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
                self.entries.push(text.clone());
                if !self.index_pending {
                    self.index.insert(text.clone(), id);
                }
            } else if idx < self.entries.len() {
                self.ensure_index();
                let old = std::mem::replace(&mut self.entries[idx], text.clone());
                self.index.remove(&old);
                self.index.insert(text.clone(), id);
            } else if idx < MAX_GLYPH_ENTRIES {
                while self.entries.len() < idx {
                    self.entries.push(String::new());
                }
                self.entries.push(text.clone());
                self.index.clear();
                self.index_pending = true;
            }
        }
    }

    /// Deterministically re-pack substitutes `0..K-1` in row-major first-sight
    /// order across `grid`, evicting dead glyphs at a Full Keyframe barrier.
    /// Returns `true` if the table order or length changed.
    pub fn repack_from_grid(&mut self, grid: &mut Screen) -> bool {
        let mut new_entries: Vec<String> = Vec::new();
        let mut map = vec![u32::MAX; self.entries.len()];
        let mut changed = false;
        for cell in &mut grid.data {
            let id = cell[L_GLYPH];
            if id < GLYPH_FIRST_NON_ASCII {
                continue;
            }
            let old_slot = (id - GLYPH_FIRST_NON_ASCII) as usize;
            let Some(text) = self.entries.get(old_slot) else {
                continue;
            };
            if text.is_empty() {
                continue;
            }
            let new_id = if map[old_slot] != u32::MAX {
                map[old_slot]
            } else {
                let nid = GLYPH_FIRST_NON_ASCII + new_entries.len() as u32;
                new_entries.push(text.clone());
                map[old_slot] = nid;
                nid
            };
            if new_id != id {
                cell[L_GLYPH] = new_id;
                changed = true;
            }
        }
        if !changed && new_entries.len() == self.entries.len() {
            self.kf_base = self.entries.len();
            self.pending_additions.clear();
            return false;
        }
        // Only change table state if all non-ASCII cells were mapped (no synthetic raw IDs).
        if new_entries.is_empty()
            && grid.data.iter().any(|c| c[L_GLYPH] >= GLYPH_FIRST_NON_ASCII)
        {
            return false;
        }
        let prev_epoch = self.epoch;
        let old_entries = std::mem::replace(&mut self.entries, new_entries);
        self.kf_base = self.entries.len();
        self.epoch = self.epoch.wrapping_add(1);
        self.index.clear();
        self.index_pending = true;
        self.pending_additions.clear();
        self.last_repack = Some((prev_epoch, old_entries, map));
        true
    }

    /// Remap a live `PinotVt` screen across the most recent keyframe repack.
    pub(super) fn sync_vt_screen(&mut self, screen_epoch: &mut u32, screen: &mut Screen) -> bool {
        if *screen_epoch == self.epoch {
            return false;
        }
        let from = *screen_epoch;
        *screen_epoch = self.epoch;
        let Some((prev_ep, old_entries, map)) = self
            .last_repack
            .as_ref()
            .filter(|(ep, _, _)| *ep == from)
            .cloned()
        else {
            return false;
        };
        let _ = prev_ep;
        let mut changed = false;
        for cell in &mut screen.data {
            let id = cell[L_GLYPH];
            if id < GLYPH_FIRST_NON_ASCII {
                continue;
            }
            let slot = (id - GLYPH_FIRST_NON_ASCII) as usize;
            let mapped = if slot < map.len() && map[slot] != u32::MAX {
                map[slot]
            } else if let Some(text) = old_entries.get(slot) {
                self.intern(text)
            } else {
                0
            };
            if mapped != id {
                cell[L_GLYPH] = mapped;
                changed = true;
            }
        }
        changed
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
