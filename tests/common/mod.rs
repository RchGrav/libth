//! What the test files share: small builders for cells, rows and scrolls.
#![allow(dead_code)]

use th::cell::{Cell, RowMeta, ROW_SPATIAL};
use th::key::Key;
use th::shift::{Entries, RowShift};
use th::state::State;
use th::style::Style;

pub fn glyph(text: &str) -> Cell {
    Cell::glyph(text, 1, Style::default())
}

/// A state whose rows are all spatial, as inside a full-screen program.
pub fn spatial(cols: u32, rows: u32) -> State {
    let mut s = State::new(cols, rows).unwrap();
    for buffer in 0..2 {
        for row in 0..rows {
            s.set_row_meta(buffer, row, &RowMeta { ending: ROW_SPATIAL, ..RowMeta::default() }).unwrap();
        }
    }
    s
}

/// Every cell of buffer 0 holds a letter that names its row.
pub fn lettered(cols: u32, rows: u32) -> State {
    let mut s = State::new(cols, rows).unwrap();
    for row in 0..rows {
        let letter = ((b'a' + row as u8) as char).to_string();
        for col in 0..cols {
            s.set_cell(0, row, col, &glyph(&letter)).unwrap();
        }
    }
    s
}

pub fn row_text(s: &State, buffer: u8, row: u32) -> String {
    let (cols, _) = s.dims();
    (0..cols)
        .map(|col| {
            let c = s.cell(buffer, row, col).unwrap();
            if c.text.is_empty() { ".".to_string() } else { String::from_utf8(c.text).unwrap() }
        })
        .collect()
}

/// The rows as a scroll record wants them: every row's metadata, then every
/// cell, in key order.
pub fn rows_of(s: &State, buffer: u8, rows: std::ops::RangeInclusive<u32>) -> Entries {
    let (cols, _) = s.dims();
    let metas = rows.clone().map(|row| Key::row(buffer, row));
    let cells = rows.flat_map(|row| (0..cols).map(move |col| Key::cell(buffer, row, col)));
    metas.chain(cells).map(|key| (key, s.get(&key).unwrap().to_vec())).collect()
}

pub fn blank_rows(buffer: u8, rows: std::ops::RangeInclusive<u32>, cols: u32) -> Entries {
    let metas = rows.clone().map(|row| (Key::row(buffer, row), RowMeta::default().encode()));
    let cells = rows
        .flat_map(|row| (0..cols).map(move |col| (Key::cell(buffer, row, col), Cell::empty().encode().unwrap())));
    metas.chain(cells).collect()
}

/// A scroll of the region by `delta` rows, bringing in blank rows.
pub fn scroll(s: &State, buffer: u8, top: u32, bottom: u32, delta: i32) -> RowShift {
    let (cols, _) = s.dims();
    let k = delta.unsigned_abs();
    let (out, inn) = if delta < 0 { (top..=top + k - 1, bottom + 1 - k..=bottom) } else { (bottom + 1 - k..=bottom, top..=top + k - 1) };
    RowShift { buffer, top_row: top, bottom_row: bottom, delta_rows: delta, evicted: rows_of(s, buffer, out), inserted: blank_rows(buffer, inn, cols) }
}
