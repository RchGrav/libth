//! Center-out 2-worker spatial XOR Pinot traversal (`1` Forward worker, `1` Backward worker).
//! - `scan_outward_chunks`: raw row traversal for `scan_cached`/`scan_source`.
//! - `eval_outward_two_workers`: `(beat, row)` bitmap reconstruction starting at
//!   `scope.center` on two concurrent outward workers (Forward + Backward),
//!   publishing the nearest match immediately and skipping non-surviving chunks.
use super::row_bitmap::ChunkRowBitmap;
use super::scan::{Hit, Scope, Sink};
use crate::ffi_rec::metrics::{self, Stats};
use crate::pinot::chunks::{isolated::SharedChunkPool, linked::ChunkList};
use crate::{Error, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::sync_channel,
};

pub(super) fn outward(n: usize, pivot: usize) -> impl Iterator<Item = usize> {
    (0..pivot.max(n - pivot)).flat_map(move |d| {
        [
            pivot.checked_sub(d + 1),
            (pivot + d < n).then_some(pivot + d),
        ]
        .into_iter()
        .flatten()
    })
}

/// Run **two outward spatial XOR workers** (`Forward`: `center -> end`,
/// `Backward`: `center - 1 -> first`) starting at `scope.center`.
/// Streams each completed `ChunkRowBitmap` immediately to `on_chunk` so the
/// nearest match navigates immediately while outward chunks populate the scrubber.
pub(super) fn eval_outward_two_workers(
    list: &ChunkList,
    first: usize,
    end: usize,
    s: Scope,
    needle: &[u8],
    prev_chunks: Option<&[ChunkRowBitmap]>,
    mut on_chunk: impl FnMut(usize, ChunkRowBitmap) -> Result<()>,
) -> Result<()> {
    let center = s.center.clamp(s.start, s.end);
    let center_idx = list.at_time(center).clamp(first + 1, end) - 1;
    let pool = SharedChunkPool::new(list);

    let eval_single = |p: &SharedChunkPool<'_>, idx: usize, cancel: &AtomicBool| {
        let before = metrics::snapshot();
        let seg_start = p.first_ns(idx).max(s.start);
        let seg_end = if idx + 1 < p.len() {
            p.first_ns(idx + 1).saturating_sub(1).min(s.end)
        } else {
            s.end
        };
        let res = if seg_start <= seg_end {
            let seg_scope = Scope {
                start: seg_start,
                end: seg_end,
                ..s
            };
            let prev_c = prev_chunks.and_then(|sl| sl.get(idx));
            p.eval_chunk_bitmap(idx, seg_scope, needle, prev_c, cancel)
        } else {
            Ok(ChunkRowBitmap::default())
        };
        (res, metrics::snapshot() - before)
    };

    let Some(local) = pool.as_local() else {
        let cancel = AtomicBool::new(false);
        for rel in outward(end - first, (center_idx + 1) - first) {
            let idx = first + rel;
            let (res, stats) = eval_single(&pool, idx, &cancel);
            metrics::merge(stats);
            on_chunk(idx, res?)?;
        }
        return Ok(());
    };
    let local_ref = &local;
    let cancel = AtomicBool::new(false);
    let cancel_ref = &cancel;

    let mut lru_keep = Vec::with_capacity(6);
    for rel in outward(end - first, (center_idx + 1) - first).take(6) {
        lru_keep.push(first + rel);
    }

    let result = std::thread::scope(|scope| -> Result<()> {
        let (tx_fwd, rx) = sync_channel::<(usize, Result<ChunkRowBitmap>, Stats)>(4);
        let tx_bwd = tx_fwd.clone();

        // Worker 1 (Forward): reconstructs `center_idx -> end - 1` outward.
        scope.spawn(move || {
            for idx in center_idx..end {
                if cancel_ref.load(Ordering::Relaxed) {
                    break;
                }
                let (res, st) = eval_single(local_ref.pool(), idx, cancel_ref);
                if tx_fwd.send((idx, res, st)).is_err() {
                    break;
                }
            }
        });

        // Worker 2 (Backward): reconstructs `center_idx - 1 -> first` outward.
        scope.spawn(move || {
            for idx in (first..center_idx).rev() {
                if cancel_ref.load(Ordering::Relaxed) {
                    break;
                }
                let (res, st) = eval_single(local_ref.pool(), idx, cancel_ref);
                if tx_bwd.send((idx, res, st)).is_err() {
                    break;
                }
            }
        });

        while let Ok((idx, res, st)) = rx.recv() {
            metrics::merge(st);
            match res {
                Ok(bm) => {
                    if let Err(e) = on_chunk(idx, bm) {
                        cancel_ref.store(true, Ordering::Relaxed);
                        return Err(e);
                    }
                }
                Err(e) => {
                    cancel_ref.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
        }
        Ok(())
    });

    pool.commit_lru(&lru_keep);
    result
}

// --- Raw row outward scan retained for `scan_cached` / `scan_source` callers ---

struct CapturedSpan {
    hit: Hit,
    end_at: u64,
    alt: bool,
    off: u32,
    len: u32,
}

#[derive(Default)]
struct SegmentBuffer {
    tape: String,
    spans: Vec<CapturedSpan>,
    active_beats: Vec<(u64, bool)>,
    bounds: Option<[u16; 4]>,
}

struct SegmentSink<'a> {
    buf: SegmentBuffer,
    cancel: &'a AtomicBool,
    steps: usize,
}

impl Sink for SegmentSink<'_> {
    fn bounds(&mut self, rect: [u16; 4]) {
        self.buf.bounds = Some(rect);
    }
    fn add(&mut self, hit: Hit, text: String) {
        self.add_span(hit, hit.at, false, text);
    }
    fn add_span(&mut self, hit: Hit, end_at: u64, alt: bool, text: String) {
        if text.is_empty() {
            return;
        }
        let off = self.buf.tape.len() as u32;
        let len = text.len() as u32;
        self.buf.tape.push_str(&text);
        self.buf.spans.push(CapturedSpan {
            hit,
            end_at,
            alt,
            off,
            len,
        });
    }
    fn active_beat(&mut self, at: u64, alt: bool) {
        if self.buf.active_beats.last().copied() != Some((at, alt)) {
            self.buf.active_beats.push((at, alt));
        }
    }
    fn checkpoint(&mut self) -> Result<()> {
        self.steps += 1;
        if (self.steps & 63) == 0 && self.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

pub(super) fn scan_outward_chunks(
    list: &ChunkList,
    first: usize,
    end: usize,
    s: Scope,
    sink: &mut impl Sink,
) -> Result<()> {
    let center = s.center.clamp(s.start, s.end);
    let center_end = list.at_time(center).clamp(first + 1, end);
    let indices: Vec<usize> = outward(end - first, center_end - first)
        .map(|rel| first + rel)
        .collect();
    let pool = SharedChunkPool::new(list);
    let scan_one = |p: &SharedChunkPool<'_>, idx: usize, cancel: &AtomicBool| {
        let before = metrics::snapshot();
        let res = (|| {
            let seg_start = p.first_ns(idx).max(s.start);
            let seg_end = if idx + 1 < p.len() {
                p.first_ns(idx + 1).saturating_sub(1).min(s.end)
            } else {
                s.end
            };
            let mut seg_sink = SegmentSink {
                buf: SegmentBuffer::default(),
                cancel,
                steps: 0,
            };
            if seg_start <= seg_end {
                let seg_scope = Scope {
                    start: seg_start,
                    end: seg_end,
                    ..s
                };
                p.scan_chunk_direct(idx, seg_scope, cancel, &mut seg_sink)?;
            }
            Ok(seg_sink.buf)
        })();
        (res, metrics::snapshot() - before)
    };
    let drain = |seg: SegmentBuffer, sink: &mut dyn Sink| -> Result<()> {
        if let Some(b) = seg.bounds {
            sink.bounds(b);
        }
        for (at, alt) in seg.active_beats {
            sink.active_beat(at, alt);
        }
        for (k, sp) in seg.spans.iter().enumerate() {
            if (k & 255) == 0 {
                sink.checkpoint()?;
            }
            let st = &seg.tape[sp.off as usize..(sp.off + sp.len) as usize];
            sink.add_span(sp.hit, sp.end_at, sp.alt, st.to_owned());
        }
        Ok(())
    };
    let Some(local) = pool.as_local() else {
        let cancel = AtomicBool::new(false);
        for &idx in &indices {
            let (res, st) = scan_one(&pool, idx, &cancel);
            metrics::merge(st);
            drain(res?, sink)?;
            sink.ring_complete()?;
        }
        pool.commit_lru(&indices[..indices.len().min(6)]);
        return Ok(());
    };
    let local_ref = &local;
    let cancel = AtomicBool::new(false);
    let cancel_ref = &cancel;
    let mid_idx = center_end - 1;
    std::thread::scope(|scope| -> Result<()> {
        let (tx1, rx) = sync_channel::<(Result<SegmentBuffer>, Stats)>(4);
        let tx2 = tx1.clone();
        scope.spawn(move || {
            for idx in mid_idx..end {
                let (r, st) = scan_one(local_ref.pool(), idx, cancel_ref);
                if tx1.send((r, st)).is_err() {
                    break;
                }
            }
        });
        scope.spawn(move || {
            for idx in (first..mid_idx).rev() {
                let (r, st) = scan_one(local_ref.pool(), idx, cancel_ref);
                if tx2.send((r, st)).is_err() {
                    break;
                }
            }
        });
        while let Ok((res, st)) = rx.recv() {
            metrics::merge(st);
            drain(res?, sink)?;
            sink.ring_complete()?;
        }
        Ok(())
    })?;
    pool.commit_lru(&indices[..indices.len().min(6)]);
    Ok(())
}
