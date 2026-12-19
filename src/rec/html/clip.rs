//! Rebuild a selected interval from its initial visible screen and original
//! moves. An HTML player can be inspected, so hidden bytes outside the clip
//! cannot be left in a reference checkpoint, a glyph table or a later beat.

use super::super::chunk::{seal, Chunk};
use super::super::frame::Frame;
use super::super::moves::*;
use super::super::play::Player;
use super::super::{Cell, Rd, L_GLYPH};
use super::Recording;
use crate::{Error, Result, BEAT_NS};

struct Output {
    frame: Frame,
    writer: MoveWriter,
    glyphs: Glyphs,
    body: Vec<u8>,
    hidden: Option<u8>,
}

fn remap(mut cell: Cell, src: &Glyphs, dst: &mut Glyphs) -> Result<Cell> {
    let id = cell[L_GLYPH];
    if id >= FIRST_DEFINED {
        let text = src.text(id).ok_or(Error::Corrupt)?;
        cell[L_GLYPH] = match dst.find(text) {
            Some(id) => id,
            None => dst.define(text)?,
        };
    }
    Ok(cell)
}

impl Output {
    fn start(src: &Frame, table: &Glyphs) -> Result<Self> {
        let mut glyphs = Glyphs::default();
        let mut frame = Frame::new(src.rows, src.cols);
        frame.cursor = src.cursor;
        frame.cursor_flags = src.cursor_flags;
        frame.extra.clone_from(&src.extra);
        frame.mouse = src.mouse;
        frame.active = src.active;
        let screen = usize::from(src.active);
        for i in 0..src.cells() {
            let cell = remap(src.screens[screen].cell(i), table, &mut glyphs)?;
            frame.screens[screen].set(i, &cell);
        }
        let mut body = vec![OP_SLICE];
        frame.encode_full(&mut body);
        Ok(Self {
            frame,
            body,
            glyphs,
            writer: MoveWriter::default(),
            hidden: Some(1 - src.active),
        })
    }

    fn write(&mut self, src: &Frame, table: &Glyphs, row: u16, start: u16, end: u16) -> Result<()> {
        let screen = &src.screens[usize::from(src.active)];
        for col in start..end {
            let cell = remap(screen.cell(src.index(row, col)), table, &mut self.glyphs)?;
            self.writer
                .write(&mut self.body, &mut self.frame, row, col, &[cell])?;
        }
        Ok(())
    }

    fn apply(
        &mut self,
        bytes: &[u8],
        src: &Frame,
        table: &Glyphs,
        cursor: (u16, u16),
        inside: bool,
    ) -> Result<()> {
        match bytes[0] {
            // Recompute XOR values against the clip's own glyph numbers.
            0..=223 | OP_GLYPH | OP_REPEAT => {
                self.write(src, table, cursor.0, cursor.1, src.cursor.1)?;
                self.writer
                    .go(&mut self.body, &mut self.frame, src.cursor.0, src.cursor.1);
            }
            OP_DEFINE | OP_SET..=232 | OP_PAGE | OP_XOR => {}
            OP_SCREEN if self.hidden == Some(src.active) => {
                // The inactive buffer only becomes public on its first use.
                if !inside {
                    MoveWriter::one(&mut self.body);
                }
                self.writer
                    .screen(&mut self.body, &mut self.frame, src.active != 0);
                self.hidden = None;
                for row in 0..src.rows {
                    self.write(src, table, row, 0, src.cols)?;
                }
                self.writer
                    .go(&mut self.body, &mut self.frame, src.cursor.0, src.cursor.1);
                if !inside {
                    MoveWriter::one(&mut self.body);
                }
            }
            _ => {
                // Keep timing, movement, atomic groups, wraps, mouse, bell
                // and geometry byte-for-byte. Neither glyph mapping nor pen
                // state is needed to apply these operations.
                let mut rd = Rd::new(&bytes[1..]);
                Player::default().apply(bytes[0], &mut rd, &mut self.frame, &self.glyphs, None)?;
                self.body.extend_from_slice(bytes);
            }
        }
        Ok(())
    }
}

pub(super) fn trim(
    rec: &mut Recording,
    chunk: &Chunk,
    from: u64,
    to: u64,
    end: u64,
) -> Result<(u64, Vec<u8>)> {
    let (mut frame, pos) = if let Some((base, slice)) = chunk.base() {
        let source = Chunk::parse(&rec.record(base)?)?.0;
        let (full, _) = source.full_at_with_pos(slice)?;
        chunk.diff_at_with_pos(0, &full)?
    } else {
        chunk.full_at_with_pos(0)?
    };
    let mut rd = Rd::new(&chunk.body()[pos..]);
    let mut player = Player::default();
    let table = chunk.glyphs();
    // Time belongs to the entire beat. Advance through prior beats without
    // exporting any of their operations or code-page definitions.
    let first = from.saturating_sub(chunk.start_ns).div_ceil(BEAT_NS);
    if first > 0 {
        player.run(
            &mut rd,
            &mut frame,
            table,
            (first - 1).min(u64::from(u32::MAX)) as u32,
            None,
        )?;
    }
    let mut out = Output::start(&frame, table)?;
    let start = chunk.start_ns.max(from);
    let mut beat = u64::from(player.beat);
    let mut emitted = first;
    while !rd.end() {
        let at = rd.i;
        let op = rd.byte()?;
        match op {
            OP_BEAT | OP_BEATS => {
                let n = if op == OP_BEAT { 1 } else { rd.var()? };
                beat = beat.checked_add(n).ok_or(Error::Corrupt)?;
            }
            OP_SLICE => break,
            _ => {
                let time = chunk.start_ns.saturating_add(beat.saturating_mul(BEAT_NS));
                if time > to || (time == to && to < end) {
                    break;
                }
                let skip = beat.checked_sub(emitted).ok_or(Error::Corrupt)?;
                out.writer.beats(
                    &mut out.body,
                    u32::try_from(skip).map_err(|_| Error::Corrupt)?,
                );
                emitted = beat;
                let cursor = frame.cursor;
                player.apply(op, &mut rd, &mut frame, table, None)?;
                out.apply(&rd.b[at..rd.i], &frame, table, cursor, player.inside)?;
            }
        }
    }
    Ok((start, seal(start, None, out.body, &[1], 1, &out.glyphs)?))
}
