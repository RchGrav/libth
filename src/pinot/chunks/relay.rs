//! The shim carries timed live transitions. The receiver derives its own
//! full pictures, direct differences, spare keyframes, and inverse metadata.
use super::{
    writer::{Source, SpareState},
    *,
};
#[path = "relay_render.rs"]
mod relay_render;
#[path = "relay_store.rs"]
mod relay_store;
use relay_render::render;
use relay_store::{check_size, cost, inverse, store};
use crate::pinot::{
    block::{flags, BeatOp},
    player::PinotPlayer,
    wire::{decode_history_slice, TimedFrameKind, WireFrame},
    wire_frag::WireReassembler,
    Codec,
};

pub(crate) fn spool(root: &Path, session: u64) -> io::Result<ChunkWriter> {
    match fs::DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && root.symlink_metadata()?.is_dir() => {
        }
        Err(e) => return Err(e),
    }
    let path = root.join(format!("{session:016x}"));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    ChunkWriter::new(&path, session)
}

#[derive(Default)]
pub(crate) struct Receiver {
    fragments: WireReassembler,
    session: Option<u64>,
    player: Option<PinotPlayer>,
    writer: Option<ChunkWriter>,
    last: Option<u64>,
    stream: usize,
    base_len: usize,
    last_rotate_kf: Option<Vec<u8>>,
    modes: u16,
}

impl Receiver {
    pub(crate) fn checkpoint(&mut self) -> io::Result<()> {
        if self.fragments.has_pending() {
            return Err(invalid());
        }
        if let Some(writer) = self.writer.as_mut() {
            writer.checkpoint()?;
        }
        Ok(())
    }

    pub fn seal(&mut self) -> io::Result<()> {
        if self.fragments.has_pending() {
            return Err(invalid());
        }
        if let Some(mut w) = self.writer.take() {
            w.seal()?;
            w.checkpoint()?;
        }
        Ok(())
    }

    pub fn receive(&mut self, root: Option<&Path>, packet: &[u8]) -> io::Result<Vec<u8>> {
        let (id, body) = packet.split_first_chunk::<8>().ok_or_else(invalid)?;
        let id = u64::from_le_bytes(*id);
        let (wire, n) = WireFrame::decode(body)
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        if n != body.len() {
            return Err(invalid());
        }
        if self.session != Some(id) {
            self.seal()?;
            *self = Self {
                session: Some(id),
                ..Default::default()
            };
            if let Some(dir) = root
                .map(|r| r.join(format!("{id:016x}")))
                .filter(|d| d.is_dir())
            {
                if !dir.symlink_metadata()?.is_dir() {
                    return Err(invalid());
                }
                if fs::read_dir(&dir)?.next().is_some() {
                    let (writer, archive, last) = ChunkWriter::resume(&dir, id)?;
                    let mut p = PinotPlayer::from_archive(archive);
                    p.seek_beat(last).map_err(|_| invalid())?;
                    let (kb, ki) = p
                        .archive
                        .blocks
                        .iter()
                        .enumerate()
                        .rev()
                        .find_map(|(bi, b)| {
                            b.records
                                .iter()
                                .rposition(|r| r.is_keyframe())
                                .map(|ri| (bi, ri))
                        })
                        .ok_or_else(invalid)?;
                    self.base_len = p.archive.blocks[kb].records[ki]
                        .keyframe
                        .as_ref()
                        .map_or(0, |k| 16 + k.spatial_snapshot.len());
                    self.stream = 0;
                    for (bi, b) in p.archive.blocks.iter().enumerate().skip(kb) {
                        let lo = if bi == kb { ki } else { 0 };
                        for r in &b.records[lo..] {
                            if r.is_keyframe() {
                                self.stream = 0;
                            } else if !r.holds_picture()
                                && r.differential.as_ref().is_some_and(|d| d.spatial_h > 0)
                            {
                                self.stream = if (r.flags & flags::LIVE_STEP) == 0 {
                                    0
                                } else {
                                    self.stream.saturating_add(cost(r))
                                };
                            }
                        }
                    }
                    for (i, line) in std::mem::take(&mut p.archive.logical.lines)
                        .into_iter()
                        .enumerate()
                    {
                        p.line_overlay.entry(i).or_insert(line);
                    }
                    self.player = Some(p);
                    self.writer = Some(writer);
                    self.last = Some(last);
                } else {
                    self.writer = Some(ChunkWriter::new(&dir, id)?);
                }
            }
            if let Some(w) = self.writer.as_mut() {
                w.track_ack();
            }
            if self.player.is_none() && !matches!(wire, WireFrame::Welcome(_)) {
                return Err(invalid());
            }
        }
        let Some(wire) = self.fragments.feed_frame(wire).map_err(|_| invalid())? else {
            return Ok(vec![]);
        };
        match wire {
            WireFrame::Welcome(w) => {
                check_size(w.rows, w.cols)?;
                if self.player.is_none() {
                    let mut p =
                        PinotPlayer::from_archive(PinotArchive::new(w.rows, w.cols, Codec::Stored));
                    p.active_thalt = w.active_thalt;
                    self.player = Some(p);
                    if self.writer.is_none() {
                        self.writer = root.map(|root| spool(root, id)).transpose()?;
                    }
                }
                let diff = self.modes ^ w.term_modes;
                self.modes = w.term_modes;
                let mut out = Vec::new();
                for (bit, mode) in [
                    (0, 1),
                    (2, 2004),
                    (3, 1000),
                    (4, 1002),
                    (5, 1003),
                    (6, 1006),
                    (7, 1004),
                    (8, 1049),
                ] {
                    if diff & (1 << bit) != 0 {
                        let cmd = if w.term_modes & (1 << bit) != 0 {
                            'h'
                        } else {
                            'l'
                        };
                        write!(&mut out, "\x1b[?{mode}{cmd}")?;
                    }
                }
                Ok(out)
            }
            WireFrame::History(data) => {
                let (_, _, links, _) = decode_history_slice(&data).map_err(|_| invalid())?;
                let p = self.player.as_mut().ok_or_else(invalid)?;
                if links.len() < p.archive.logical.osc8.len() {
                    return Err(invalid());
                }
                p.archive.logical.osc8 = links;
                Ok(vec![])
            }
            WireFrame::TimedFrame {
                kind: kind @ (TimedFrameKind::Live | TimedFrameKind::LiveResync),
                abs_tick,
                frame_bytes,
                ..
            } => {
                let beat = abs_tick >> 4;
                let f = record(&frame_bytes, beat)?;
                if self.last.is_some_and(|v| v >= beat) {
                    let p = self.player.as_ref().ok_or_else(invalid)?;
                    let block = p
                        .archive
                        .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                        .ok_or_else(invalid)?;
                    let prior = block.get_beat(f.beat_in_block).ok_or_else(invalid)?;
                    if prior.cursor != f.cursor || (f.is_keyframe() && prior.keyframe != f.keyframe)
                    {
                        return Err(invalid());
                    }
                    return Ok(vec![]);
                }
                if self.last.is_none() && !f.is_keyframe() {
                    return Err(invalid());
                }
                let p = self.player.as_mut().ok_or_else(invalid)?;
                let plain = p.spatial.h_spatial == 0;
                if let Some(k) = &f.keyframe {
                    check_size(k.term_rows, k.term_cols)?;
                    if k.spatial_h > k.term_rows {
                        return Err(invalid());
                    }
                }
                for op in &f.ops {
                    if let BeatOp::SpatialResize {
                        new_w,
                        new_term_rows,
                        new_h_spatial,
                        ..
                    } = op
                    {
                        check_size(*new_term_rows, *new_w)?;
                        if new_h_spatial > new_term_rows {
                            return Err(invalid());
                        }
                    }
                }
                if self.writer.is_some() {
                    inverse(p, &f)?;
                }
                p.apply_forward(&f).map_err(|_| invalid())?;
                if let Some(writer) = self.writer.as_mut() {
                    let open_chunk = writer.will_open_new_chunk(beat);
                    let stored = store(
                        p,
                        &f,
                        open_chunk,
                        &mut self.stream,
                        &mut self.base_len,
                        &mut self.last_rotate_kf,
                    )?;
                    writer.track_ack();
                    let spare = (!stored.is_keyframe())
                        .then(|| SpareState::capture(&p.spatial, &p.glyphs, p.active_thalt, p.mouse_mode));
                    writer.write(Source {
                        beat,
                        initial: (p.archive.initial_rows, p.archive.initial_cols, 0),
                        active_thalt: p.active_thalt,
                        stored: &stored,
                        transport: &f,
                        stream: self.stream,
                        undo: p.archive.undo.bytes(),
                        links: &p.archive.logical.osc8,
                        newcomers: p.glyphs.newcomers(),
                        spare,
                    })?;
                }
                self.last = Some(beat);
                if kind == TimedFrameKind::LiveResync {
                    return Ok(vec![]);
                }
                Ok(render(p, &f, plain))
            }
            _ => Err(invalid()),
        }
    }
}
