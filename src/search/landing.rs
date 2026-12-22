//! The recorded cut determines the screen. The spread playback clock
//! determines where playback resumes when several changes share a beat.
use super::Hit;
use crate::{
    io::{FileStorage, Storage},
    reader::Reader,
    rec::{regions::History, viewport::Viewport},
    state::State,
    Error, Result,
};
use std::path::Path;

pub struct Landing {
    pub state: State,
    pub playback_ns: u64,
}

impl Hit {
    /// Reconstruct the exact recorded screen at this occurrence.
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

    /// Validate the hit against the selected process lifetime.
    pub fn validate_run<S: Storage>(self, reader: &mut Reader<S>, id: u64) -> Result<u64> {
        let (window, _) = reader.run_window(id, None)?;
        if !window.contains(self.time) || !window.contains(self.at) {
            return Err(Error::NotFound);
        }
        Ok(window.start_ns)
    }

    fn land(
        self,
        source: &dyn super::Source,
        cols: u32,
        rows: u32,
        run: Option<u64>,
    ) -> Result<Landing> {
        if let Some((origin, archive)) = source.pinot(self.at)? {
            let mut view = crate::ffi_rec::PinotViewport::from_archive(archive, 0, origin)?;
            if let Some(id) = run {
                let reader = Reader::open(FileStorage::new(source.archive()?))?;
                let (window, _) = reader.run_window(id, Some(view.end()))?;
                if origin != window.start_ns || !window.contains(self.time) || !window.contains(self.at) {
                    return Err(Error::NotFound);
                }
            }
            let mut state = State::new(1, 1)?;
            view.seek(self.at, false)?;
            view.fill(&mut state, Some((rows, cols)))?;
            return Ok(Landing { state, playback_ns: self.at });
        }
        let mut player = Viewport::new(source.screens()?);
        if let Some(id) = run {
            let reader = Reader::open(FileStorage::new(source.archive()?))?;
            let end = player.recording.end_ns()?;
            let (window, _) = reader.run_window(id, Some(end))?;
            if !window.contains(self.time) || !window.contains(self.at) {
                return Err(Error::NotFound);
            }
            player.select_run(window);
        }
        let playback_ns = position(&mut player, self)?;
        let mut state = State::new(1, 1)?;
        seek(self, &mut player)?;
        if run.is_some() {
            player.fill_view(&mut state, 0, rows, cols)?;
        } else {
            player.fill(&mut state, None)?;
        }
        Ok(Landing { state, playback_ns })
    }
}

pub(crate) fn spatial_frame(h: Hit, p: &mut Viewport, state: &mut State) -> Result<()> {
    seek(h, p)?;
    p.fill(state, None)?;
    // A terminal hit found at eviction would otherwise be pinned to row 0.
    // Show preceding rows without moving the playhead, modifying the user's
    // wheel position, or clipping any of the rows in this displacement.
    if h.op >= u64::MAX - 1 {
        return Ok(());
    }
    let start = p.playhead.position()?.0;
    let events = p.recording.chunk(start).ok_or(Error::NotFound)?.scrolls();
    let first = events.partition_point(|e| e.time_ns < h.time);
    let event = events[first..]
        .iter()
        .take_while(|e| e.time_ns == h.time)
        .find(|e| u64::from(e.move_index) == h.op && e.screen == 0 && e.k > 0 && e.top == 0);
    if let Some(e) = event {
        let rows = state.dims().1;
        let up = (rows / 2).min(rows.saturating_sub(e.k as u32));
        let mut context = History::default();
        if up > 0 && context.wheel(&mut p.recording, &p.playhead, 0, 0, up as i32)? {
            context.overlay(&mut p.recording, &p.playhead, state)?;
        }
    }
    Ok(())
}

fn seek(h: Hit, p: &mut Viewport) -> Result<()> {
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
    Ok(())
}

pub(crate) fn position(p: &mut Viewport, h: Hit) -> Result<u64> {
    if h.op >= u64::MAX - 1 {
        return Ok(h.at);
    }
    p.playhead.seek_move(
        &mut p.recording,
        h.time,
        usize::try_from(h.op).map_err(|_| Error::InvalidArg)?,
    )?;
    let fraction = p.playhead.search_fraction(&p.recording)?;
    let (start, beat, _, _) = p.playhead.position()?;
    let end = p.recording.beat_end(start, beat);
    if beat >= end {
        return Ok(h.at);
    }
    Ok((beat + ((end - beat) as f64 * fraction).ceil() as u64).min(end - 1))
}

#[cfg(test)]
#[test]
fn player_jump_shows_context_for_evicted_terminal_hits_only() {
    use crate::rec::{
        file::Recording,
        recorder::{CellIn, Recorder},
    };
    for (flag, expected) in [(0x40, b"abcd"), (0, b"bcde")] {
        let mut rec = Recorder::new(4, 1, 0);
        rec.extra(0, &[0, b'B', b'M', b'6', b'T', flag]).unwrap();
        for (y, text) in b"abcd".chunks(1).enumerate() {
            rec.write(
                0,
                y as u16,
                0,
                &[CellIn {
                    text,
                    ..Default::default()
                }],
            )
            .unwrap();
        }
        rec.scroll_rows(0, 0, 3, 1, None).unwrap();
        rec.write(
            0,
            3,
            0,
            &[CellIn {
                text: b"e",
                ..Default::default()
            }],
        )
        .unwrap();
        rec.scroll_rows(0, 0, 3, 1, None).unwrap();
        rec.finish().unwrap();
        let chunks = rec.take_chunks();
        let mut bytes = crate::rec::file::FILE_MAGIC.to_vec();
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&chunks[0]);
        let mut p = Viewport::new(Recording::from_bytes(bytes).unwrap());
        p.recording.prepare_chunk(0).unwrap();
        let op = p.recording.chunk(0).unwrap().scrolls()[1].move_index;
        let hit = Hit {
            op: op.into(),
            ..Hit::default()
        };
        let mut state = State::new(1, 1).unwrap();
        spatial_frame(hit, &mut p, &mut state).unwrap();
        let actual = (0..4)
            .flat_map(|row| state.cell(0, row, 0).unwrap().text)
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        assert!(!p.history.active());
    }
}
