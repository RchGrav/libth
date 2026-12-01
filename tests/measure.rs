//! Not a pass-or-fail test: what a recording costs on disk. Run it with
//! `cargo test --release -p libth --test measure -- --ignored --nocapture`.

mod common;
use common::*;

use th::cell::Cell;
use th::change::Change;
use th::gop::TRANSPORT_PTY;
use th::io::{MemStorage, Storage};
use th::key::Key;
use th::state::State;
use th::txn::Transaction;
use th::writer::{Writer, WriterConfig};
use th::SECOND_NS;

const MS: u64 = 1_000_000;

/// A 120 by 40 screen of varied text, as a coding agent's screen is.
fn agent_screen() -> State {
    let mut s = spatial(120, 40);
    let words = ["fn", "let", "match", "self", "Result", "=>", "{", "}", "//", "state", "write", "0x1f"];
    for row in 0..40u32 {
        let mut col = 0u32;
        let mut i = row as usize * 7;
        while col < 110 {
            for ch in words[i % words.len()].chars() {
                s.set_cell(0, row, col, &glyph(&ch.to_string())).unwrap();
                col += 1;
            }
            col += 1;
            i += 1;
        }
    }
    s
}

fn set(w: &Writer<MemStorage>, row: u32, col: u32, cell: &Cell) -> Change {
    let key = Key::cell(0, row, col);
    Change::Replace { key, before: w.state().unwrap().get(&key).map(<[u8]>::to_vec), after: Some(cell.encode().unwrap()) }
}

#[test]
#[ignore]
fn what_a_minute_of_an_agent_costs() {
    let frames = ["\u{280B}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283C}", "\u{2834}"];
    for (name, redraw, type_text) in [("spinner only", false, false), ("spinner, full redraw every burst", true, false), ("spinner and a line of new text each second", false, true)] {
        let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
        w.begin_run(0, TRANSPORT_PTY, b"xterm-256color").unwrap();
        w.begin_spatial_span(0, agent_screen()).unwrap();
        let started = w.storage().size().unwrap();
        let clock = std::time::Instant::now();
        for tick in 0..600u64 {
            let t = tick * 100 * MS + 7 * MS;
            let mut changes = Vec::new();
            if redraw {
                // The whole screen cleared and drawn again as it was.
                let s = w.state().unwrap().clone();
                for row in 0..40 {
                    for col in 0..120 {
                        let key = Key::cell(0, row, col);
                        let now = s.get(&key).unwrap().to_vec();
                        let blank = Cell::empty().encode().unwrap();
                        changes.push(Change::Replace { key, before: Some(now.clone()), after: Some(blank.clone()) });
                        changes.push(Change::Replace { key, before: Some(blank), after: Some(now) });
                    }
                }
            }
            changes.push(set(&w, 39, 118, &glyph(frames[tick as usize % frames.len()])));
            if type_text && tick % 10 == 0 {
                let row = (tick / 10 % 38) as u32;
                for (col, ch) in format!("step {tick}: wrote 0x{:08x} bytes to the archive", tick * 2654435761).chars().enumerate() {
                    changes.push(set(&w, row, col as u32, &glyph(&ch.to_string())));
                }
            }
            w.record_transaction(t, &Transaction { changes, ..Transaction::default() }).unwrap();
        }
        w.end_span(60 * SECOND_NS).unwrap();
        let spent = clock.elapsed();
        let bytes = w.storage().size().unwrap() - started;
        println!("{name}: {} bytes for 60 s = {} bytes a second; recorded in {spent:.2?}", bytes, bytes / 60);
    }
}

/// What one full capture costs alone, and what it would cost compressed
/// against the capture before it (which the format does not do: §11.2).
#[test]
#[ignore]
fn what_a_capture_costs() {
    let before = agent_screen();
    let mut after = before.clone();
    after.set_cell(0, 39, 118, &glyph("\u{2819}")).unwrap();
    let (a, b) = (before.encode_anchor(), after.encode_anchor());
    let pack = |data: &[u8], reference: &[u8]| {
        let mut total = 0;
        for page in data.chunks(65_536) {
            let mut ctx = zstd_safe::CCtx::create();
            ctx.set_parameter(zstd_safe::CParameter::CompressionLevel(3)).unwrap();
            if !reference.is_empty() {
                ctx.set_parameter(zstd_safe::CParameter::WindowLog(21)).unwrap();
                ctx.ref_prefix(reference).unwrap();
            }
            let mut out = Vec::with_capacity(zstd_safe::compress_bound(page.len()));
            total += ctx.compress2(&mut out, page).unwrap();
        }
        total
    };
    println!("a capture of 120 by 40: {} bytes uncompressed", b.len());
    println!("compressed alone, as the format has it: {} bytes", pack(&b, &[]));
    println!("compressed against the capture before it: {} bytes", pack(&b, &a));
}
