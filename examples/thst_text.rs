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
//! A moment between two runs (a program started again later) shows an
//! empty screen, `# COLSxROWS between runs`.
//!
//! The archive FILE says which moments are a screen and which are lines of
//! text. The screens are terminal moves in the file beside it, named as
//! FILE with the extension `th5` (recording format 5).
use std::fs::File;

use th::io::FileStorage;
use th::reader::Reader;
use th::rec::file::Recording;
use th::rec::frame::Frame;
use th::rec::{L_ATTR, L_GLYPH};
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

/// A screen as text: its size, what it is, and its rows.
struct Screen {
    cols: u32,
    rows: u32,
    what: String,
    text: Vec<String>,
}

/// The rows of a screen recorded as terminal moves (format 5).
fn rows_of_moves(screens: &Recording, f: &Frame) -> Vec<String> {
    let cells = &f.screens[usize::from(f.active)];
    (0..f.rows)
        .map(|row| {
            let mut line = String::new();
            for col in 0..f.cols {
                let c = cells.cell(f.index(row, col));
                let text = screens.text(c[L_GLYPH]).expect("a character of the code page");
                let second_half = col > 0 && text.is_empty() && {
                    let b = cells.cell(f.index(row, col - 1));
                    b[L_GLYPH] != 0 && b[L_ATTR] >> 12 & 3 == 2
                };
                match (text.is_empty(), second_half) {
                    (false, _) => line.push_str(&String::from_utf8_lossy(text)),
                    (true, false) => line.push(' '),
                    (true, true) => {}
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

/// The screen at `at`. The archive says whether the moment is lines of
/// text or a screen; a screen is in FILE.th5, beside the archive.
fn screen_at(reader: &mut Reader<FileStorage>, screens: &mut Option<Recording>, at: u64, size: (u32, u32)) -> Screen {
    let span = match reader.span_at(at) {
        Ok(span) => span,
        Err(th::Error::NotFound) => return Screen { cols: size.0, rows: size.1, what: "between runs".into(), text: Vec::new() },
        Err(e) => panic!("seek: {e:?}"),
    };
    if span.representation == th::gop::REPR_LOGICAL && at <= span.end_ns {
        let state = reader.layout_viewport(0, 0, size.0, size.1, Some(at)).expect("layout");
        let (cols, rows) = state.dims();
        return Screen { cols, rows, what: "lines".into(), text: rows_of(&state) };
    }
    let screens = screens.as_mut().expect("the archive has a screen span, and no .th5 file is beside it");
    let f = screens.seek(at, None).expect("seek in the .th5 file");
    Screen { cols: f.cols.into(), rows: f.rows.into(), what: format!("buffer {}", f.active), text: rows_of_moves(screens, &f) }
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
    let mut screens = Recording::open(&std::path::Path::new(&args[1]).with_extension("th5")).ok();
    if args.get(2).map(String::as_str) == Some("--when") {
        let text = &args[3];
        // Each beat, and the archive's last moment: a change after the
        // last beat boundary is still found.
        let moments = (0..).map(|i| first + i * BEAT_NS).take_while(|at| *at < through).chain(std::iter::once(through));
        for at in moments {
            if screen_at(&mut reader, &mut screens, at, size).text.iter().any(|row| row.contains(text.as_str())) {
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
    let screen = screen_at(&mut reader, &mut screens, at, size);
    let mut out = format!("# {}x{} {} length {:.3}s\n", screen.cols, screen.rows, screen.what, (through - first) as f64 / 1e9);
    for row in screen.text {
        out.push_str(&row);
        out.push('\n');
    }
    // One write, and a closed pipe is not an error: the suite reads the
    // first line with head.
    let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
}
