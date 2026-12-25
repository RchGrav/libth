//! The shim carries timed live transitions. The receiver derives its own
//! full pictures, direct differences and inverse metadata from that stream.
use super::{sidecar::SidecarEntry, writer::Source, *};
#[path = "relay_render.rs"]
mod relay_render;
use relay_render::render;
use crate::pinot::{
    block::{flags, BeatOp, KeyframeHeader},
    player::PinotPlayer,
    rle, rotation,
    undo::UndoEntry,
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
                        .find_map(|(bi, b)| b.records.iter().rposition(|r| r.is_keyframe()).map(|ri| (bi, ri)))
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
                            } else if !r.holds_picture() && r.differential.as_ref().is_some_and(|d| d.spatial_h > 0) {
                                self.stream = if (r.flags & flags::LIVE_STEP) == 0 { 0 } else { self.stream.saturating_add(cost(r)) };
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
                    let mut p = PinotPlayer::from_archive(PinotArchive::new(
                        w.rows,
                        w.cols,
                        Codec::Stored,
                    ));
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
            WireFrame::Sidecar { hour, data } => {
                crate::zstd_native::decompress_concatenated(&data, 64 << 20).map_err(|_| invalid())?;
                if let Some(dir) = root.map(|r| r.join(format!("{id:016x}"))) {
                    let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
                    let path = super::sidecar::sidecar_path(&dir, hour);
                    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
                    let mut file = unique(&tmp)?;
                    let res = file.write_all(&data).and_then(|_| file.sync_all()).and_then(|_| fs::rename(&tmp, &path));
                    if res.is_err() {
                        let _ = fs::remove_file(&tmp);
                    }
                    res?;
                }
                Ok(vec![])
            }
            WireFrame::TimedFrame {
                kind: kind @ (TimedFrameKind::Live | TimedFrameKind::LiveResync),
                abs_tick,
                frame_bytes,
                ..
            } => {
                let beat = abs_tick >> 6;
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
                // Save only touched inverse metadata while the old values
                // are still available. The sender's PNUN is never needed.
                if self.writer.is_some() {
                    inverse(p, &f)?;
                }
                p.apply_forward(&f).map_err(|_| invalid())?;
                if let Some(writer) = self.writer.as_mut() {
                    let open_chunk = writer.will_open_new_chunk(beat);
                    let stored = store(
                        p, &f, open_chunk, &mut self.stream, &mut self.base_len, &mut self.last_rotate_kf,
                    )?;
                    writer.track_ack();
                    let sidecar = (open_chunk && !stored.is_keyframe()).then(|| {
                        let mut tails = Vec::new();
                        for (&lid, l) in &p.line_overlay {
                            if l.is_concealed() {
                                tails.push((p.active_thalt, lid as u64, l.cut_len, l.canonical_tail.clone(), l.canonical_tail_spans.clone()));
                            }
                        }
                        SidecarEntry::from_grid(
                            0,
                            beat,
                            p.active_thalt,
                            vec![(p.active_thalt, p.logical_head, p.logical_tail_bytes)],
                            tails,
                            p.glyphs.entries().to_vec(),
                            &p.spatial.grid,
                            p.spatial.term_rows,
                            p.spatial.term_cols,
                            p.spatial.flags,
                            p.mouse_mode,
                            p.spatial.cursor,
                        )
                    });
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
                        sidecar,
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

fn check_size(rows: u16, cols: u16) -> io::Result<()> {
    if rows == 0
        || cols == 0
        || rows > 1024
        || cols > 1024
        || u32::from(rows) * u32::from(cols) > 262144
    {
        return Err(invalid());
    }
    Ok(())
}

fn inverse(p: &mut PinotPlayer, f: &BeatRecord) -> io::Result<()> {
    let mut resized = false;
    for op in &f.ops {
        let entry = match op {
            BeatOp::LogicalPatch {
                target_line_id: id, ..
            } => {
                let old = p.get_line(*id as usize).ok_or_else(invalid)?.clone();
                UndoEntry::LogicalPatch {
                    target_line_id: *id,
                    old_version: old.version,
                    prev_undo_off: old.prev_undo_off,
                    old_line: old,
                }
            }
            BeatOp::LogicalSplice {
                target_line_id,
                prefix,
                old_bytes,
                new_bytes,
                ..
            } => UndoEntry::LogicalSplice {
                target_line_id: *target_line_id,
                prefix: *prefix,
                old_bytes: old_bytes.clone(),
                new_len: new_bytes.len() as u32,
            },
            BeatOp::LogicalTruncate {
                old_count,
                new_count,
                ..
            } => UndoEntry::LogicalTruncate {
                old_head: *old_count,
                new_head: *new_count,
            },
            BeatOp::LogicalReflow { op, .. } => UndoEntry::LogicalReflow(op.inverted()),
            BeatOp::ThaltSwitch { delta } => UndoEntry::ThaltSwitch { delta: *delta },
            BeatOp::SpatialResize { .. } if !resized => {
                resized = true;
                let s = &p.spatial;
                UndoEntry::SpatialResize {
                    old_w: s.term_cols,
                    old_h_spatial: s.h_spatial,
                    old_term_rows: s.term_rows,
                    old_flags: s.flags,
                    old_planes: vec![],
                }
            }
            _ => continue,
        };
        p.archive.undo.push(&entry);
    }
    let through = f
        .keyframe
        .as_ref()
        .map(|k| k.undo_arena_offset)
        .or_else(|| f.differential.as_ref().map(|d| d.undo_arena_offset));
    if through != Some(p.archive.undo.byte_len() + 1) {
        return Err(invalid());
    }
    Ok(())
}
fn cost(f: &BeatRecord) -> usize {
    f.ops
        .iter()
        .map(|op| match op {
            BeatOp::SpatialXor(v) => v.len(),
            BeatOp::SpatialRotate {
                top,
                bot,
                k,
                xor_payload,
            } => rotation::cost(*top, *bot, *k, xor_payload.len()),
            BeatOp::SubBeat(steps) => steps.iter().map(|s| s.payload.len()).sum(),
            _ => 0,
        })
        .sum()
}

fn store(
    p: &mut PinotPlayer,
    f: &BeatRecord,
    open_chunk: bool,
    stream: &mut usize,
    base_len: &mut usize,
    last_rotate_kf: &mut Option<Vec<u8>>,
) -> io::Result<BeatRecord> {
    if f.is_keyframe() {
        let stored = f.archived_copy();
        *base_len = stored.keyframe.as_ref().map_or(0, |k| 16 + k.spatial_snapshot.len());
        *stream = 0;
        *last_rotate_kf = None;
        return Ok(stored);
    }
    if p.spatial.h_spatial == 0 || (!open_chunk && f.holds_picture()) {
        return Ok(f.archived_copy());
    }
    let s = &p.spatial;
    let base = p.base.as_mut().ok_or_else(invalid)?;
    let next_stream = stream.saturating_add(cost(f));
    let sender_repacked = (f.flags & flags::REPACK_GLYPHS) != 0;
    let rotated = f
        .ops
        .iter()
        .any(|op| matches!(op, BeatOp::SpatialRotate { .. }));
    let direct = if sender_repacked {
        Vec::new()
    } else {
        rotation::direct(
            &mut base.3,
            &s.grid,
            None,
            rotated,
            last_rotate_kf.as_deref(),
        )
    };
    *last_rotate_kf =
        (direct.first() == Some(&crate::pinot::block::opcode::SPATIAL_ROTATE)).then(|| direct.clone());
    if sender_repacked || (*base_len > 0 && 2 * direct.len() > *base_len) {
        let mut raw = f.clone();
        raw.flags &= !(flags::LIVE_STEP | flags::REPACK_GLYPHS);
        let mut r = raw.archived_copy();
        let d = r.differential.take().ok_or_else(invalid)?;
        let snap = if sender_repacked {
            rle::encode_combined_keyframe(&s.grid, &p.glyphs)
        } else {
            let mut g_copy = s.grid.clone();
            let mut gl_copy = p.glyphs.clone();
            gl_copy.repack_from_grid(&mut g_copy);
            rle::encode_combined_keyframe(&g_copy, &gl_copy)
        };
        let k = KeyframeHeader {
            logical_line_head: d.logical_line_head,
            logical_tail_bytes: d.logical_tail_bytes,
            undo_arena_offset: d.undo_arena_offset,
            active_thalt: p.active_thalt,
            term_rows: s.term_rows,
            term_cols: s.term_cols,
            spatial_h: s.h_spatial,
            spatial_flags: s.flags,
            mouse_mode: p.mouse_mode,
            spatial_snapshot: snap,
        };
        *base_len = 16 + k.spatial_snapshot.len();
        base.2.clone_from(&k.spatial_snapshot);
        base.3.copy_from(&s.grid);
        r.keyframe = Some(k);
        r.flags = flags::KEYFRAME;
        r.mouse_mode = None;
        r.glyph_adds.clear();
        r.glyphs = None;
        *stream = 0;
        *last_rotate_kf = None;
        return Ok(r);
    }
    if open_chunk || direct.len() < next_stream {
        let mut raw = f.clone();
        raw.flags &= !flags::LIVE_STEP;
        let mut stored = raw.archived_copy();
        stored.differential.as_mut().ok_or_else(invalid)?.diff_from_kf = direct;
        *stream = 0;
        return Ok(stored);
    }
    *stream = next_stream;
    Ok(f.archived_copy())
}
