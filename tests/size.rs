//! A recording's size is part of what the library promises (SPEC.md
//! amendment A12). On 2026-12-03 a 64-minute session exported to 45 MB of
//! HTML because every second stored a full capture of 47-byte cell entries;
//! after the fixes in A12 the same session exports to 2.2 MB. These budgets
//! fail the build if a change brings that back.

mod common;
use common::*;
use std::fs::OpenOptions;

use th::cell::Cell;
use th::change::Change;
use th::gop::TRANSPORT_PTY;
use th::io::{MemStorage, Storage};
use th::key::Key;
use th::reader::Reader;
use th::txn::Transaction;
use th::writer::{Writer, WriterConfig};
use th::{BEAT_NS, SECOND_NS};

const COLS: u32 = 195;
const ROWS: u32 = 50;
const SECONDS: u64 = 30;
const WORDS: [&str; 12] = ["build", "error:", "warning", "test", "passed", "src/main.rs", "-->", "ok", "fn", "let", "=", "123"];

/// Half a minute of a program streaming text: a new line every third beat
/// scrolls the screen above the status line up, and a spinner on the status
/// line turns every beat.
fn workload() -> MemStorage {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(0, TRANSPORT_PTY, b"xterm-256color").unwrap();
    w.begin_spatial_span(0, spatial(COLS, ROWS)).unwrap();
    let mut seed = 7u64;
    for beat in 0..SECONDS * 16 {
        let state = w.state().unwrap();
        let mut changes = Vec::new();
        let set = |changes: &mut Vec<Change>, before: Option<Vec<u8>>, row: u32, col: u32, text: &str| {
            let key = Key::cell(0, row, col);
            changes.push(Change::Replace { key, before, after: Some(glyph(text).encode().unwrap()) });
        };
        let spinner = ["|", "/", "-", "\\"][(beat % 4) as usize];
        set(&mut changes, state.get(&Key::cell(0, ROWS - 1, 0)).map(<[u8]>::to_vec), ROWS - 1, 0, spinner);
        if beat % 3 == 0 {
            changes.push(Change::RowShift(scroll(state, 0, 0, ROWS - 2, -1)));
            let mut line = String::new();
            let length = 40 + (beat * 37 % 110) as usize;
            while line.len() < length {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                line.push_str(WORDS[(seed >> 33) as usize % WORDS.len()]);
                line.push(' ');
            }
            let blank = Some(Cell::empty().encode().unwrap());
            for (col, ch) in line.chars().take(COLS as usize).enumerate() {
                if ch != ' ' {
                    set(&mut changes, blank.clone(), ROWS - 2, col as u32, &ch.to_string());
                }
            }
        }
        w.record_transaction(beat * BEAT_NS + 1_000_000, &Transaction { changes, ..Transaction::default() }).unwrap();
    }
    w.end_span(SECONDS * SECOND_NS).unwrap();
    w.into_storage()
}

#[test]
fn half_a_minute_of_streaming_text_stays_within_budget() {
    let live = workload();
    let path = std::env::temp_dir().join(format!("th-size-{}.thst", std::process::id()));
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    Reader::open(live.clone()).unwrap().export(file, 0, SECONDS * SECOND_NS, |_| {}).unwrap();
    let exported = std::fs::metadata(&path).unwrap().len();
    std::fs::remove_file(&path).unwrap();
    let recorded = live.size().unwrap();
    assert!(recorded <= LIVE_BUDGET, "a live recording grew to {recorded} bytes (budget {LIVE_BUDGET})");
    assert!(exported <= EXPORT_BUDGET, "an export grew to {exported} bytes (budget {EXPORT_BUDGET})");
}

/// Measured on 2026-12-04, in version 4, at 113,365 and 45,297 bytes, with
/// a quarter more for room.
const LIVE_BUDGET: u64 = 142_000;
const EXPORT_BUDGET: u64 = 57_000;

#[test]
fn closing_an_already_committed_run_adds_no_bytes() {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(1, TRANSPORT_PTY, b"xterm").unwrap();
    w.begin_logical_span(1).unwrap();
    w.end_span(2).unwrap();
    w.end_run(2, 1, 0).unwrap();
    let closed = w.storage().clone();
    w.commit().unwrap();
    assert_eq!(w.storage().size().unwrap(), closed.size().unwrap());
    let mut w = Writer::open(w.into_storage(), WriterConfig::default()).unwrap();
    assert_eq!(w.begin_run(3, TRANSPORT_PTY, b"xterm").unwrap(), 2);
    w.commit().unwrap();
    assert!(w.storage().size().unwrap() > closed.size().unwrap());
}
