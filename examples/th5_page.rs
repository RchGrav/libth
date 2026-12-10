//! Writes a format 5 recording as an HTML page:
//!
//!     cargo run --release --example th5_page -- FILE.th5 PAGE.html

use th::rec::file::Recording;
use th::rec::html::{Export, Theme};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: th5_page FILE.th5 PAGE.html");
        std::process::exit(2);
    }
    let run = || -> Result<(u64, usize), String> {
        let mut recording = Recording::open(args[1].as_ref()).map_err(|e| format!("cannot read {}: {e:?}", args[1]))?;
        let seconds = (recording.end_ns().map_err(|e| format!("{e:?}"))? - recording.origin_ns()) / 1_000_000_000;
        let what = Export { title: &args[1], theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
        let mut out = std::io::BufWriter::new(std::fs::File::create(&args[2]).map_err(|e| format!("cannot write {}: {e}", args[2]))?);
        recording.export_html(&what, &mut out).map_err(|e| format!("cannot write {}: {e:?}", args[2]))?;
        Ok((seconds, recording.chunks().len()))
    };
    match run() {
        Ok((seconds, chunks)) => println!("{}: {seconds} s, {chunks} chunks", args[2]),
        Err(message) => {
            eprintln!("th5_page: {message}");
            std::process::exit(1);
        }
    }
}
