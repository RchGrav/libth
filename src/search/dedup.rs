//! FNV-32 token similarity deduplication and ANSI-color stripping for search.
//!
//! Matches `web/search_dedup.js` so native Rust and browser search collapse
//! identical spinner/timer churn (`Cosine > 0.85`) without altering `profile()`.

use std::borrow::Cow;
use std::collections::HashMap;

const FNV_OFFSET: u32 = 2_166_136_261;
const FNV_PRIME: u32 = 16_777_619;
const MAX_TERMS: usize = 64;
/// Exact squared cosine threshold: 0.85^2 = 0.7225 = 7225 / 10000.
const COSINE_NUM: u64 = 10_000;
const COSINE_DEN: u64 = 7_225;

/// Strip ANSI CSI, OSC/DCS/PM/APC, and 2-byte ESC sequences without inserting
/// spaces, so mid-word SGR color changes stay a single unbroken word.
pub fn strip_ansi_inline(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    if !bytes.contains(&0x1b) {
        return Cow::Borrowed(input);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' | b'P' | b'^' | b'_' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

fn is_duration_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    let digit_end = if b.len() >= 3
        && b[b.len() - 2].eq_ignore_ascii_case(&b'm')
        && b[b.len() - 1].eq_ignore_ascii_case(&b's')
    {
        b.len() - 2
    } else if b.len() >= 2 && b[b.len() - 1].eq_ignore_ascii_case(&b's') {
        b.len() - 1
    } else {
        return false;
    };
    digit_end > 0 && b[..digit_end].iter().all(u8::is_ascii_digit)
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(FNV_OFFSET, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(FNV_PRIME)
    })
}

/// Build an ANSI-stripped, lowercased FNV-32 token hash set (up to 64 terms).
///
/// Drops 1-codepoint non-ASCII-digit tokens (spinner/symbol glyphs) while
/// preserving `'0'..='9'` so numbered lines stay distinct, and normalizes
/// elapsed-duration tokens (`1s`, `250ms`) to `"#dur"`.
pub fn dedup_profile(text: &str) -> Vec<u32> {
    let clean = strip_ansi_inline(text);
    let mut prof = Vec::new();
    for tok in clean.split(|c: char| !c.is_alphanumeric()) {
        if tok.is_empty() {
            continue;
        }
        let mut chars = tok.chars();
        if let Some(first) = chars.next() {
            if chars.next().is_none() && !first.is_ascii_digit() {
                continue;
            }
        }
        let h = if is_duration_token(tok) {
            fnv1a_32(b"#dur")
        } else {
            let lower = tok.to_lowercase();
            fnv1a_32(lower.as_bytes())
        };
        if !prof.contains(&h) {
            prof.push(h);
            if prof.len() == MAX_TERMS {
                break;
            }
        }
    }
    prof
}

/// True when two lines are near-duplicates (`Cosine > 0.85` on FNV-32 sets).
pub fn similar_dedup(prof_a: &[u32], text_a: &str, prof_b: &[u32], text_b: &str) -> bool {
    if prof_a.is_empty() || prof_b.is_empty() {
        return prof_a.is_empty() && prof_b.is_empty() && text_a.trim() == text_b.trim();
    }
    let inter = prof_a.iter().filter(|h| prof_b.contains(h)).count() as u64;
    let lhs = COSINE_NUM * inter * inter;
    let rhs = COSINE_DEN * (prof_a.len() as u64) * (prof_b.len() as u64);
    lhs > rhs
}

struct DedupEntry<T> {
    item: T,
    text: String,
    prof: Vec<u32>,
    retired: bool,
}

/// Coalesces consecutive spinner/timer churn in place:
/// - Keyed spatial rows (`Some(rk)`) coalesce only against the active entry on
///   that same row; clearing or diverging retires it so reappearances count.
/// - Unkeyed sequential lines (`None`) coalesce only against the active tail
///   entry; any non-similar line retires the previous entry.
pub struct SlidingDedup<T> {
    entries: Vec<DedupEntry<T>>,
    by_row: HashMap<u32, usize>,
}

impl<T> Default for SlidingDedup<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            by_row: HashMap::new(),
        }
    }
}

impl<T> SlidingDedup<T> {
    pub fn new(_window: usize) -> Self {
        Self::default()
    }

    /// Retire the active entry for row `rk` so future text on it starts fresh.
    pub fn clear_row(&mut self, rk: u32) {
        if let Some(idx) = self.by_row.remove(&rk) {
            if let Some(entry) = self.entries.get_mut(idx) {
                entry.retired = true;
            }
        }
    }

    /// Retire all active keyed row entries (e.g. on alt-screen exit or clear).
    pub fn clear_all_rows(&mut self) {
        for (_, idx) in self.by_row.drain() {
            if let Some(entry) = self.entries.get_mut(idx) {
                entry.retired = true;
            }
        }
    }

    pub fn push(&mut self, item: T, text: String, row_key: Option<u32>) {
        let prof = dedup_profile(&text);
        if let Some(rk) = row_key {
            if let Some(&idx) = self.by_row.get(&rk) {
                if let Some(entry) = self.entries.get_mut(idx) {
                    if !entry.retired && similar_dedup(&entry.prof, &entry.text, &prof, &text) {
                        entry.item = item;
                        entry.text = text;
                        entry.prof = prof;
                        return;
                    }
                    entry.retired = true;
                }
                self.by_row.remove(&rk);
            }
            let idx = self.entries.len();
            self.entries.push(DedupEntry {
                item,
                text,
                prof,
                retired: false,
            });
            self.by_row.insert(rk, idx);
            return;
        }
        if let Some(last) = self.entries.last_mut() {
            if !last.retired && similar_dedup(&last.prof, &last.text, &prof, &text) {
                last.item = item;
                last.text = text;
                last.prof = prof;
                return;
            }
            last.retired = true;
        }
        self.entries.push(DedupEntry {
            item,
            text,
            prof,
            retired: false,
        });
    }

    /// Drain settled oldest entries, retaining at least `keep` newest entries.
    pub fn drain_settled(&mut self, keep: usize) -> Vec<(T, String)> {
        if self.entries.len() <= keep {
            return Vec::new();
        }
        let n = self.entries.len() - keep;
        self.by_row.retain(|_, idx| {
            if *idx < n {
                false
            } else {
                *idx -= n;
                true
            }
        });
        self.entries
            .drain(..n)
            .map(|e| (e.item, e.text))
            .collect()
    }

    pub fn into_items(self) -> Vec<(T, String)> {
        self.entries.into_iter().map(|e| (e.item, e.text)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_braille_ascii_and_timer_spinners() {
        let mut d = SlidingDedup::new(3);
        for (i, frame) in [
            "| Compiling crate...",
            "/ Compiling crate...",
            "- Compiling crate...",
            "\\ Compiling crate...",
            "⠋ Compiling crate...",
            "⠙ Compiling crate...",
            "⠹ Compiling crate...",
        ]
        .into_iter()
        .enumerate()
        {
            d.push(i, frame.to_owned(), None);
        }
        assert_eq!(d.into_items(), vec![(6, "⠹ Compiling crate...".to_owned())]);

        let mut shot = SlidingDedup::new(3);
        let base = "Dynamic UI text replacement causes layout instability because switching between a timecode string";
        for (i, sfx) in ["", " 1s", " 2s", " 3s", " 4s"].into_iter().enumerate() {
            shot.push(i, format!("░ {base}{sfx}"), None);
        }
        assert_eq!(shot.into_items(), vec![(4, format!("░ {base} 4s"))]);

        let mut short = SlidingDedup::new(3);
        short.push(0, "⠋ Thinking… 1s".to_owned(), None);
        short.push(1, "⠙ Thinking… 2s".to_owned(), None);
        assert_eq!(short.into_items(), vec![(1, "⠙ Thinking… 2s".to_owned())]);
    }

    #[test]
    fn strips_mid_word_sgr_colors_and_case_without_splitting_words() {
        let colored = "\x1b[31mDyn\x1b[38;2;10;20;30mamic\x1b[0m \x1b[1mUI\x1b[0m";
        let plain = "dynamic ui";
        assert_eq!(dedup_profile(colored), dedup_profile(plain));
        assert_eq!(strip_ansi_inline(colored), "Dynamic UI");
    }

    #[test]
    fn preserves_distinct_numbered_lines_and_collapses_alternating_footer() {
        let mut nums = SlidingDedup::new(3);
        nums.push(0, "needle alpha line 1".to_owned(), None);
        nums.push(1, "needle alpha line 2".to_owned(), None);
        assert_eq!(nums.into_items().len(), 2);

        let mut errs = SlidingDedup::new(3);
        errs.push(0, "ERR retry batch 1".to_owned(), None);
        errs.push(1, "ERR retry batch 2".to_owned(), None);
        assert_eq!(errs.into_items().len(), 2);

        let mut footer = SlidingDedup::new(3);
        for i in 0..6 {
            footer.push(i * 2, format!("⠋ Building frontend target {i}s"), Some(0));
            footer.push(i * 2 + 1, format!("⠙ Running unit suite checks {i}s"), Some(1));
        }
        let out = footer.into_items();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].1, "⠋ Building frontend target 5s");
        assert_eq!(out[1].1, "⠙ Running unit suite checks 5s");
    }

    #[test]
    fn retires_spatial_row_on_divergence_or_clear() {
        let mut div = SlidingDedup::new(3);
        div.push(0, "ALERT".to_owned(), Some(0));
        div.push(2, "clear".to_owned(), Some(0));
        div.push(5, "ALERT".to_owned(), Some(0));
        assert_eq!(
            div.into_items(),
            vec![
                (0, "ALERT".to_owned()),
                (2, "clear".to_owned()),
                (5, "ALERT".to_owned()),
            ]
        );

        let mut clr = SlidingDedup::new(3);
        clr.push(0, "ALERT".to_owned(), Some(0));
        clr.clear_row(0);
        clr.push(5, "ALERT".to_owned(), Some(0));
        assert_eq!(
            clr.into_items(),
            vec![(0, "ALERT".to_owned()), (5, "ALERT".to_owned())]
        );
    }
}
