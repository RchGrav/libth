//! `StreamClient` — Live incremental Format 6 decoder, state mirror, and `.th6` archiver.

use std::path::Path;

use super::super::chunk::LeadIn;
use super::super::frame::Frame;
use super::super::moves::{Glyphs, Pen, OP_DEFINE, OP_SLICE};
use super::super::play::Player;
use super::super::receive::Receiver;
use super::super::Rd;
use super::wire::{Bootstrap, ServerHello, StreamPacket};
use crate::cell::Cell as StateCell;
use crate::state::State;
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChunkPhase {
    Definitions,
    SliceKeyframe,
    Moves,
}

/// Receives a live Format 6 stream, maintaining the exact 6-layer `Frame`
/// incrementally as `TailDelta` packets arrive and optionally archiving a
/// lossless `.th6` recording on the client.
pub struct StreamClient {
    hello: Option<ServerHello>,
    frame: Frame,
    last_full: Option<Frame>,
    glyphs: Glyphs,
    base_glyphs: u32,
    chunk_has_full: bool,
    player: Player,
    chunk_start_ns: Option<u64>,
    phase: ChunkPhase,
    tail_offset: u32,
    archiver: Option<Receiver>,
    archive_base: Option<u64>,
    ended: Option<(u64, i32)>,
}

impl Default for StreamClient {
    fn default() -> Self {
        Self::new(24, 80)
    }
}

impl StreamClient {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            hello: None,
            frame: Frame::new(rows.max(1), cols.max(1)),
            last_full: None,
            glyphs: Glyphs::default(),
            base_glyphs: super::super::moves::FIRST_DEFINED,
            chunk_has_full: false,
            player: Player::default(),
            chunk_start_ns: None,
            phase: ChunkPhase::Definitions,
            tail_offset: 0,
            archiver: None,
            archive_base: None,
            ended: None,
        }
    }

    /// Enables local `.th6` archival of sealed chunks received over the stream.
    pub fn enable_archive(&mut self, path: &Path, origin_ns: u64, zstd_level: i32) -> Result<()> {
        if !path.exists() {
            let mut f = super::super::save::private()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)
                .map_err(|_| Error::Io)?;
            use std::io::Write;
            f.write_all(super::super::file::FILE_MAGIC).map_err(|_| Error::Io)?;
            f.write_all(&origin_ns.to_le_bytes()).map_err(|_| Error::Io)?;
        }
        self.archiver = Some(Receiver::open(path, zstd_level)?);
        self.archive_base = None;
        Ok(())
    }

    pub fn hello(&self) -> Option<&ServerHello> { self.hello.as_ref() }
    pub fn frame(&self) -> &Frame { &self.frame }
    pub fn mouse_state(&self) -> super::super::mouse::MouseState { self.frame.mouse }
    pub fn glyphs(&self) -> &Glyphs { &self.glyphs }
    pub fn bells(&self) -> u32 { self.player.bells }
    pub fn ended(&self) -> Option<(u64, i32)> { self.ended }

    /// Whether the active remote screen currently requests terminal mouse reporting (`BM6T` bit 1).
    pub fn mouse_reporting(&self) -> bool {
        self.frame.mouse_reporting()
    }

    /// Remote window title extracted from `BM6T` extra metadata, if present.
    pub fn title(&self) -> Option<&str> {
        if self.frame.extra.starts_with(b"\0BM6T") {
            let (_, _, title) = super::super::regions::metadata(&self.frame);
            return std::str::from_utf8(title).ok();
        }
        self.hello.as_ref().map(|h| h.title.as_str())
    }

    /// Applies one incoming `StreamPacket` from the server.
    pub fn apply(&mut self, pkt: StreamPacket) -> Result<()> {
        match pkt {
            StreamPacket::ServerHello(h) => {
                if usize::from(h.rows) * usize::from(h.cols) > super::super::frame::MAX_CELLS {
                    return Err(Error::BudgetExceeded);
                }
                if self.chunk_start_ns.is_none() {
                    self.frame = Frame::new(h.rows.max(1), h.cols.max(1));
                }
                self.hello = Some(h);
                Ok(())
            }
            StreamPacket::Bootstrap(b) => self.apply_bootstrap(*b),
            StreamPacket::TailDelta { chunk_start_ns, base, offset, bytes } => {
                self.apply_tail_delta(chunk_start_ns, base, offset, &bytes)
            }
            StreamPacket::ChunkSealed(record) => {
                let lead = LeadIn::parse(&record)?;
                let c = super::super::chunk::Chunk::parse(&record)?.0;
                self.chunk_has_full = lead.map != 0;
                if self.chunk_start_ns == Some(lead.start_ns) {
                    // Closing can append writes after the last live publication.
                    // Consume only the suffix so bells and other events fire once.
                    let rest = c.body().get(self.tail_offset as usize..).ok_or(Error::Corrupt)?;
                    self.apply_tail_delta(lead.start_ns, lead.base, self.tail_offset, rest)?;
                    if self.chunk_has_full {
                        self.base_glyphs = self.glyphs.len();
                    }
                } else {
                    let base = self.last_full.clone();
                    if lead.map != 0 {
                        let top_full = (15 - lead.map.leading_zeros()) as usize;
                        let mut rd_full = Rd::new(c.slice_record(top_full));
                        self.last_full = Some(Frame::decode(&mut rd_full, base.as_ref())?);
                    }
                    let last_slice = c.slices() - 1;
                    let mut p = Player::default();
                    let mut rd = Rd::new(c.slice_record(last_slice));
                    let kf_base = if (lead.map >> last_slice) & 1 != 0 { None } else { self.last_full.as_ref().or(base.as_ref()) };
                    let mut f = Frame::decode(&mut rd, kf_base)?;
                    p.run(&mut rd, &mut f, c.glyphs(), u32::MAX, None)?;
                    self.frame = f;
                    self.glyphs = c.glyphs().clone();
                    if lead.map != 0 {
                        self.base_glyphs = self.glyphs.len();
                    }
                }
                if let Some(ref mut rx) = self.archiver {
                    if lead.base.is_some_and(|(start, _)| self.archive_base != Some(start)) {
                        // A viewer can attach after the referenced keyframe.
                        // Materialize only the missing starting screen. Retain
                        // every original move, order, glyph and beat offset.
                        let base = self.last_full.as_ref().ok_or(Error::Corrupt)?;
                        let (start, pos) = c.diff_at_with_pos(0, base)?;
                        let mut body = vec![OP_SLICE];
                        start.encode_full(&mut body);
                        body.extend_from_slice(&c.body()[pos..]);
                        let standalone = super::super::chunk::seal(
                            lead.start_ns, None, body, &[1], 1, c.glyphs(),
                        )?;
                        rx.chunk(&standalone)?;
                    } else {
                        rx.chunk(&record)?;
                        if lead.base.is_none() {
                            self.archive_base = Some(lead.start_ns);
                        }
                    }
                }
                Ok(())
            }
            StreamPacket::End { end_ns, exit_code } => {
                self.ended = Some((end_ns, exit_code));
                if let Some(rx) = self.archiver.take() {
                    rx.finish(end_ns)?;
                }
                Ok(())
            }
            StreamPacket::Pong(_) | StreamPacket::ClientHello(_) | StreamPacket::Input(_) | StreamPacket::Ping(_) => {
                Ok(())
            }
        }
    }

    fn apply_bootstrap(&mut self, b: Bootstrap) -> Result<()> {
        let mut g = Glyphs::default();
        for text in &b.defined_glyphs {
            g.define(text)?;
        }
        let mut rd_cur = Rd::new(&b.current_frame);
        let current = Frame::decode(&mut rd_cur, None)?;
        let full = match b.full_keyframe {
            Some(ref bytes) => {
                let mut rd_kf = Rd::new(bytes);
                Some(Frame::decode(&mut rd_kf, None)?)
            }
            None => None,
        };

        self.glyphs = g;
        self.base_glyphs = b.base_glyphs;
        self.chunk_has_full = full.is_some();
        self.frame = current;
        self.last_full = full;
        self.chunk_start_ns = Some(b.chunk_start_ns);
        self.tail_offset = b.tail_offset;
        self.phase = if b.tail_offset == 0 {
            ChunkPhase::Definitions
        } else {
            ChunkPhase::Moves
        };

        self.player = Player {
            pen: Pen {
                xor: b.pen_xor,
                set: b.pen_set,
                page: b.pen_page,
                last: b.pen_last,
            },
            beat: b.beat_in_slice,
            inside: b.inside_change,
            ..Default::default()
        };
        Ok(())
    }

    fn apply_tail_delta(
        &mut self,
        chunk_start_ns: u64,
        base: Option<(u64, u8)>,
        offset: u32,
        bytes: &[u8],
    ) -> Result<()> {
        if self.chunk_start_ns != Some(chunk_start_ns) {
            if self.chunk_has_full {
                self.base_glyphs = self.glyphs.len();
            }
            if offset != 0 {
                return Err(Error::Corrupt);
            }
            if base.is_some() {
                self.glyphs.truncate(self.base_glyphs);
            } else {
                self.glyphs = Glyphs::default();
                self.last_full = None;
            }
            self.chunk_start_ns = Some(chunk_start_ns);
            self.chunk_has_full = false;
            self.phase = ChunkPhase::Definitions;
            self.tail_offset = 0;
        }
        if offset != self.tail_offset {
            return Err(Error::Corrupt);
        }

        let mut rd = Rd::new(bytes);
        while !rd.end() {
            match self.phase {
                ChunkPhase::Definitions => {
                    let op = rd.byte()?;
                    match op {
                        OP_DEFINE => {
                            let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                            let text = rd.take(n)?;
                            self.glyphs.define(text)?;
                        }
                        OP_SLICE => {
                            self.phase = ChunkPhase::SliceKeyframe;
                        }
                        _ => return Err(Error::Corrupt),
                    }
                }
                ChunkPhase::SliceKeyframe => {
                    let is_full = rd.b.get(rd.i).ok_or(Error::Corrupt)? & 1 != 0;
                    let next = Frame::decode(&mut rd, self.last_full.as_ref())?;
                    if is_full {
                        self.last_full = Some(next.clone());
                        self.chunk_has_full = true;
                    }
                    self.frame = next;
                    self.player = Player::default();
                    self.phase = ChunkPhase::Moves;
                }
                ChunkPhase::Moves => {
                    self.player.run_defining(&mut rd, &mut self.frame, &mut self.glyphs, u32::MAX, None)?;
                    if self.player.slice_ended {
                        self.phase = ChunkPhase::SliceKeyframe;
                    }
                }
            }
        }
        self.tail_offset = self.tail_offset.checked_add(bytes.len() as u32).ok_or(Error::BudgetExceeded)?;
        Ok(())
    }

    /// Copies the active screen of `self.frame` into a `th::state::State` for programmatic consumers.
    pub fn fill_state(&self, out: &mut State) -> Result<()> {
        let f = &self.frame;
        if out.dims() != (u32::from(f.cols), u32::from(f.rows)) {
            out.resize(u32::from(f.cols), u32::from(f.rows))?;
        }
        let s = usize::from(f.active);
        out.set_active_buffer(f.active)?;
        for r in 0..f.rows {
            for c in 0..f.cols {
                let idx = f.index(r, c);
                let cell = f.screens[s].cell(idx);
                let prev = (c > 0).then(|| f.screens[s].cell(idx - 1));
                let sc: StateCell = state_cell_from_glyphs(&self.glyphs, &cell, prev.as_ref())?;
                out.set_cell(f.active, u32::from(r), u32::from(c), &sc)?;
            }
        }
        Ok(())
    }
}

fn state_cell_from_glyphs(
    glyphs: &Glyphs,
    cell: &super::super::Cell,
    prev: Option<&super::super::Cell>,
) -> Result<StateCell> {
    use super::super::{L_ATTR, L_BG, L_FG, L_GLYPH, L_UNDERLINE_COLOR};
    use crate::cell::ROLE_LEADING;
    use crate::style::{Color, Style};

    let color = |v: u32| -> Color {
        match v {
            0 => Color::default(),
            1..=256 => Color::indexed((v - 1) as u8),
            _ => Color::default(),
        }
    };
    let style = |c: &super::super::Cell| -> Style {
        Style {
            flags: c[L_ATTR] & 0xff,
            underline: ((c[L_ATTR] >> 8) & 7) as u8,
            fg: color(c[L_FG]),
            bg: color(c[L_BG]),
            underline_color: color(c[L_UNDERLINE_COLOR]),
            hyperlink_id: 0,
        }
    };
    let text = glyphs.text(cell[L_GLYPH]).unwrap_or(&[]);
    if !text.is_empty() {
        let width = if ((cell[L_ATTR] >> 12) & 3) == 2 { 2 } else { 1 };
        Ok(StateCell {
            role: ROLE_LEADING,
            width,
            meaningful: true,
            style: style(cell),
            text: text.to_vec(),
        })
    } else if prev.is_some_and(|p| ((p[L_ATTR] >> 12) & 3) == 2 && p[L_GLYPH] != 0) {
        Ok(StateCell::continuation(style(prev.unwrap())))
    } else {
        Ok(StateCell {
            style: Style { bg: color(cell[L_BG]), ..Style::default() },
            ..StateCell::empty()
        })
    }
}
