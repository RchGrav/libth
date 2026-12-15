//! `th play` & standalone appended-binary runner: interactive native Rust TUI player
//! with forward/reverse shuttle, per-region mouse-wheel scrollback, optional embedded
//! log filter (`f` / `/`), and non-interactive `--cat` / `--dump-at` output modes.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Instant;

use th::rec::bundle::BundlePayload;
use th::rec::native_player::{NativePlayer, PlayerAction, PlayerConfig, PlayerKey, StateAnsiRenderer};

use crate::pty;

const USAGE: &str = "usage: th play [options] <FILE.th5>

Plays a Format 5/6 recording in your terminal (or dumps frames non-interactively).
  -s, --speed RATE      Initial playback speed in [-64..64], negative plays in reverse (default: 1.0)
  -l, --loop            Loop playback continuously
  --pause               Start paused at the initial frame
  --no-hud              Hide the bottom playback status bar
  --filter / --no-filter Enable or disable the interactive log filter (`f` / `/`)
  --thst FILE.thst      Optional logical archive to pair with FILE.th5 for hybrid log filtering
  --cat                 Print final screen lines to stdout and exit (non-interactive)
  --dump-at SECONDS     Print screen lines at SECONDS from start and exit (non-interactive)";

pub fn run(args: &[String]) -> Result<i32, String> {
    let parsed = parse_args(args, true)?;
    if parsed.help {
        println!("{USAGE}");
        return Ok(0);
    }
    let path = parsed.file.as_ref().ok_or(USAGE)?;
    let mut cfg = PlayerConfig {
        title: path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string(),
        initial_speed: parsed.speed.unwrap_or(1.0),
        loop_playback: parsed.loop_playback.unwrap_or(false),
        autoplay: !parsed.start_paused,
        show_hud: !parsed.no_hud,
        filter_enabled: parsed.filter.unwrap_or(true),
    };
    if parsed.cat || parsed.dump_at.is_some() {
        cfg.autoplay = false;
    }
    let mut player = NativePlayer::open_files(path, parsed.thst.as_deref(), cfg)
        .map_err(|e| format!("cannot open {}: {e:?}", path.display()))?;
    drive_player(&mut player, &parsed)
}

pub fn run_bundled(bundle: BundlePayload, args: &[String]) -> Result<i32, String> {
    let parsed = parse_args(args, false)?;
    if parsed.help {
        println!(
            "Standalone Format 6 recording binary ({})\n  Options: [-s SPEED] [-l|--loop] [--pause] [--no-hud] [--no-filter] [--cat] [--dump-at SEC]",
            if bundle.options.title.is_empty() { "embedded recording" } else { &bundle.options.title }
        );
        return Ok(0);
    }
    let mut cfg = PlayerConfig::from(&bundle.options);
    if let Some(sp) = parsed.speed { cfg.initial_speed = sp; }
    if let Some(lp) = parsed.loop_playback { cfg.loop_playback = lp; }
    if parsed.start_paused || parsed.cat || parsed.dump_at.is_some() { cfg.autoplay = false; }
    if parsed.no_hud { cfg.show_hud = false; }
    if let Some(f) = parsed.filter { cfg.filter_enabled = cfg.filter_enabled && f; }
    let mut player = NativePlayer::from_bundle(bundle, Some(cfg))
        .map_err(|e| format!("cannot open embedded recording: {e:?}"))?;
    drive_player(&mut player, &parsed)
}

#[derive(Default)]
struct PlayArgs {
    help: bool,
    file: Option<PathBuf>,
    thst: Option<PathBuf>,
    speed: Option<f64>,
    loop_playback: Option<bool>,
    start_paused: bool,
    no_hud: bool,
    filter: Option<bool>,
    cat: bool,
    dump_at: Option<f64>,
}

fn parse_args(args: &[String], want_file: bool) -> Result<PlayArgs, String> {
    let mut out = PlayArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => { out.help = true; return Ok(out); }
            "-s" | "--speed" => {
                i += 1;
                out.speed = Some(args.get(i).ok_or(USAGE)?.parse().map_err(|_| "invalid --speed")?);
            }
            "-l" | "--loop" => out.loop_playback = Some(true),
            "--no-loop" => out.loop_playback = Some(false),
            "--pause" => out.start_paused = true,
            "--no-hud" => out.no_hud = true,
            "--filter" => out.filter = Some(true),
            "--no-filter" => out.filter = Some(false),
            "--thst" => { i += 1; out.thst = Some(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            "--cat" => out.cat = true,
            "--dump-at" => {
                i += 1;
                out.dump_at = Some(args.get(i).ok_or(USAGE)?.parse().map_err(|_| "invalid --dump-at")?);
            }
            s if s.starts_with('-') => return Err(format!("unknown flag '{s}'")),
            s if want_file && out.file.is_none() => out.file = Some(PathBuf::from(s)),
            s => return Err(format!("unexpected argument '{s}'")),
        }
        i += 1;
    }
    Ok(out)
}

fn drive_player(player: &mut NativePlayer, opts: &PlayArgs) -> Result<i32, String> {
    let is_tty = unsafe { libc::isatty(libc::STDOUT_FILENO) == 1 && libc::isatty(libc::STDIN_FILENO) == 1 };
    if opts.cat || opts.dump_at.is_some() || !is_tty {
        let target_ns = match opts.dump_at {
            Some(sec) => player.origin_ns().saturating_add((sec.max(0.0) * 1e9) as u64),
            None => player.end_ns(),
        };
        player.seek_ns(target_ns).map_err(|e| format!("seek failed: {e:?}"))?;
        for line in player.plain_lines() {
            println!("{line}");
        }
        return Ok(0);
    }

    let _raw = pty::Raw::enter();
    // Switch to alternate screen and enable SGR mouse wheel/click reporting.
    pty::write_all(1, b"\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[2J");
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            pty::write_all(1, b"\x1b[?1006l\x1b[?1000l\x1b[?25h\x1b[0m\x1b[?1049l");
        }
    }
    let _guard = Guard;

    let mut renderer = StateAnsiRenderer::default();
    let (mut rows, mut cols) = pty::size().unwrap_or((24, 80));
    if let Ok(bytes) = player.render_ansi(rows, cols, &mut renderer) {
        pty::write_all(1, &bytes);
    }

    let mut last_tick = Instant::now();
    let mut in_buf = [0u8; 256];
    loop {
        let timeout_ms = if player.is_playing() { 16 } else { 250 };
        let filter_fd = player.filter_fd().unwrap_or(-1);
        let mut pfds = [
            libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: filter_fd, events: libc::POLLIN, revents: 0 },
        ];
        unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };

        let mut dirty = false;
        if pty::RESIZED.swap(false, Ordering::Relaxed) {
            if let Some((r, c)) = pty::size() {
                rows = r;
                cols = c;
                renderer.reset();
                dirty = true;
            }
        }
        if pfds[1].revents & libc::POLLIN != 0 && player.poll_filter() {
            dirty = true;
        }
        if pfds[0].revents & libc::POLLIN != 0 {
            let n = pty::read(0, &mut in_buf);
            if n > 0 {
                match dispatch_input(player, &in_buf[..n as usize])? {
                    PlayerAction::Quit => break,
                    PlayerAction::Redraw => dirty = true,
                    PlayerAction::None => {}
                }
            }
        }

        let now = Instant::now();
        let dt_ns = now.duration_since(last_tick).as_nanos() as u64;
        last_tick = now;
        if player.tick(dt_ns).map_err(|e| format!("playback error: {e:?}"))? {
            dirty = true;
        }
        if dirty {
            if let Ok(bytes) = player.render_ansi(rows, cols, &mut renderer) {
                pty::write_all(1, &bytes);
            }
        }
    }
    Ok(0)
}

fn dispatch_input(player: &mut NativePlayer, mut b: &[u8]) -> Result<PlayerAction, String> {
    let mut act = PlayerAction::None;
    while !b.is_empty() {
        // SGR mouse: `\x1b[<cb;cx;cyM` or `m`
        if b.starts_with(b"\x1b[<") {
            if let Some(end_off) = b[3..].iter().position(|&c| c == b'M' || c == b'm') {
                let release = b[3 + end_off] == b'm';
                if let Ok(s) = std::str::from_utf8(&b[3..3 + end_off]) {
                    let mut parts = s.split(';');
                    if let (Some(cb), Some(cx), Some(cy)) = (
                        parts.next().and_then(|x| x.parse::<u16>().ok()),
                        parts.next().and_then(|x| x.parse::<u16>().ok()),
                        parts.next().and_then(|x| x.parse::<u16>().ok()),
                    ) {
                        let col = cx.saturating_sub(1);
                        let row = cy.saturating_sub(1);
                        let changed = !release
                            && ((cb == 64 && player.handle_wheel(row, col, 3).unwrap_or(false))
                                || (cb == 65 && player.handle_wheel(row, col, -3).unwrap_or(false))
                                || (cb == 2 && player.open_filter(Some((row, col))).unwrap_or(false)));
                        if changed {
                            act = PlayerAction::Redraw;
                        }
                    }
                }
                b = &b[3 + end_off + 1..];
                continue;
            }
        }
        let (key, consumed) = parse_one_key(b);
        b = &b[consumed..];
        if let Some(k) = key {
            match player.handle_key(k).map_err(|e| format!("{e:?}"))? {
                PlayerAction::Quit => return Ok(PlayerAction::Quit),
                PlayerAction::Redraw => act = PlayerAction::Redraw,
                PlayerAction::None => {}
            }
        }
    }
    Ok(act)
}

fn parse_one_key(b: &[u8]) -> (Option<PlayerKey>, usize) {
    if b.starts_with(b"\x1b[2~") { return (Some(PlayerKey::Insert), 4); }
    if b.starts_with(b"\x1b[3~") { return (Some(PlayerKey::Delete), 4); }
    if b.starts_with(b"\x1b[A") { return (Some(PlayerKey::Up), 3); }
    if b.starts_with(b"\x1b[B") { return (Some(PlayerKey::Down), 3); }
    if b.starts_with(b"\x1b[C") { return (Some(PlayerKey::Right), 3); }
    if b.starts_with(b"\x1b[D") { return (Some(PlayerKey::Left), 3); }
    if b.starts_with(b"\x1b[H") || b.starts_with(b"\x1b[1~") { return (Some(PlayerKey::Home), if b[2] == b'H' { 3 } else { 4 }); }
    if b.starts_with(b"\x1b[F") || b.starts_with(b"\x1b[4~") { return (Some(PlayerKey::End), if b[2] == b'F' { 3 } else { 4 }); }
    if b.starts_with(b"\x1b[5~") { return (Some(PlayerKey::PageUp), 4); }
    if b.starts_with(b"\x1b[6~") { return (Some(PlayerKey::PageDown), 4); }
    match b[0] {
        0x1b => (Some(PlayerKey::Escape), 1),
        b'\r' | b'\n' => (Some(PlayerKey::Enter), 1),
        0x7f | 0x08 => (Some(PlayerKey::Backspace), 1),
        c @ 1..=26 => (Some(PlayerKey::Ctrl((b'a' + c - 1) as char)), 1),
        _ => {
            let s = String::from_utf8_lossy(b);
            if let Some(ch) = s.chars().next() {
                (Some(PlayerKey::Char(ch)), ch.len_utf8().min(b.len()))
            } else {
                (None, 1)
            }
        }
    }
}
