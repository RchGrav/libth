//! Derive row references from movement in the recorded beats.
use super::file::Recording;
use super::frame::Frame;
use super::moves::{
    OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH,
    OP_MOUSE, OP_XOR, OP_MOVE,
    OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SCROLL_ROWS, OP_SLICE,
};
use super::playhead::Playhead;
use super::scroll_index::{ScrollIndex, ScrollRef};
use super::{unzig, Rd, L_GLYPH, SLICE_BEATS};
use crate::cell::Cell as StateCell;
use crate::state::State;
use crate::style::{Color, Style};
use crate::{Error, Result, BEAT_NS};

/// Read displacements, resizes and screen switches directly from the moves.
/// The launch marker bounds the terminal rows retained for this process.
pub(crate) fn scan_chunk_scrolls(start_ns: u64, body: &[u8], offsets: &[u32],
    mut runs: Option<&mut super::chunk::overwrites::Overwrites>) -> ScrollIndex {
    // The writer only needs overwrite positions. Collect row references
    // lazily when a reader requests terminal history.
    let mut entries = Vec::new();
    let collect = runs.is_none();
    let mut emit = |event| if collect { entries.push(event); };
    for (slice, &off) in offsets.iter().enumerate() {
        let end = offsets.get(slice + 1).map_or(body.len(), |&o| o as usize);
        let mut rd = Rd::new(&body[..end]);
        rd.i = off as usize;
        let init_flags = body.get(off as usize).copied().unwrap_or(0);
        let mut screen = (init_flags >> 1) & 1;
        let Ok(mut cur_cols) = Frame::skip(&mut rd) else {
            break;
        };
        let slice_ns = start_ns + slice as u64 * u64::from(SLICE_BEATS) * BEAT_NS;
        let mut beat = 0u32;
        let mut move_idx = 0u32;
        let mut inside = false;

        while !rd.end() {
            let pos = rd.i;
            let Ok(op) = rd.byte() else { break };
            match op {
                OP_BEAT => {
                    beat = beat.saturating_add(1);
                    move_idx = 0;
                    inside = false;
                }
                OP_BEATS => {
                    let Ok(n) = rd.var32() else { break };
                    beat = beat.saturating_add(n);
                    move_idx = 0;
                    inside = false;
                }
                OP_SLICE => break,
                OP_ONE => {
                    if !inside {
                        inside = true;
                    } else {
                        inside = false;
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_SCROLL | OP_SCROLL_ROWS => {
                    let (Ok(top), Ok(bottom), Ok(kz)) = (rd.var(), rd.var(), rd.var()) else { break };
                    let (Ok(top), Ok(bottom), Ok(k)) = (u16::try_from(top), u16::try_from(bottom), i32::try_from(unzig(kz))) else {
                        break;
                    };
                    // An atomic redraw can contain many explicit evictions.
                    // Address the scroll itself without splitting playback.
                    let m = if inside { (1 << 31) | pos as u32 } else { move_idx };
                    emit(ScrollRef {
                        time_ns: slice_ns.saturating_add(u64::from(beat) * BEAT_NS),
                        move_index: m,
                        screen,
                        top,
                        bottom,
                        cols: cur_cols,
                        k,
                        explicit: true,
                        wrap_bits: if op == OP_SCROLL_ROWS { let Ok(bits) = rd.var() else { break }; bits } else { 0 },
                    });
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_SCREEN => {
                    let Ok(b) = rd.byte() else { break };
                    screen = b & 1;
                    // Record the selected buffer without evicting any rows.
                    emit(ScrollRef {
                        time_ns: slice_ns.saturating_add(u64::from(beat) * BEAT_NS),
                        move_index: if inside { (1 << 31) | pos as u32 } else { move_idx },
                        screen,
                        top: 0,
                        bottom: 0,
                        cols: cur_cols,
                        k: 0,
                        explicit: true,
                        wrap_bits: 0,
                    });
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_CURSOR => {
                    if rd.byte().is_err() {
                        break;
                    }
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_MOUSE => {
                    if super::mouse::skip_beat(&mut rd).is_err() {
                        break;
                    }
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_DEFINE | OP_EXTRA => {
                    let Ok(len) = rd.var().and_then(|v| usize::try_from(v).map_err(|_| Error::Corrupt)) else {
                        break;
                    };
                    let Ok(data) = rd.take(len) else { break };
                    if let (OP_EXTRA, [0, b'B', b'M', b'6', b'A', lo, hi]) = (op, data) {
                        emit(ScrollRef {
                            time_ns: slice_ns.saturating_add(u64::from(beat) * BEAT_NS),
                            move_index: if inside { (1 << 31) | pos as u32 } else { move_idx },
                            screen, top: u16::from_le_bytes([*lo, *hi]), bottom: u16::MAX,
                            cols: cur_cols, k: 0, explicit: false, wrap_bits: 0,
                        });
                    }
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_MOVE | OP_RESIZE => {
                    let (Ok(row), Ok(cols)) = (rd.var(), rd.var()) else { break };
                    if op == OP_RESIZE {
                        emit(ScrollRef {
                            time_ns: slice_ns.saturating_add(u64::from(beat) * BEAT_NS),
                            move_index: (1 << 31) | pos as u32,
                            screen, top: row as u16, bottom: 65534, cols: cur_cols, k: 0, explicit: true, wrap_bits: cols,
                        });
                        cur_cols = cols as u16;
                    }
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                228..=232 | OP_REPEAT | OP_PAGE | OP_GLYPH => {
                    if rd.var().is_err() {
                        break;
                    }
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                0..=223 | OP_NEXT_ROW | OP_BELL | OP_XOR => {
                    if op < 224 && rd.b.get(rd.i) == Some(&OP_MOVE) {
                        if let Some(runs) = &mut runs { runs.observe(body, pos); }
                    }
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                _ => break,
            }
        }
    }
    ScrollIndex { entries }
}

/// A live pane follows the tail unless the caller selects a historical beat.
#[derive(Default)]
pub struct SpatialScrollback {
    history: super::regions::History,
    position: Option<u64>,
}

impl SpatialScrollback {
    pub fn reset(&mut self) { self.history.refresh(); }

    pub fn refresh_tail(&mut self, sealed_chunks: usize, stale_from: Option<u64>) {
        let _ = sealed_chunks;
        self.history.refresh_tail(stale_from);
    }

    pub fn select(&mut self, position: Option<u64>) { self.position = position; }

    pub fn ensure_built(&mut self, rec: &mut Recording, ph: &mut Playhead) -> Result<()> {
        let end = match self.position { Some(t) => t, None => rec.end_ns()? };
        ph.seek(rec,end,false)?;
        self.history.select(rec,ph)
    }

    pub fn evicted_count(&self) -> u64 { self.history.scrollbar().0 as u64 }

    pub fn terminal(&self) -> bool { self.history.terminal() }

    pub fn count_for_size(&mut self,rec:&mut Recording,ph:&mut Playhead,rows:u32,cols:u32) -> Result<u64> {
        self.ensure_built(rec,ph)?;
        self.history.size(rec,ph,rows,cols)
    }

    pub fn fill_viewport(&mut self,rec:&mut Recording,ph:&mut Playhead,up:u64,rows:u32,cols:u32,out:&mut State) -> Result<()> {
        self.ensure_built(rec,ph)?;
        self.history.draw(rec,ph,rows,cols,up,out)
    }
}

fn decode_color(v: u32) -> Color {
    match v {
        1..=256 => Color::indexed((v - 1) as u8),
        _ => Color::default(),
    }
}

/// One cell of a frame as a `th_state` cell. `before`: the cell to its left.
pub(crate) fn state_cell(rec: &Recording, c: &[u32; 6], before: Option<&[u32; 6]>) -> Result<StateCell> {
    let style = |c: &[u32; 6]| Style { flags: c[3] & 255, underline: (c[3] >> 8 & 7) as u8, fg: decode_color(c[1]), bg: decode_color(c[2]), underline_color: decode_color(c[4]), hyperlink_id: 0 };
    let text = rec.text(c[L_GLYPH]).ok_or(Error::Corrupt)?;
    Ok(match (text.is_empty(), before) {
        (false, _) => StateCell { role: crate::cell::ROLE_LEADING, width: if c[3] >> 12 & 3 == 2 { 2 } else { 1 }, meaningful: true, style: style(c), text: text.to_vec() },
        // The second half of a wide character carries the first half's style.
        (true, Some(b)) if b[3] >> 12 & 3 == 2 && b[L_GLYPH] != 0 => StateCell::continuation(style(b)),
        _ => StateCell { style: Style { bg: decode_color(c[2]), ..Style::default() }, ..StateCell::empty() },
    })
}
