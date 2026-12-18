//! Production spatially derived scrollback over Format 6 (`THK6`) recordings.
//!
//! Reconstructs evicted terminal rows on demand from `.th5` spatial history using
//! `ScrollIndex` references and `Playhead::seek_move`, avoiding duplicate cell storage.
//! The active application sets the launch boundary. The selected frame's
//! mouse reporting mode determines whether a prompt stays fixed (A40).

use super::file::Recording;
use super::bitmap::OP_BITMAP_GS;
use super::frame::Frame;
use super::moves::{
    Glyphs, OP_BEAT, OP_BEATS, OP_BELL, OP_BLANK, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH,
    OP_MOUSE, OP_MOVE,
    OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SCROLL_ROWS, OP_SLICE,
};
use super::playhead::Playhead;
use super::scroll_index::{ScrollIndex, ScrollRef};
use super::{unzig, Rd, L_ATTR, L_BG, L_FG, L_GLYPH, L_UNDERLINE_COLOR, SLICE_BEATS};
use crate::cell::{Cell as StateCell, RowMeta, ROLE_LEADING, ROW_SPATIAL};
use crate::state::State;
use crate::style::{Color, Style, COLOR_RGB};
use crate::{Error, Result, BEAT_NS};

/// Scans a chunk's raw move body and extracts all `OP_SCROLL` events (both
/// explicit top-level scrolls and `MotionStage`-inferred scrolls inside `OP_ONE`).
/// Also records screen-switch markers (`k == 0`) so launch boundaries are exact.
pub(crate) fn scan_chunk_scrolls(start_ns: u64, body: &[u8], offsets: &[u32],
    mut runs: Option<&mut super::chunk::overwrites::Overwrites>) -> ScrollIndex {
    let mut entries = Vec::new();
    for (slice, &off) in offsets.iter().enumerate() {
        let end = offsets.get(slice + 1).map_or(body.len(), |&o| o as usize);
        let mut rd = Rd::new(&body[..end]);
        rd.i = off as usize;
        let init_flags = body.get(off as usize).copied().unwrap_or(0);
        let mut screen = (init_flags >> 1) & 1;
        let Some(header) = body.get(rd.i + 1..end) else { break };
        let mut head = Rd::new(header);
        let Ok(mut height) = head.var() else { break };
        if Frame::skip(&mut rd).is_err() {
            break;
        }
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
                    entries.push(ScrollRef {
                        time_ns: slice_ns + u64::from(beat) * BEAT_NS,
                        move_index: m,
                        screen,
                        top,
                        bottom,
                        k,
                        explicit: !inside || op == OP_SCROLL_ROWS,
                        wrap_bits: if op == OP_SCROLL_ROWS { let Ok(bits) = rd.var() else { break }; bits } else { 0 },
                    });
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_SCREEN => {
                    let Ok(b) = rd.byte() else { break };
                    screen = b & 1;
                    // Mark screen transition (k = 0) as an application launch boundary.
                    entries.push(ScrollRef {
                        time_ns: slice_ns + u64::from(beat) * BEAT_NS,
                        move_index: if inside { (1 << 31) | pos as u32 } else { move_idx },
                        screen,
                        top: 0,
                        bottom: 0,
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
                OP_DEFINE | OP_EXTRA | OP_BITMAP_GS => {
                    let Ok(len) = rd.var().and_then(|v| usize::try_from(v).map_err(|_| Error::Corrupt)) else {
                        break;
                    };
                    let Ok(data) = rd.take(len) else { break };
                    if op == OP_EXTRA && data.starts_with(b"\0BM6") {
                        let (top, bottom, k) = match data[4..] {
                            [b'R', 2, ..] => (0, u16::MAX, 0),
                            [b'R', ..] if data.len() == 20 => (0, 65534, 0),
                            [b'A', lo, hi] => (u16::from_le_bytes([lo, hi]), u16::MAX, 0),
                            [b'M', a, b, c, d, e, f, g, h] => (
                                u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]),
                                i32::from_le_bytes([e, f, g, h]),
                            ),
                            _ => {
                                if !inside { move_idx = move_idx.saturating_add(1); }
                                continue;
                            }
                        };
                        entries.push(ScrollRef {
                            time_ns: slice_ns + u64::from(beat) * BEAT_NS,
                            move_index: if inside || bottom == 65534 { (1 << 31) | pos as u32 } else { move_idx },
                            screen, top, bottom, k, explicit: false, wrap_bits: 0,
                        });
                    }
                    if !inside {
                        move_idx = move_idx.saturating_add(1);
                    }
                }
                OP_MOVE | OP_RESIZE => {
                    let (Ok(row), Ok(_)) = (rd.var(), rd.var()) else { break };
                    if op == OP_RESIZE {
                        entries.push(ScrollRef {
                            time_ns: slice_ns + u64::from(beat) * BEAT_NS,
                            move_index: (1 << 31) | pos as u32,
                            screen, top: height.saturating_sub(1) as u16, bottom: 65534, k: 0, explicit: true, wrap_bits: 0,
                        });
                        height = row;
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
                0..=223 | OP_NEXT_ROW | OP_BELL | OP_BLANK => {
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

/// Compact 16-byte reference to one evicted historical row in `.th5`.
#[derive(Clone, Copy, Debug)]
struct EvictedRowRef {
    time_ns: u64,
    move_index: u32,
    row: u16,
    screen: u8,
    wrapped: bool,
}

/// Cached spatially derived scrollback index scoped to the active application.
#[derive(Default)]
pub struct SpatialScrollback {
    evicted: Vec<EvictedRowRef>,
    latest_rows: u16,
    latest_active: u8,
    mouse: bool,
    region_top: u16,
    region_bottom: u16,
    end_ns: u64,
    built: bool,
    position: Option<u64>,
}

impl SpatialScrollback {
    pub fn reset(&mut self) {
        self.evicted.clear();
        self.latest_rows = 0;
        self.latest_active = 0;
        self.region_top = 0;
        self.region_bottom = 0;
        self.end_ns = 0;
        self.built = false;
        self.position = None;
    }

    pub fn select(&mut self, position: Option<u64>) {
        self.position = position;
    }

    /// Rebuilds the application-scoped virtual row index from all chunks in `rec`.
    /// Only upward evictions on the active screen after the most recent application
    /// launch boundary (screen transition) are included.
    pub fn ensure_built(&mut self, rec: &mut Recording, playhead: &mut Playhead) -> Result<()> {
        let end_ns = self.position.unwrap_or(rec.end_ns()?);
        if self.built && self.end_ns == end_ns {
            return Ok(());
        }
        self.evicted.clear();
        let (latest_rows, latest_active, mouse) = if end_ns > 0 {
            playhead.seek(rec, end_ns, false)
                .map(|f| (f.rows, f.active, f.mouse_reporting()))
                .unwrap_or_default()
        } else {
            (0, 0, false)
        };
        self.latest_rows = latest_rows;
        self.latest_active = latest_active;
        self.mouse = mouse;
        self.region_top = 0;
        self.region_bottom = latest_rows.saturating_sub(1);

        let mut all_events: Vec<ScrollRef> = Vec::new();
        let starts = rec.starts();
        for start in starts {
            if start > end_ns { break; }
            rec.prepare_chunk(start)?;
            let chunk = rec.chunk(start).ok_or(Error::Corrupt)?;
            all_events.extend(chunk.scrolls().iter().copied().filter(|e| e.time_ns <= end_ns &&
                !(e.k == 0 && e.bottom == 65534)));
        }

        // Locate the active application's launch boundary: the most recent screen
        // switch or foreground launch on this screen.
        let launch_idx = all_events
            .iter()
            .rposition(|e| e.k == 0 && e.screen == latest_active)
            .map_or(0, |i| i + 1);

        let mut inherited = launch_idx.checked_sub(1).map_or(0, |i| {
            let mark = all_events[i];
            if mark.bottom == u16::MAX { mark.top } else { 0 }
        });
        let mut last_region: Option<(u16, u16)> = None;
        // An inferred shift inside a repaint cannot take the wheel away
        // from a primary terminal that has already scrolled from row zero.
        let events = &all_events[launch_idx..];
        let mut upward = events.iter().rev().filter(|e| e.screen == latest_active && e.k > 0);
        let active_top = upward.next().map(|last| {
            if latest_active == 0 && !mouse && !last.explicit && last.top != 0
                && upward.find(|e| e.explicit).is_some_and(|e| e.top == 0)
            {
                0
            } else {
                last.top
            }
        });
        for e in events {
            if Some(e.top) != active_top { continue; }
            if e.screen != latest_active || e.k == 0 || e.bottom < e.top { continue; }
            if e.k < 0 {
                if last_region.is_some_and(|(lt, _)| lt == e.top) {
                    self.evicted.truncate(self.evicted.len().saturating_sub(e.k.unsigned_abs() as usize));
                }
                continue;
            }
            if e.k as u32 > u32::from(e.bottom - e.top) + 1 { return Err(Error::Corrupt); }
            let span = (e.bottom.saturating_sub(e.top) as usize + 1).min(e.k as usize);
            for offset in 0..span {
                if e.top < inherited {
                    inherited -= 1;
                    continue;
                }
                self.evicted.push(EvictedRowRef {
                    time_ns: e.time_ns,
                    move_index: e.move_index,
                    row: e.top + offset as u16,
                    wrapped: offset < 64 && e.wrap_bits & (1 << offset) != 0,
                    screen: e.screen,
                });
            }
            if latest_rows > 0 {
                let top = e.top.min(latest_rows - 1);
                let bottom = e.bottom.min(latest_rows - 1);
                if top <= bottom {
                    last_region = Some((top, bottom));
                }
            }
        }
        if let Some((top, bottom)) = last_region {
            self.region_top = top;
            // A redraw above a prompt can displace fewer rows than the
            // terminal moves when the user scrolls back through history.
            if mouse || top != 0 {
                self.region_bottom = bottom;
            }
        }
        self.end_ns = end_ns;
        self.built = true;
        Ok(())
    }

    /// Number of evicted historical rows available to scroll upward within the active application.
    pub fn evicted_count(&self) -> u64 {
        self.evicted.len() as u64
    }

    /// Active scrolling region `(top, bottom)` inclusive; rows outside are fixed chrome/input.
    pub fn region(&self) -> (u16, u16) {
        (self.region_top, self.region_bottom)
    }

    /// A pane may draw the visible primary rows directly from its emulator.
    pub fn terminal(&self) -> bool {
        self.built && self.latest_active == 0 && !self.mouse && self.region_top == 0
    }

    /// Renders the application screen scrolled upward by `scroll_up` rows
    /// (`0` = live screen, `evicted_count()` = beginning of application history),
    /// keeping fixed headers (`0..region_top`) and footers/input areas (`region_bottom+1..`)
    /// anchored to the live screen.
    pub fn fill_viewport(
        &mut self,
        rec: &mut Recording,
        playhead: &mut Playhead,
        scroll_up: u64,
        view_rows: u32,
        view_cols: u32,
        out: &mut State,
    ) -> Result<()> {
        self.ensure_built(rec, playhead)?;
        if out.dims() != (view_cols, view_rows) {
            out.resize(view_cols, view_rows)?;
        }
        out.set_active_buffer(0)?;
        let empty = StateCell::empty();
        let meta = RowMeta { ending: ROW_SPATIAL, ..RowMeta::default() };
        for r in 0..view_rows {
            out.set_row_meta(0, r, &meta)?;
            for c in 0..view_cols {
                out.set_cell(0, r, c, &empty)?;
            }
        }
        if self.latest_rows == 0 || view_rows == 0 || view_cols == 0 {
            return Ok(());
        }

        let evicted_len = self.evicted.len() as u64;
        let offset = scroll_up.min(evicted_len);
        let top = u32::from(self.region_top).min(view_rows - 1);
        let bottom = u32::from(self.region_bottom).min(view_rows - 1).max(top);

        // 1. Copy fixed header and fixed footer/input area from the live screen.
        playhead.seek(rec, self.end_ns, false)?;
        let live_frame = playhead.frame().ok_or(Error::NotFound)?.clone();
        let live_glyphs = rec.chunk_for_time(self.end_ns).map(|c| c.glyphs().clone());
        if let Some(ref g) = live_glyphs {
            for r in 0..top {
                copy_frame_row(&live_frame, g, self.latest_active, r as u16, r, view_cols, out)?;
            }
            for r in (bottom + 1)..view_rows.min(u32::from(live_frame.rows)) {
                copy_frame_row(&live_frame, g, self.latest_active, r as u16, r, view_cols, out)?;
            }
        }

        // 2. Render scrolling region: [evicted[0..E], live[top..=bottom]] shifted up by `offset`.
        let mut last_seek: Option<(u64, u32)> = None;
        for vy in top..=bottom {
            let rel = u64::from(vy - top);
            let stream_idx = evicted_len - offset + rel;
            if stream_idx < evicted_len {
                let r = self.evicted[stream_idx as usize];
                let key = (r.time_ns, r.move_index);
                if last_seek != Some(key) {
                    playhead.seek_move(rec, r.time_ns, r.move_index as usize)?;
                    last_seek = Some(key);
                }
                let frame = playhead.frame().ok_or(Error::NotFound)?;
                if let Some(g) = rec.chunk_for_time(r.time_ns).map(|c| c.glyphs()) {
                    copy_frame_row(frame, g, r.screen, r.row, vy, view_cols, out)?;
                    if r.wrapped {
                        out.set_row_meta(0, vy, &RowMeta {
                            ending: crate::cell::ROW_SOFT_WRAP, used_columns: view_cols, ..RowMeta::default()
                        })?;
                    }
                }
            } else if let Some(ref g) = live_glyphs {
                let live_row = top + (stream_idx - evicted_len) as u32;
                if live_row < u32::from(live_frame.rows) {
                    copy_frame_row(&live_frame, g, self.latest_active, live_row as u16, vy, view_cols, out)?;
                }
            }
        }
        Ok(())
    }
}

fn decode_color(v: u32) -> Color {
    match v {
        0 => Color::default(),
        1..=256 => Color::indexed((v - 1) as u8),
        _ => Color { kind: COLOR_RGB, value: v - 257 },
    }
}

fn copy_frame_row(
    frame: &Frame,
    glyphs: &Glyphs,
    screen: u8,
    src_row: u16,
    dst_row: u32,
    view_cols: u32,
    out: &mut State,
) -> Result<()> {
    if src_row >= frame.rows {
        return Ok(());
    }
    let s = usize::from(screen & 1);
    let cols = u32::from(frame.cols).min(view_cols);
    let base = frame.index(src_row, 0);
    let make_style = |c: &[u32; 6]| Style {
        flags: c[L_ATTR] & 0xff,
        underline: ((c[L_ATTR] >> 8) & 7) as u8,
        fg: decode_color(c[L_FG]),
        bg: decode_color(c[L_BG]),
        underline_color: decode_color(c[L_UNDERLINE_COLOR]),
        hyperlink_id: 0,
    };
    let mut prev: Option<[u32; 6]> = None;
    for col in 0..cols {
        let cell = frame.screens[s].cell(base + col as usize);
        let text = glyphs.text(cell[L_GLYPH]).unwrap_or(&[]);
        let sc = match (text.is_empty(), prev) {
            (false, _) => StateCell {
                role: ROLE_LEADING,
                width: if (cell[L_ATTR] >> 12) & 3 == 2 { 2 } else { 1 },
                meaningful: true,
                style: make_style(&cell),
                text: text.to_vec(),
            },
            (true, Some(b)) if ((b[L_ATTR] >> 12) & 3) == 2 && b[L_GLYPH] != 0 => {
                StateCell::continuation(make_style(&b))
            }
            _ => StateCell { style: Style { bg: decode_color(cell[L_BG]), ..Style::default() }, ..StateCell::empty() },
        };
        out.set_cell(0, dst_row, col, &sc)?;
        prev = Some(cell);
    }
    Ok(())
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
