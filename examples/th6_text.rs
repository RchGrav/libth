//! Inspect an exact recorded beat or find the first beat showing TEXT in a Pinot v7 archive.
//! Usage: th6_text FILE [SECONDS | --when TEXT] [--size COLSxROWS]

use std::path::Path;
use th::pinot::{chunks, player::PinotPlayer, search_pinot::dump_view_text};
use th::BEAT_NS;

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: th6_text FILE [SECONDS | --when TEXT] [--size COLSxROWS]");
        std::process::exit(2);
    }
    let explicit_size = args.iter().any(|a| a == "--size");
    let mut size = (80usize, 24usize);
    if let Some(i) = args.iter().position(|a| a == "--size") {
        let (c, r) = args[i + 1].split_once('x').expect("--size COLSxROWS");
        size = (c.parse().expect("columns"), r.parse().expect("rows"));
        args.drain(i..i + 2);
    }
    let path = Path::new(&args[1]);
    let root = if chunks::is_archive(path) {
        path.to_owned()
    } else if path.with_extension("pinot").exists() {
        path.with_extension("pinot")
    } else {
        path.to_owned()
    };
    let mut launches = Vec::new();
    if root.is_dir() {
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if let Ok(origin) = u64::from_str_radix(&entry.file_name().to_string_lossy(), 16) {
                    launches.push((origin, entry.path()));
                }
            }
        }
    }
    if launches.is_empty() {
        launches.push((0, root));
    }
    launches.sort();
    let first = launches[0].0;
    if args.get(2).map(String::as_str) == Some("--when") {
        let needle = &args[3];
        for (origin, dir) in &launches {
            let mut player = PinotPlayer::from_archive(chunks::open(dir).unwrap().0);
            let mut from = 0;
            while let Some(beat) = player.next_active_beat(from) {
                player.seek_beat(beat).unwrap();
                let view = player.compose(size.0 as u16, size.1 as u16);
                if dump_view_text(&view, &player.glyphs).contains(needle) {
                    println!("{:.4}", (origin - first) as f64 / 1e9 + beat as f64 / 16.0);
                    return;
                }
                from = beat + 1;
            }
        }
        std::process::exit(1);
    }
    let at = args
        .get(2)
        .map(|s| first + (s.parse::<f64>().expect("seconds") * 1e9) as u64);
    let (origin, dir) = launches
        .iter()
        .rev()
        .find(|(t, _)| *t <= at.unwrap_or(u64::MAX))
        .unwrap();
    let (archive, _) = chunks::open(dir).unwrap();
    let duration = archive.total_beats;
    let mut player = PinotPlayer::from_archive(archive);
    let target = at.map_or(duration, |ns| ns.saturating_sub(*origin) / BEAT_NS);
    player.seek_beat(target).unwrap();
    let (cols, rows) = if player.spatial.alt_screen() || !explicit_size {
        (player.spatial.term_cols, player.spatial.term_rows)
    } else {
        (size.0 as u16, size.1 as u16)
    };
    let view = player.compose(cols, rows);
    let buffer = u8::from(player.spatial.alt_screen());
    let text = dump_view_text(&view, &player.glyphs);
    let out = format!("# {cols}x{rows} buffer {buffer} length {:.3}s\n{text}", duration as f64 / 16.0);
    let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
}
