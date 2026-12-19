//! `StreamHost` — Incremental Format 6 live broadcaster and late-joiner bootstrapper.

use super::super::moves::FIRST_DEFINED;
use super::super::recorder::Recorder;
use super::wire::{Bootstrap, ServerHello, StreamPacket};
use crate::{Error, Result};

/// Tracks how far one connected subscriber has consumed the live Format 6 stream.
#[derive(Clone, Debug, Default)]
pub struct Subscriber {
    chunk_start_ns: Option<u64>,
    sent_offset: usize,
}

impl Subscriber {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Broadcasts incremental Format 6 (`THK6`) move deltas and closed chunks from
/// a single `Recorder` to any number of subscribers without re-encoding cells.
pub struct StreamHost {
    capabilities: u32,
    title: String,
    sealed_backlog: Vec<(u64, Vec<u8>)>,
    max_sealed_backlog: usize,
}

impl StreamHost {
    pub fn new(capabilities: u32, title: impl Into<String>) -> Self {
        Self {
            capabilities,
            title: title.into(),
            sealed_backlog: Vec::new(),
            max_sealed_backlog: 4,
        }
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    pub fn hello(&self, rec: &Recorder) -> StreamPacket {
        let f = rec.frame();
        StreamPacket::ServerHello(ServerHello {
            origin_ns: rec.origin_ns(),
            rows: f.rows,
            cols: f.cols,
            capabilities: self.capabilities,
            title: self.title.clone(),
        })
    }

    /// Generates an instant late-joiner `Bootstrap` snapshot for `sub` at the
    /// current `Recorder` position and aligns `sub`'s cursor to the live tail.
    pub fn bootstrap(&self, rec: &Recorder, sub: &mut Subscriber) -> StreamPacket {
        let (frame, full, glyphs, base_glyphs, pen, open_meta, inside) = rec.live_snapshot();
        let (chunk_start_ns, slice_count, beat_in_slice, tail_len) =
            open_meta.unwrap_or((rec.origin_ns(), 0, 0, 0));

        let mut defined_glyphs = Vec::with_capacity((glyphs.len() - FIRST_DEFINED) as usize);
        for id in FIRST_DEFINED..glyphs.len() {
            defined_glyphs.push(glyphs.text(id).expect("defined").to_vec());
        }
        let mut current_frame = Vec::new();
        frame.encode_full(&mut current_frame);
        let full_keyframe = full.map(|kf| {
            let mut v = Vec::new();
            kf.encode_full(&mut v);
            v
        });

        // A newly opened recorder may seal its first chunk before the
        // subscriber sees any tail. Skip only chunks predating this snapshot.
        sub.chunk_start_ns = Some(open_meta.map_or_else(
            || self.sealed_backlog.last().map_or(rec.origin_ns(), |x| x.0.saturating_add(1)),
            |m| m.0,
        ));
        sub.sent_offset = tail_len;

        StreamPacket::Bootstrap(Box::new(Bootstrap {
            chunk_start_ns,
            slice_count,
            beat_in_slice,
            tail_offset: tail_len as u32,
            base_glyphs,
            inside_change: inside,
            pen_xor: pen.xor,
            pen_set: pen.set,
            pen_page: pen.page,
            pen_last: pen.last,
            defined_glyphs,
            current_frame,
            full_keyframe,
        }))
    }

    /// Admit a newly sealed chunk for subscribers before the next tail delta.
    pub fn record_sealed_chunk(&mut self, record: &[u8]) -> Result<()> {
        let lead = super::super::chunk::LeadIn::parse(record)?;
        self.sealed_backlog.push((lead.start_ns, record.to_vec()));
        if self.sealed_backlog.len() > self.max_sealed_backlog {
            self.sealed_backlog.remove(0);
        }
        Ok(())
    }

    pub fn record_sealed_chunks(&mut self, chunks: &[Vec<u8>]) -> Result<()> {
        for record in chunks {
            self.record_sealed_chunk(record)?;
        }
        Ok(())
    }

    /// Drop the batch after all active subscribers have been polled.
    pub fn clear_sealed(&mut self) {
        self.sealed_backlog.clear();
    }

    /// Drains any closed chunks from `rec` directly into the host's sealed backlog,
    /// returning them so the caller can also archive them to disk if desired.
    pub fn harvest_recorder(&mut self, rec: &mut Recorder) -> Result<Vec<Vec<u8>>> {
        let closed = rec.take_chunks();
        if !closed.is_empty() {
            self.record_sealed_chunks(&closed)?;
        }
        Ok(closed)
    }

    /// Produces the ordered outgoing packets (`ChunkSealed` and/or `TailDelta`)
    /// needed to bring `sub` completely up to `rec`'s current open tail.
    pub fn poll_subscriber(&self, rec: &Recorder, sub: &mut Subscriber) -> Result<Vec<StreamPacket>> {
        let mut out = Vec::new();

        // Deliver any sealed chunks newer than or matching `sub`'s previous open chunk.
        if let Some(prev_start) = sub.chunk_start_ns {
            for (start_ns, record) in &self.sealed_backlog {
                if *start_ns >= prev_start && rec.tail().is_none_or(|t| t.start_ns > *start_ns) {
                    out.push(StreamPacket::ChunkSealed(record.clone()));
                    sub.chunk_start_ns = Some(start_ns.saturating_add(1));
                    sub.sent_offset = 0;
                }
            }
        } else {
            for (start_ns, record) in &self.sealed_backlog {
                out.push(StreamPacket::ChunkSealed(record.clone()));
                sub.chunk_start_ns = Some(start_ns.saturating_add(1));
                sub.sent_offset = 0;
            }
        }

        if let Some(tail) = rec.tail() {
            if sub.chunk_start_ns != Some(tail.start_ns) {
                sub.chunk_start_ns = Some(tail.start_ns);
                sub.sent_offset = 0;
            }
            if tail.body.len() < sub.sent_offset {
                return Err(Error::Corrupt);
            }
            if tail.body.len() > sub.sent_offset {
                let offset = u32::try_from(sub.sent_offset).map_err(|_| Error::BudgetExceeded)?;
                out.push(StreamPacket::TailDelta {
                    chunk_start_ns: tail.start_ns,
                    base: tail.base,
                    offset,
                    bytes: tail.body[sub.sent_offset..].to_vec(),
                });
                sub.sent_offset = tail.body.len();
            }
        }
        Ok(out)
    }
}
