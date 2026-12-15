//! Replay extractor and equivalence verifier for Format 5 recordings.
//!
//! Decodes `.th5` files or exported `.html` pages into an exact stream of
//! `Recorder` events preserving timestamps, beats, `OP_ONE` change boundaries,
//! and explicit `OP_SCROLL` / `OP_RESIZE` / `OP_SCREEN` operations.

use std::collections::HashMap;
use std::path::Path;

use super::chunk::{Chunk, LeadIn};
use super::file::{FILE_MAGIC, HEADER};
use super::frame::Frame;
use super::moves::{
    Glyphs, OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOUSE,
    OP_MOVE,
    OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SCROLL_ROWS, OP_SLICE,
};
use super::play::Player;
use super::recorder::{CellIn, Recorder};
use super::{Cell, Rd, LAYERS, L_GLYPH, SLICE_BEATS};
use crate::{Error, Result, BEAT_NS};

#[derive(Clone, Debug)]
pub struct OwnedCell {
    pub text: Vec<u8>,
    pub fg: u32,
    pub bg: u32,
    pub attr: u32,
    pub underline_color: u32,
    pub link: u32,
}

#[derive(Clone, Debug)]
pub enum ReplayEvent {
    BeginChange,
    EndChange,
    Write { now_ns: u64, row: u16, col: u16, cells: Vec<OwnedCell> },
    Cursor { now_ns: u64, row: u16, col: u16 },
    CursorFlags { now_ns: u64, flags: u8 },
    Scroll { now_ns: u64, top: u16, bottom: u16, k: i32 },
    Resize { now_ns: u64, rows: u16, cols: u16 },
    Screen { now_ns: u64, alternate: bool },
    Extra { now_ns: u64, bytes: Vec<u8> },
    Bell { now_ns: u64 },
}

pub struct LoadedRecording {
    pub origin_ns: u64,
    pub init_rows: u16,
    pub init_cols: u16,
    pub orig_chunks: usize,
    pub orig_compressed_bytes: usize,
    pub orig_raw_bytes: usize,
    pub events: Vec<ReplayEvent>,
    pub explicit_scrolls: usize,
    pub one_changes: usize,
    pub resizes: usize,
    pub screen_switches: usize,
    pub beat_timestamps: Vec<u64>,
}

/// Loads raw THK5 chunk records from a `.th5` file or exported `.html` file.
pub fn load_chunk_records(path: &Path) -> Result<(u64, Vec<Vec<u8>>)> {
    let data = std::fs::read(path).map_err(|_| Error::Io)?;
    if data.len() >= HEADER as usize && &data[..8] == FILE_MAGIC {
        let origin_ns = u64::from_le_bytes(data[8..16].try_into().unwrap());
        let mut pos = HEADER as usize;
        let mut recs = Vec::new();
        while pos + 4 <= data.len() && matches!(&data[pos..pos + 4], b"THK5" | b"THK6") {
            let lead = LeadIn::parse(&data[pos..])?;
            let end = pos + lead.len();
            if end > data.len() {
                break;
            }
            let record = &data[pos..end];
            let bytes = if lead.codec == super::seed::SEEDED {
                let seed = super::seed::dictionary(&data[HEADER as usize..])?;
                super::seed::expand(record, &seed)?
            } else { record.to_vec() };
            recs.push(bytes);
            pos = end;
        }
        return Ok((origin_ns, recs));
    }
    // Otherwise extract `<script ... data-th-chunk="...">BASE64</script>` from HTML.
    let text = std::str::from_utf8(&data).map_err(|_| Error::Corrupt)?;
    let mut recs = Vec::new();
    let mut origin_ns = None;
    let needle = "data-th-chunk=\"";
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find(needle) {
        let start = cursor + rel + needle.len();
        let Some(gt) = text[start..].find('>') else { break };
        let body_start = start + gt + 1;
        let Some(end_rel) = text[body_start..].find("</script>") else { break };
        let b64 = &text[body_start..body_start + end_rel];
        let raw = decode_base64(b64)?;
        if raw.len() >= 4 && matches!(&raw[..4], b"THK5" | b"THK6") {
            let lead = LeadIn::parse(&raw)?;
            if origin_ns.is_none() {
                origin_ns = Some(lead.start_ns);
            }
            recs.push(raw);
        }
        cursor = body_start + end_rel + 9;
    }
    if recs.is_empty() {
        return Err(Error::Corrupt);
    }
    Ok((origin_ns.unwrap_or(0), recs))
}

fn decode_base64(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return Err(Error::Corrupt),
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Ok(out)
}

fn owned_cell(c: &Cell, glyphs: &Glyphs) -> OwnedCell {
    let text = glyphs.text(c[L_GLYPH]).unwrap_or(&[]).to_vec();
    OwnedCell {
        text,
        fg: c[1],
        bg: c[2],
        attr: c[3],
        underline_color: c[4],
        link: c[5],
    }
}

/// Extracts the exact replay event stream from a `.th5` or `.html` recording.
pub fn extract_replay(path: &Path) -> Result<LoadedRecording> {
    let (mut origin_ns, recs) = load_chunk_records(path)?;
    let mut chunks = Vec::with_capacity(recs.len());
    let mut orig_compressed_bytes = 0usize;
    let mut orig_raw_bytes = 0usize;
    let mut by_start: HashMap<u64, usize> = HashMap::new();

    for rec in &recs {
        let lead = LeadIn::parse(rec)?;
        orig_compressed_bytes += lead.len();
        orig_raw_bytes += lead.raw_len;
        let (chunk, _) = Chunk::parse(rec)?;
        by_start.insert(chunk.start_ns, chunks.len());
        chunks.push(chunk);
    }
    if chunks.is_empty() {
        return Err(Error::Corrupt);
    }
    if origin_ns > chunks[0].start_ns {
        origin_ns = chunks[0].start_ns;
    }

    let mut events = Vec::new();
    let mut beat_timestamps = Vec::new();
    let mut init_rows = 24u16;
    let mut init_cols = 80u16;
    let mut initialized = false;
    let mut explicit_scrolls = 0usize;
    let mut one_changes = 0usize;
    let mut resizes = 0usize;
    let mut screen_switches = 0usize;

    let mut cached_full: Option<(u64, usize, Frame)> = None;

    for ci in 0..chunks.len() {
        let c = &chunks[ci];
        let glyphs = c.glyphs();
        for slice in 0..c.slices() {
            let (mut f, start_pos) = decode_slice_frame(&chunks, &by_start, ci, slice, &mut cached_full)?;
            let slice_ns = c.start_ns + slice as u64 * u64::from(SLICE_BEATS) * BEAT_NS;

            if !initialized {
                init_rows = f.rows;
                init_cols = f.cols;
                initialized = true;
                // Emit initial keyframe state if non-empty.
                emit_frame_sync(&mut events, &f, glyphs, slice_ns);
            }

            let raw = c.slice_bytes(slice);
            let mut rd = Rd { b: raw, i: start_pos };
            let mut p = Player::default();
            let mut pending_write: Option<(u64, u16, u16, Vec<OwnedCell>)> = None;

            let flush_pending = |ev: &mut Vec<ReplayEvent>, pw: &mut Option<(u64, u16, u16, Vec<OwnedCell>)>| {
                if let Some((t, r, col, cells)) = pw.take() {
                    ev.push(ReplayEvent::Write { now_ns: t, row: r, col, cells });
                }
            };

            while !rd.end() {
                let op = rd.byte()?;
                let now_ns = slice_ns + u64::from(p.beat) * BEAT_NS;
                match op {
                    OP_SLICE => {
                        flush_pending(&mut events, &mut pending_write);
                        break;
                    }
                    OP_BEAT | OP_BEATS => {
                        flush_pending(&mut events, &mut pending_write);
                        if beat_timestamps.last().copied() != Some(now_ns) {
                            beat_timestamps.push(now_ns);
                        }
                        let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                        p.beat = p.beat.checked_add(n).ok_or(Error::Corrupt)?;
                    }
                    OP_ONE => {
                        flush_pending(&mut events, &mut pending_write);
                        p.inside = !p.inside;
                        if p.inside {
                            one_changes += 1;
                            events.push(ReplayEvent::BeginChange);
                        } else {
                            events.push(ReplayEvent::EndChange);
                        }
                    }
                    super::bitmap::OP_BITMAP_GS => {
                        flush_pending(&mut events, &mut pending_write);
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        for row in 0..f.rows {
                            let cells = (0..f.cols).map(|col| {
                                owned_cell(&f.screens[usize::from(f.active)].cell(f.index(row, col)), glyphs)
                            }).collect();
                            events.push(ReplayEvent::Write { now_ns, row, col: 0, cells });
                        }
                        events.push(ReplayEvent::Cursor { now_ns, row: f.cursor.0, col: f.cursor.1 });
                    }
                    0..=223 | OP_REPEAT | OP_GLYPH | super::moves::OP_BLANK => {
                        let start_row = f.cursor.0;
                        let start_col = f.cursor.1;
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        let end_col = f.cursor.1;
                        let s = usize::from(f.active);
                        if let Some((pt, pr, pc, ref mut cells)) = pending_write {
                            if pt == now_ns && pr == start_row && pc + cells.len() as u16 == start_col {
                                for col in start_col..end_col {
                                    let cell = f.screens[s].cell(f.index(start_row, col));
                                    cells.push(owned_cell(&cell, glyphs));
                                }
                                continue;
                            }
                        }
                        flush_pending(&mut events, &mut pending_write);
                        let mut cells = Vec::with_capacity(usize::from(end_col - start_col));
                        for col in start_col..end_col {
                            let cell = f.screens[s].cell(f.index(start_row, col));
                            cells.push(owned_cell(&cell, glyphs));
                        }
                        pending_write = Some((now_ns, start_row, start_col, cells));
                    }
                    OP_MOVE | OP_NEXT_ROW => {
                        flush_pending(&mut events, &mut pending_write);
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        // Peek next opcode: only emit explicit Cursor if not immediately writing.
                        let next_writes = rd
                            .b
                            .get(rd.i)
                            .is_some_and(|&b| b < 224 || b == OP_REPEAT || b == OP_GLYPH || (228..=232).contains(&b) || b == OP_PAGE);
                        if !next_writes {
                            events.push(ReplayEvent::Cursor { now_ns, row: f.cursor.0, col: f.cursor.1 });
                        }
                    }
                    OP_SCROLL | OP_SCROLL_ROWS => {
                        flush_pending(&mut events, &mut pending_write);
                        let saved = rd.i;
                        let top = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        let bottom = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        let k = i32::try_from(super::unzig(rd.var()?)).map_err(|_| Error::Corrupt)?;
                        rd.i = saved;
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        explicit_scrolls += 1;
                        events.push(ReplayEvent::Scroll { now_ns, top, bottom, k });
                    }
                    OP_RESIZE => {
                        flush_pending(&mut events, &mut pending_write);
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        resizes += 1;
                        events.push(ReplayEvent::Resize { now_ns, rows: f.rows, cols: f.cols });
                    }
                    OP_SCREEN => {
                        flush_pending(&mut events, &mut pending_write);
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        screen_switches += 1;
                        events.push(ReplayEvent::Screen { now_ns, alternate: f.active != 0 });
                    }
                    OP_CURSOR => {
                        flush_pending(&mut events, &mut pending_write);
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        events.push(ReplayEvent::CursorFlags { now_ns, flags: f.cursor_flags });
                    }
                    OP_EXTRA => {
                        flush_pending(&mut events, &mut pending_write);
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        events.push(ReplayEvent::Extra { now_ns, bytes: f.extra.clone() });
                    }
                    OP_BELL => {
                        flush_pending(&mut events, &mut pending_write);
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                        events.push(ReplayEvent::Bell { now_ns });
                    }
                    OP_DEFINE | 228..=232 | OP_PAGE | OP_MOUSE => {
                        p.apply(op, &mut rd, &mut f, glyphs, None)?;
                    }
                    _ => return Err(Error::Corrupt),
                }
            }
            flush_pending(&mut events, &mut pending_write);
            let end_ns = slice_ns + u64::from(p.beat) * BEAT_NS;
            if beat_timestamps.last().copied() != Some(end_ns) {
                beat_timestamps.push(end_ns);
            }
        }
    }

    Ok(LoadedRecording {
        origin_ns,
        init_rows,
        init_cols,
        orig_chunks: chunks.len(),
        orig_compressed_bytes,
        orig_raw_bytes,
        events,
        explicit_scrolls,
        one_changes,
        resizes,
        screen_switches,
        beat_timestamps,
    })
}

fn decode_slice_frame(
    chunks: &[Chunk],
    by_start: &HashMap<u64, usize>,
    ci: usize,
    slice: usize,
    cached_full: &mut Option<(u64, usize, Frame)>,
) -> Result<(Frame, usize)> {
    let c = &chunks[ci];
    match (0..=slice).rev().find(|&i| c.map() >> i & 1 == 1) {
        Some(full_slice) => {
            if !cached_full.as_ref().is_some_and(|f| f.0 == c.start_ns && f.1 == full_slice) {
                let (f, _) = c.full_at_with_pos(full_slice)?;
                *cached_full = Some((c.start_ns, full_slice, f));
            }
            let (_, _, base) = cached_full.as_ref().unwrap();
            if full_slice == slice {
                c.full_at_with_pos(slice)
            } else {
                c.diff_at_with_pos(slice, base)
            }
        }
        None => {
            let (base_ns, base_slice) = c.base().ok_or(Error::Corrupt)?;
            if !cached_full.as_ref().is_some_and(|f| f.0 == base_ns && f.1 == base_slice) {
                let bi = *by_start.get(&base_ns).ok_or(Error::NotFound)?;
                let (f, _) = chunks[bi].full_at_with_pos(base_slice)?;
                *cached_full = Some((base_ns, base_slice, f));
            }
            let (_, _, base) = cached_full.as_ref().unwrap();
            c.diff_at_with_pos(slice, base)
        }
    }
}

fn emit_frame_sync(events: &mut Vec<ReplayEvent>, f: &Frame, glyphs: &Glyphs, now_ns: u64) {
    let mut any = f.active != 0 || f.cursor != (0, 0) || f.cursor_flags != 1 || !f.extra.is_empty();
    let s = usize::from(f.active);
    if !any {
        any = f.screens[s].layers.iter().any(|l| l.iter().any(|&v| v != 0));
    }
    if !any {
        return;
    }
    events.push(ReplayEvent::BeginChange);
    if f.active != 0 {
        events.push(ReplayEvent::Screen { now_ns, alternate: true });
    }
    for r in 0..f.rows {
        let mut cells = Vec::with_capacity(usize::from(f.cols));
        let mut row_any = false;
        for col in 0..f.cols {
            let c = f.screens[s].cell(f.index(r, col));
            if c != [0; LAYERS] {
                row_any = true;
            }
            cells.push(owned_cell(&c, glyphs));
        }
        if row_any {
            events.push(ReplayEvent::Write { now_ns, row: r, col: 0, cells });
        }
    }
    events.push(ReplayEvent::Cursor { now_ns, row: f.cursor.0, col: f.cursor.1 });
    if f.cursor_flags != 1 {
        events.push(ReplayEvent::CursorFlags { now_ns, flags: f.cursor_flags });
    }
    if !f.extra.is_empty() {
        events.push(ReplayEvent::Extra { now_ns, bytes: f.extra.clone() });
    }
    events.push(ReplayEvent::EndChange);
}

/// Replays `events` into `rec`.
pub fn replay_into(rec: &mut Recorder, events: &[ReplayEvent]) -> Result<()> {
    let mut buf: Vec<CellIn<'_>> = Vec::new();
    for ev in events {
        match ev {
            ReplayEvent::BeginChange => rec.begin_change(),
            ReplayEvent::EndChange => rec.try_end_change()?,
            ReplayEvent::Write { now_ns, row, col, cells } => {
                buf.clear();
                for c in cells {
                    buf.push(CellIn {
                        text: &c.text,
                        fg: c.fg,
                        bg: c.bg,
                        attr: c.attr,
                        underline_color: c.underline_color,
                        link: c.link,
                    });
                }
                rec.write(*now_ns, *row, *col, &buf)?;
            }
            ReplayEvent::Cursor { now_ns, row, col } => rec.cursor(*now_ns, *row, *col)?,
            ReplayEvent::CursorFlags { now_ns, flags } => rec.cursor_flags(*now_ns, *flags)?,
            ReplayEvent::Scroll { now_ns, top, bottom, k } => rec.scroll(*now_ns, *top, *bottom, *k)?,
            ReplayEvent::Resize { now_ns, rows, cols } => rec.resize(*now_ns, *rows, *cols)?,
            ReplayEvent::Screen { now_ns, alternate } => rec.screen(*now_ns, *alternate)?,
            ReplayEvent::Extra { now_ns, bytes } => rec.extra(*now_ns, bytes)?,
            ReplayEvent::Bell { now_ns } => rec.bell(*now_ns)?,
        }
    }
    rec.finish()?;
    Ok(())
}

/// Checks complete observable equivalence between two frames, resolving glyph IDs to UTF-8.
pub fn frames_equivalent(a: &Frame, ga: &Glyphs, b: &Frame, gb: &Glyphs) -> bool {
    if a.rows != b.rows
        || a.cols != b.cols
        || a.active != b.active
        || a.cursor != b.cursor
        || a.cursor_flags != b.cursor_flags
        || a.extra != b.extra
    {
        return false;
    }
    let cells = a.cells();
    for s in 0..2 {
        for l in 1..LAYERS {
            if a.screens[s].layers[l] != b.screens[s].layers[l] {
                return false;
            }
        }
        let la = &a.screens[s].layers[L_GLYPH];
        let lb = &b.screens[s].layers[L_GLYPH];
        for i in 0..cells {
            if la[i] != lb[i] && ga.text(la[i]) != gb.text(lb[i]) {
                return false;
            }
        }
    }
    true
}
