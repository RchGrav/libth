//! Bounded keystroke `(beat, row)` bitmap stack (`BitmapStack`).
//! - Each keystroke stores ONE `KeystrokeLayer` (`Vec<ChunkRowBitmap>`,
//!   `1 bit per screen row per beat` = `288 KB/hr` @ 40 rows, `1.008 MB/hr` @ 140 rows).
//! - Subsequent keystrokes refine directly from the surviving `(beat, row)` bits.
//! - Backspace pops back to the previous keystroke's bitmap in `O(1)` (`0.000 ms`).
//! - `reclaim()` discards older/broad bitmaps to bound memory, recomputing from
//!   the Pinot recording only when backspacing past `floor_bytes`.
use super::row_bitmap::{fold_query, ChunkRowBitmap};
use super::Hit;
use std::sync::Arc;

const MAX_RETAINED_LAYERS: usize = 4;

#[derive(Clone, Default)]
pub(super) struct KeystrokeLayer {
    /// Folded query bytes represented by this bitmap layer.
    pub query: String,
    /// Per-chunk `(beat, row)` bitmaps (empty chunks carry 0 heap bytes).
    pub chunks: Vec<ChunkRowBitmap>,
}

impl KeystrokeLayer {
    pub fn new(query: String, num_chunks: usize) -> Self {
        Self {
            query,
            chunks: vec![ChunkRowBitmap::default(); num_chunks],
        }
    }

    pub fn collect_hits(&self, out: &mut Vec<Hit>) {
        out.clear();
        let total: usize = self.chunks.iter().map(|c| c.episodes.len()).sum();
        out.reserve(total);
        for c in &self.chunks {
            out.extend_from_slice(&c.episodes);
        }
        if !out.windows(2).all(|w| w[0] <= w[1]) {
            out.sort_unstable();
            out.dedup();
        }
    }

    pub fn build_frame_times(&self) -> Vec<u64> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for c in &self.chunks {
            c.emit_frame_times(&mut out);
        }
        if !out.windows(2).all(|w| w[0] < w[1]) {
            out.sort_unstable();
            out.dedup();
        }
        out
    }

    pub fn retained_bitmap_words(&self) -> usize {
        self.chunks.iter().map(|c| c.bits.len()).sum()
    }
}

pub(super) enum Transition {
    /// Exact bitmap layer is already on the stack (e.g., Backspace!).
    Restored(Arc<KeystrokeLayer>),
    /// Refine surviving candidates starting from `base` bitmap layer.
    RefineFrom(Option<Arc<KeystrokeLayer>>),
}

#[derive(Default)]
pub(super) struct BitmapStack {
    query: String,
    /// Stack of completed `(query_byte_len, Arc<KeystrokeLayer>)`, strictly ascending by `byte_len`.
    layers: Vec<(usize, Arc<KeystrokeLayer>)>,
    /// Shortest query byte prefix still retained without recomputing from the recording.
    floor_bytes: usize,
}

impl BitmapStack {
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn floor_chars(&self) -> usize {
        self.query
            .get(..self.floor_bytes.min(self.query.len()))
            .map_or(0, |s| s.chars().count())
    }

    pub fn clear_all(&mut self) {
        self.layers.clear();
        self.floor_bytes = 0;
    }

    /// Update target query and resolve whether we can restore a previous bitmap
    /// immediately (Backspace) or refine surviving candidates from the nearest prefix.
    pub fn plan_edit(&mut self, raw_query: &str) -> Transition {
        let next_q = fold_query(raw_query);
        let common = self
            .query
            .as_bytes()
            .iter()
            .zip(next_q.as_bytes())
            .take_while(|(a, b)| a == b)
            .count();
        self.query = next_q;
        let target_len = self.query.len();

        // Pop any layers deeper than `common`.
        while self.layers.last().is_some_and(|(len, _)| *len > common) {
            self.layers.pop();
        }

        // Step 5: Backspace onto a retained bitmap restores it in O(1)!
        if let Some((_, layer)) = self.layers.last() {
            if layer.query == self.query {
                return Transition::Restored(Arc::clone(layer));
            }
        }

        // Step 4: If we have a retained non-empty prefix bitmap, examine only its surviving candidates!
        let base = self
            .layers
            .last()
            .filter(|(len, l)| *len > 0 && *len <= common && self.query.starts_with(&l.query))
            .map(|(_, l)| Arc::clone(l));

        if base.is_none() && target_len < self.floor_bytes {
            self.floor_bytes = 0;
        }
        Transition::RefineFrom(base)
    }

    pub fn commit_layer(&mut self, layer: KeystrokeLayer) -> Arc<KeystrokeLayer> {
        let len = layer.query.len();
        while self.layers.last().is_some_and(|(l, _)| *l >= len) {
            self.layers.pop();
        }
        let arc = Arc::new(layer);
        self.layers.push((len, Arc::clone(&arc)));
        self.reclaim();
        arc
    }

    /// Step 6: Discard broad 1- and 2-character bitmaps once query depth >= 4 chars,
    /// and cap retained keystroke layers to `MAX_RETAINED_LAYERS` to bound RAM.
    pub fn reclaim(&mut self) {
        let cur_chars = self.query.chars().count();
        if cur_chars >= 4 {
            let third_char_bytes = self
                .query
                .char_indices()
                .nth(2)
                .map_or(self.query.len(), |(i, c)| i + c.len_utf8());
            while self.layers.len() > 1 && self.layers[0].0 < third_char_bytes {
                self.layers.remove(0);
            }
        }
        while self.layers.len() > MAX_RETAINED_LAYERS {
            self.layers.remove(0);
        }
        self.floor_bytes = self.layers.first().map_or(0, |(len, _)| *len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backspace_restores_previous_bitmap_and_reclaim_discards_older_bitmaps() {
        let mut stack = BitmapStack::default();
        for q in ["e", "er", "err", "erro", "error"] {
            match stack.plan_edit(q) {
                Transition::RefineFrom(_) => {}
                Transition::Restored(_) => panic!("unexpected restore on forward keystroke {q}"),
            }
            let mut bm = ChunkRowBitmap::new(0, 0, 64, 40);
            bm.bits = vec![1; 40];
            let mut layer = KeystrokeLayer::new(q.into(), 1);
            layer.chunks[0] = bm;
            stack.commit_layer(layer);
        }
        // Broad 1- and 2-char layers ("e", "er") were discarded to reclaim memory,
        // while "err", "erro", "error" remain available for instant O(1) Backspace!
        assert_eq!(stack.floor_chars(), 3);
        assert!(matches!(stack.plan_edit("erro"), Transition::Restored(_)));
        assert!(matches!(stack.plan_edit("err"), Transition::Restored(_)));
        // Backspacing past discarded "er" triggers recomputation from recording (`RefineFrom(None)`).
        assert!(matches!(
            stack.plan_edit("er"),
            Transition::RefineFrom(None)
        ));
    }
}
