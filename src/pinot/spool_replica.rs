//! Receiver-side durable spool replica with provisional live tail discard
//! and idempotent resume across atomic `PNK2 + PNLG + PNUN` seals (`§11`).

use super::archive::PinotArchive;
use super::block::BeatRecord;
use super::player::PinotPlayer;
use super::spool::{SpoolDir, SpoolKind};
use super::wire::WireFrame;
use super::wire_frag::WireReassembler;
use super::Codec;
use crate::{Error, Result};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// Tracks a receiver's contiguous durable seal watermark separately from its
/// disposable provisional live tail and in-flight fragmented transfers.
pub struct SpoolReplica {
    pub durable: SpoolDir,
    durable_watermark: u64,
    rows: u16,
    cols: u16,
    codec: Codec,
    rx: Vec<u8>,
    reasm: WireReassembler,
    provisional_frames: Vec<Vec<u8>>,
    staged: BTreeMap<u64, (SpoolKind, Vec<u8>)>,
    pub live_player: PinotPlayer,
    allow_cold_offset: bool,
}

impl SpoolReplica {
    pub fn open(dir: &Path, rows: u16, cols: u16, codec: Codec) -> io::Result<Self> {
        let durable = SpoolDir::open_or_create(dir, rows, cols, codec)?;
        let durable_watermark = durable.confirmed_offset();
        let live_player = if durable.chunk_count() > 0 {
            durable
                .assemble_archive()
                .map(PinotPlayer::from_archive)
                .unwrap_or_else(|_| PinotPlayer::from_archive(PinotArchive::new(rows, cols, codec)))
        } else {
            PinotPlayer::from_archive(PinotArchive::new(rows, cols, codec))
        };
        Ok(Self {
            durable,
            durable_watermark,
            rows,
            cols,
            codec,
            rx: Vec::new(),
            reasm: WireReassembler::new(),
            provisional_frames: Vec::new(),
            staged: BTreeMap::new(),
            live_player,
            allow_cold_offset: true,
        })
    }

    pub const fn durable_watermark(&self) -> u64 {
        self.durable_watermark
    }

    pub fn provisional_frame_count(&self) -> usize {
        self.provisional_frames.len()
    }

    pub fn has_partial_fragment(&self) -> bool {
        self.reasm.has_pending()
    }

    pub fn staged_gap_count(&self) -> usize {
        self.staged.len()
    }

    /// Feed raw `PNSTRM01` bytes (including `DN_FRAG` slices), returning durable
    /// watermark ACKs to emit to the surviving holder.
    pub fn on_wire_bytes(&mut self, bytes: &[u8]) -> Result<Vec<u64>> {
        self.rx.extend_from_slice(bytes);
        let mut acks = Vec::new();
        while let Some(frame) = self.reasm.decode_next(&mut self.rx)? {
            if let Some(ack) = self.apply_frame(frame)? {
                acks.push(ack);
            }
        }
        Ok(acks)
    }

    fn apply_frame(&mut self, frame: WireFrame) -> Result<Option<u64>> {
        match frame {
            WireFrame::Welcome(w) => {
                self.rows = w.rows;
                self.cols = w.cols;
                self.live_player =
                    PinotPlayer::from_archive(PinotArchive::new(w.rows, w.cols, self.codec));
                Ok(None)
            }
            WireFrame::Frame(b) => {
                if let Ok((rec, _)) = BeatRecord::decode(&b, 0) {
                    let _ = self.live_player.apply_forward(&rec);
                }
                self.provisional_frames.push(b);
                Ok(None)
            }
            WireFrame::SpoolChunk { offset, kind, data } => {
                let sk = SpoolKind::from_u8(kind).ok_or(Error::Corrupt)?;
                SpoolDir::validate_chunk(sk, &data)?;
                if offset <= self.durable_watermark {
                    // Idempotent duplicate: never mutate durable state, re-ACK watermark.
                    return Ok(Some(self.durable_watermark));
                }
                let expected = self.durable_watermark.saturating_add(1);
                let cold_ok = self.allow_cold_offset
                    && self.durable_watermark == 0
                    && self.durable.chunk_count() == 0
                    && self.staged.is_empty();
                if offset == expected || cold_ok {
                    let wm = self
                        .durable
                        .store_contiguous(offset, sk, &data)
                        .map_err(|_| Error::Io)?;
                    self.durable_watermark = wm;
                    while let Some((nk, nd)) = self.staged.remove(&self.durable_watermark.saturating_add(1)) {
                        let next_off = self.durable_watermark.saturating_add(1);
                        self.durable_watermark = self
                            .durable
                            .store_contiguous(next_off, nk, &nd)
                            .map_err(|_| Error::Io)?;
                    }
                    self.provisional_frames.clear();
                    return Ok(Some(self.durable_watermark));
                }
                // Out-of-order chunk behind a gap: hold in memory without advancing ack.offset.
                self.staged.entry(offset).or_insert((sk, data));
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// Discard unsealed provisional live tail, half-received `DN_FRAG` transfers,
    /// and out-of-order gap entries; roll `live_player` back to the last durable seal.
    pub fn on_disconnect(&mut self) -> u64 {
        self.reasm.reset();
        self.rx.clear();
        self.provisional_frames.clear();
        self.staged.clear();
        self.live_player = if self.durable.chunk_count() > 0 {
            self.durable
                .assemble_archive()
                .map(PinotPlayer::from_archive)
                .unwrap_or_else(|_| {
                    PinotPlayer::from_archive(PinotArchive::new(self.rows, self.cols, self.codec))
                })
        } else {
            PinotPlayer::from_archive(PinotArchive::new(self.rows, self.cols, self.codec))
        };
        self.durable_watermark
    }

    /// Reopen the durable spool directory from disk and assemble the authoritative archive.
    pub fn reopen_archive(&self) -> Result<PinotArchive> {
        let sp = SpoolDir::open_or_create(self.durable.dir(), self.rows, self.cols, self.codec)
            .map_err(|_| Error::Io)?;
        sp.assemble_archive()
    }
}
