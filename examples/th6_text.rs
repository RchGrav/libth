//! Inspect an exact recorded beat or find the first beat showing TEXT.
//! Accept the terminal recording, its run index, or a bundled executable.
//! Usage: th6_text FILE [SECONDS | --when TEXT] [--size COLSxROWS]

use std::path::Path;
use th::rec::native_player::{NativePlayer, PlayerConfig};
use th::BEAT_NS;

fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    let mut size = (80, 24);
    if let Some(i) = args.iter().position(|a| a == "--size") {
        let (c, r) = args[i + 1].split_once('x').expect("--size COLSxROWS");
        size = (c.parse().expect("columns"), r.parse().expect("rows"));
        args.drain(i..i + 2);
    }
    let path = Path::new(&args[1]);
    let cfg = PlayerConfig {
        autoplay: false,
        show_hud: false,
        filter_enabled: false,
        ..Default::default()
    };
    let mut player = if path.extension().is_some_and(|e| e == "runs") {
        NativePlayer::open_files(&path.with_extension("th6"), Some(path), cfg).unwrap()
    } else if let Ok(player) = NativePlayer::open_files(path, None, cfg.clone()) {
        player
    } else {
        let bytes = std::fs::read(path).unwrap();
        let data = th::rec::bundle::unpack_from_bytes(&bytes)
            .unwrap()
            .expect("not a recording");
        NativePlayer::from_bundle(data, Some(cfg)).unwrap()
    };
    let first = player.origin_ns();
    let through = player.end_ns();
    if args.get(2).map(String::as_str) == Some("--when") {
        let text = &args[3];
        // Each beat, and the archive's last moment: a change after the
        // last beat boundary is still found.
        let moments = (0..)
            .map(|i| first + i * BEAT_NS)
            .take_while(|at| *at < through)
            .chain(std::iter::once(through));
        for at in moments {
            player.snapshot(at, size.0, size.1).unwrap();
            if player
                .plain_lines()
                .iter()
                .any(|row| row.contains(text.as_str()))
            {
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
    player.snapshot(at, size.0, size.1).unwrap();
    let (cols, rows) = player.state().dims();
    let buffer = player.state().active_buffer();
    let mut out = format!(
        "# {cols}x{rows} buffer {buffer} length {:.3}s\n",
        (through - first) as f64 / 1e9
    );
    for row in player.plain_lines() {
        out.push_str(&row);
        out.push('\n');
    }
    // One write, and a closed pipe is not an error: the suite reads the
    // first line with head.
    let _ = std::io::Write::write_all(&mut std::io::stdout(), out.as_bytes());
}
