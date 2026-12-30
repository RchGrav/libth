//! Lock-free `OnceLock` chunk pool for bidirectional center-out Pinot search.
#[path = "isolated_scan.rs"]
mod isolated_scan;
#[path = "chunk_eval.rs"]
mod chunk_eval;

use super::{failure, linked::ChunkList, metrics, Chunk};
use crate::search::{
    row_bitmap::ChunkRowBitmap,
    scan::{Scope, Sink},
};
use crate::{Error, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

pub(crate) struct SharedChunkPool<'a> {
    list: &'a ChunkList,
    slots: Vec<OnceLock<Arc<Chunk>>>,
}

pub(crate) struct LocalChunkPool<'a>(&'a SharedChunkPool<'a>);
// SAFETY: `SharedChunkPool::as_local` returns `Some` only when `list.remote.is_none()`,
// ensuring zero raw FFI callback pointers exist; all accessed `ChunkList` fields are `Arc`/`OnceLock`/`Mutex`.
unsafe impl Sync for LocalChunkPool<'_> {}
unsafe impl Send for LocalChunkPool<'_> {}

impl<'a> LocalChunkPool<'a> {
    #[inline]
    pub(crate) fn pool(&self) -> &'a SharedChunkPool<'a> {
        self.0
    }
}

impl<'a> SharedChunkPool<'a> {
    pub(crate) fn new(list: &'a ChunkList) -> Self {
        metrics::total(list.len());
        let mut slots = Vec::with_capacity(list.len());
        slots.resize_with(list.len(), OnceLock::new);
        {
            let cache = list.decoded.lock().unwrap_or_else(|e| e.into_inner());
            for (idx, chunk) in cache.iter() {
                if let Some(slot) = slots.get(*idx) {
                    let _ = slot.set(Arc::clone(chunk));
                }
            }
        }
        Self { list, slots }
    }

    pub(crate) fn as_local(&self) -> Option<LocalChunkPool<'_>> {
        self.list.remote.is_none().then_some(LocalChunkPool(self))
    }

    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    pub(crate) fn first_ns(&self, idx: usize) -> u64 {
        self.list.first_ns(idx)
    }

    fn get(&self, idx: usize, cancel: &AtomicBool) -> Result<Arc<Chunk>> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if let Some(c) = self.slots.get(idx).and_then(OnceLock::get) {
            return Ok(Arc::clone(c));
        }
        let file = self.list.files.get(idx).ok_or(Error::InvalidArg)?;
        if file.len > crate::MAX_PAYLOAD {
            return Err(Error::Corrupt);
        }
        let mut bytes = vec![0; file.len as usize];
        metrics::allocated(bytes.len());
        self.list
            .read(file.start + 8, &mut bytes)
            .map_err(|_| Error::Io)?;
        let parsed =
            Arc::new(Chunk::parse_with_cancel(file.path.clone(), &bytes, cancel).map_err(failure)?);
        if *self.list.origin.get_or_init(|| parsed.h.session) != parsed.h.session {
            return Err(Error::Corrupt);
        }
        if let Some(slot) = self.slots.get(idx) {
            let _ = slot.set(Arc::clone(&parsed));
            if let Some(stored) = slot.get() {
                return Ok(Arc::clone(stored));
            }
        }
        Ok(parsed)
    }

    pub(crate) fn commit_lru(&self, preferred: &[usize]) {
        let mut cache = self.list.decoded.lock().unwrap_or_else(|e| e.into_inner());
        for &idx in preferred.iter().rev() {
            let Some(chunk) = self.slots.get(idx).and_then(OnceLock::get) else {
                continue;
            };
            if let Some(pos) = cache.iter().position(|(i, _)| *i == idx) {
                cache.remove(pos);
            }
            cache.push_front((idx, Arc::clone(chunk)));
        }
        cache.truncate(super::window::CACHE_CHUNKS);
    }

    /// Directly stream and reconstruct chunk `idx` into `sink` without building
    /// a `PinotArchive`, touching `UndoArena`, or replaying `LogicalReflow` streams.
    pub(crate) fn scan_chunk_direct(
        &self,
        idx: usize,
        s: Scope,
        cancel: &AtomicBool,
        sink: &mut impl Sink,
    ) -> Result<()> {
        let chunk = self.get(idx, cancel)?;
        let origin = chunk.h.session;
        let anchor_idx = if chunk.frames[0].record.is_keyframe() {
            idx
        } else {
            (chunk.h.base as usize).min(idx)
        };
        let anchor = if anchor_idx < idx {
            Some(self.get(anchor_idx, cancel)?)
        } else {
            None
        };
        isolated_scan::scan_decoded_chunk(&chunk, anchor.as_deref(), origin, s, cancel, sink)
    }

    /// Reconstruct chunk `idx` into a `(beat, row)` keystroke bitmap, skipping
    /// chunk I/O and decompression entirely if `prev` has no surviving candidates.
    pub(crate) fn eval_chunk_bitmap(
        &self,
        idx: usize,
        s: Scope,
        needle: &[u8],
        prev: Option<&ChunkRowBitmap>,
        cancel: &AtomicBool,
    ) -> Result<ChunkRowBitmap> {
        if let Some(p) = prev {
            if p.is_empty() {
                return Ok(ChunkRowBitmap::default());
            }
        }
        let chunk = self.get(idx, cancel)?;
        let anchor_idx = if chunk.frames[0].record.is_keyframe() {
            idx
        } else {
            (chunk.h.base as usize).min(idx)
        };
        let anchor = if anchor_idx < idx {
            Some(self.get(anchor_idx, cancel)?)
        } else {
            None
        };
        chunk_eval::eval_decoded_chunk_bitmap(
            &chunk,
            anchor.as_deref(),
            s,
            needle,
            prev,
            cancel,
        )
    }

    /// Prewarm the two chunks straddling `center_idx` into the 6-chunk LRU when
    /// the floating search box opens (`query == ""`), so the first keystroke
    /// finds its nearest match around the playhead without cold decompression.
    pub(crate) fn prewarm_center(&self, first: usize, end: usize, center_idx: usize) {
        let cancel = AtomicBool::new(false);
        let mut keep = Vec::with_capacity(4);
        for cand in [Some(center_idx), center_idx.checked_sub(1)]
            .into_iter()
            .flatten()
        {
            if cand >= first && cand < end && self.get(cand, &cancel).is_ok() {
                keep.push(cand);
                let base = self
                    .slots
                    .get(cand)
                    .and_then(OnceLock::get)
                    .map_or(cand, |c| (c.h.base as usize).min(cand));
                if base < cand && self.get(base, &cancel).is_ok() {
                    keep.push(base);
                }
            }
        }
        self.commit_lru(&keep);
    }
}
