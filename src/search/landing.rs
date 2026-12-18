//! The recorded cut determines the screen. The spread playback clock
//! determines where playback resumes when several changes share a beat.
use super::Hit;
use crate::{
    io::{FileStorage, Storage},
    played::Cut,
    reader::Reader,
    rec::viewport::Viewport,
    state::State,
    Error, Result, BEAT_NS,
};
use std::path::Path;

pub struct Landing {
    pub state: State,
    pub playback_ns: u64,
}

impl Hit {
    /// Reconstruct this occurrence from its source archive. Logical text
    /// reflows at the requested size. Screens keep their recorded geometry.
    pub fn reconstruct(self, path: &Path, cols: u32, rows: u32) -> Result<Landing> {
        self.reconstruct_from(&path.to_owned(), cols, rows)
    }

    pub fn reconstruct_from(
        self,
        source: &dyn super::Source,
        cols: u32,
        rows: u32,
    ) -> Result<Landing> {
        self.land(source, cols, rows, None)
    }

    /// As in `reconstruct_from`, with no scrollback from other runs.
    pub fn reconstruct_in(
        self,
        source: &dyn super::Source,
        run: u64,
        cols: u32,
        rows: u32,
    ) -> Result<Landing> {
        self.land(source, cols, rows, Some(run))
    }

    /// Validate the stored run, line and edit order before using a saved reference.
    pub fn validate_run<S: Storage>(self, reader: &mut Reader<S>, id: u64) -> Result<u64> {
        let record = reader.run(id)?;
        let range = record.start_ns..=record.end_ns;
        if !range.contains(&self.time) || !range.contains(&self.at) {
            return Err(Error::NotFound);
        }
        if self.logical {
            let cut = Cut {
                time_ns: self.time,
                ordinal: self.op,
            };
            let version = reader.line_version_by(self.line, cut)?;
            if version.run_id != id
                || version.observed_ns != self.time
                || version.ordinal != self.op
            {
                return Err(Error::NotFound);
            }
        }
        Ok(record.start_ns)
    }

    fn land(
        self,
        source: &dyn super::Source,
        cols: u32,
        rows: u32,
        run: Option<u64>,
    ) -> Result<Landing> {
        let file = source.archive()?;
        let mut reader = Reader::open(FileStorage::new(file))?;
        let first = run
            .map(|id| self.validate_run(&mut reader, id))
            .transpose()?
            .unwrap_or(0);
        let mut player = if self.logical {
            None
        } else {
            Some(Viewport::new(source.screens()?))
        };
        if let (Some(view), Some(id)) = (player.as_mut(), run) {
            let end = view.recording.end_ns()?;
            let (window, _) = reader.run_window(id, Some(end))?;
            if !window.contains(self.at) || !window.contains(self.time) {
                return Err(Error::NotFound);
            }
            view.select_run(window);
        }
        let playback_ns = position(&mut reader, player.as_mut(), self)?;
        let state = if let Some(player) = player.as_mut() {
            let mut state = State::new(1, 1)?;
            spatial_frame(self, player, &mut state)?;
            if player.recording.shown().ok_or(Error::NotFound)? < first {
                return Err(Error::NotFound);
            }
            state
        } else if let Some(id) = run {
            let cut = Cut {
                time_ns: self.time,
                ordinal: self.op,
            };
            reader.layout_run_by(id, cols, rows, cut)?
        } else {
            logical_frame(self, &mut reader, cols, rows)?
        };
        Ok(Landing { state, playback_ns })
    }
}

pub(crate) fn logical_frame<S: Storage>(
    hit: Hit,
    r: &mut Reader<S>,
    cols: u32,
    rows: u32,
) -> Result<State> {
    r.layout_by(
        0,
        0,
        cols,
        rows,
        Cut {
            time_ns: hit.time,
            ordinal: hit.op,
        },
    )
}

pub(crate) fn spatial_frame(h: Hit, p: &mut Viewport, state: &mut State) -> Result<()> {
    if h.op >= u64::MAX - 1 {
        p.playhead
            .seek_beat(&mut p.recording, h.time, h.op == u64::MAX)?;
    } else {
        p.playhead.seek_move(
            &mut p.recording,
            h.time,
            usize::try_from(h.op).map_err(|_| Error::InvalidArg)?,
        )?;
    }
    p.fill(state, None)
}

pub(crate) fn position<S: Storage>(
    reader: &mut Reader<S>,
    player: Option<&mut Viewport>,
    h: Hit,
) -> Result<u64> {
    let beat = reader.beat_start(h.time)?;
    let fraction = if h.logical {
        reader.search_fraction(Cut {
            time_ns: h.time,
            ordinal: h.op,
        })?
    } else if h.op >= u64::MAX - 1 {
        return Ok(h.at);
    } else {
        let p = player.ok_or(Error::InvalidArg)?;
        p.playhead.seek_move(
            &mut p.recording,
            h.time,
            usize::try_from(h.op).map_err(|_| Error::InvalidArg)?,
        )?;
        p.playhead.search_fraction(&p.recording)?
    };
    let span = reader.span_at_or_before(h.at)?;
    let from = span.start_ns.max(beat);
    let to = span.end_ns.min(beat.saturating_add(BEAT_NS));
    if from >= to {
        return Ok(h.at);
    }
    Ok((from + ((to - from) as f64 * fraction).ceil() as u64).min(to - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        gop::TRANSPORT_PTY,
        io::MemStorage,
        style::Style,
        text::Glyph,
        writer::{Writer, WriterConfig},
    };

    #[test]
    fn a_run_view_cannot_backfill_an_earlier_run() {
        let mut writer = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
        for (at, text) in [(0, "x"), (BEAT_NS, "y")] {
            writer.begin_run(at, TRANSPORT_PTY, b"").unwrap();
            writer.begin_logical_span(at).unwrap();
            let theme = writer.register_theme(&[7; 777]).unwrap();
            let line = writer.begin_line(at, 1).unwrap();
            let glyph = Glyph {
                text: text.as_bytes().to_vec(),
                width: 1,
                style: Style::default(),
            };
            writer
                .edit_line(at, line, 0, 0, &[glyph.as_ref()], theme, 1)
                .unwrap();
            writer.end_line(at, line, 1).unwrap();
            writer.end_span(at + BEAT_NS).unwrap();
            writer.end_run(at + BEAT_NS, 1, 0).unwrap();
            writer.commit().unwrap();
        }
        let mut reader = Reader::open(MemStorage {
            bytes: writer.storage().bytes.clone(),
        })
        .unwrap();
        let whole = reader.layout_by(0, 0, 4, 4, Cut::ALL).unwrap();
        let only = reader.layout_run_by(2, 4, 4, Cut::ALL).unwrap();
        let letters = |screen: &State| {
            (0..4)
                .flat_map(|r| screen.cell(0, r, 0).unwrap().text)
                .collect::<Vec<u8>>()
        };
        assert_eq!(letters(&whole), b"xy");
        assert_eq!(letters(&only), b"y");
        let last = reader.line_version(2, None).unwrap();
        let hit = Hit {
            logical: true,
            time: last.observed_ns,
            at: last.observed_ns,
            line: 2,
            op: last.ordinal,
        };
        assert!(hit.validate_run(&mut reader, 1).is_err());
        assert_eq!(hit.validate_run(&mut reader, 2).unwrap(), BEAT_NS);
    }
}
