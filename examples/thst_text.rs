//! Reads an archive the way the suite needs to (tests/test_record.sh), to
//! check what the broker recorded. Times are seconds from the first run's
//! start.
//!
//! `thst_text FILE [SECONDS] [--size COLSxROWS]`: the text of the screen at
//! that moment; with no time, at the end. The first line is
//! `# COLSxROWS buffer B length Ns`. A moment recorded as lines of text (a
//! shell) has no size of its own: its lines are laid out at `--size`
//! (80x24 when not given), the newest at the bottom, and the first line is
//! `# COLSxROWS lines length Ns`.
//!
//! `thst_text FILE --when TEXT [--size COLSxROWS]`: the first moment, to a
//! beat (62.5 ms), at which the screen shows TEXT; exit status 1 if it
//! never does.
//!
//! `thst_text FILE --most-per-second`: the most screen transactions recorded
//! in one second of a screen span.
use std::fs::File;

use th::io::FileStorage;
use th::reader::Reader;
use th::state::State;
use th::BEAT_NS;

fn rows_of(state: &State) -> Vec<String> {
    let (cols, rows) = state.dims();
    let buffer = state.active_buffer();
    (0..rows)
        .map(|row| {
            let mut line = String::new();
            for col in 0..cols {
                let cell = state.cell(buffer, row, col).expect("cell");
                match cell.role {
                    1 => line.push_str(&String::from_utf8_lossy(&cell.text)),
                    0 => line.push(' '),
                    _ => {} // the second half of a wide glyph
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

/// The screen at `at`, and whether it was laid out from lines.
fn screen_at(reader: &mut Reader<FileStorage>, at: u64, size: (u32, u32)) -> (State, bool) {
    let span = reader.span_at(at).expect("seek");
    if span.representation == th::gop::REPR_LOGICAL && at <= span.end_ns {
        return (reader.layout_viewport(0, 0, size.0, size.1, Some(at)).expect("layout"), true);
    }
    (reader.seek_time(at).expect("seek").state, false)
}

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    let mut size = (80, 24);
    if let Some(i) = args.iter().position(|a| a == "--size") {
        let (c, r) = args[i + 1].split_once('x').expect("--size COLSxROWS");
        size = (c.parse().expect("columns"), r.parse().expect("rows"));
        args.drain(i..i + 2);
    }
    let file = File::open(&args[1]).expect("open");
    let mut reader = Reader::open(FileStorage::new(file)).expect("not an archive");
    let first = reader.run(1).expect("no run").start_ns;
    let through = reader.committed_through_ns();
    if args.get(2).map(String::as_str) == Some("--most-per-second") {
        // Each GOP record once, found from every beat: a second split at a
        // checkpoint has a record for each portion.
        let (mut seen, mut seconds) = (std::collections::BTreeSet::new(), std::collections::BTreeMap::new());
        for at in (0..).map(|i| first + i * BEAT_NS).take_while(|at| *at < through) {
            if let Ok(Some((gop, _, _))) = reader.gop_at(at) {
                if seen.insert((gop.span_id, gop.start_ns)) {
                    let events: u64 = gop.beats.iter().map(|b| b.event_count).sum();
                    *seconds.entry((gop.span_id, gop.gop_index)).or_insert(0u64) += events;
                }
            }
        }
        println!("{}", seconds.values().max().unwrap_or(&0));
        return;
    }
    if args.get(2).map(String::as_str) == Some("--when") {
        let text = &args[3];
        // Each beat, and the archive's last moment: a change after the
        // last beat boundary is still found.
        let moments = (0..).map(|i| first + i * BEAT_NS).take_while(|at| *at < through).chain(std::iter::once(through));
        for at in moments {
            let (state, _) = screen_at(&mut reader, at, size);
            if rows_of(&state).iter().any(|row| row.contains(text.as_str())) {
                println!("{:.4}", (at - first) as f64 / 1e9);
                return;
            }
        }
        std::process::exit(1);
    }
    let at = match args.get(2) {
        Some(s) => first + (s.parse::<f64>().expect("seconds") * 1e9) as u64,
        None => through,
    };
    let (state, lines) = screen_at(&mut reader, at, size);
    let (cols, rows) = state.dims();
    let what = if lines { "lines".to_string() } else { format!("buffer {}", state.active_buffer()) };
    let mut out = format!("# {cols}x{rows} {what} length {:.3}s\n", (through - first) as f64 / 1e9);
    for row in rows_of(&state) {
        out.push_str(&row);
        out.push('\n');
    }
    // One write, and a closed pipe is not an error: the suite reads the
    // first line with head.
    let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
}
