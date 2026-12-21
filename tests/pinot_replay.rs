//! Integration tests replaying Format 6 (`.th6` / `.html`) recordings into
//! Pinot v2.0 (`PINOT002` Quad-Stream Split-Plane).

use std::fmt::Write as _;
use std::path::Path;

use th::pinot::archive::PinotArchive;
use th::pinot::layers::L_GLYPH;
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::vt::PinotVt;
use th::pinot::{Codec, BEAT_NS};
use th::rec::recorder::CellIn;
use th::rec::replay::{extract_replay, LoadedRecording, ReplayEvent};
use th::rec::save::FileRecorder;

fn replay_loaded(loaded: &LoadedRecording, codec: Codec) -> (PinotArchive, u64) {
    let mut rec = PinotRecorder::new(loaded.init_rows, loaded.init_cols, codec);
    let mut vt = PinotVt::new(loaded.init_rows, loaded.init_cols);
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = String::with_capacity(32);
    let mut cur_beat = 0u64;
    let mut in_sync = false;
    let mut saw_any = false;
    let (mut mtop, mut mbot) = (0u16, loaded.init_rows.saturating_sub(1));
    let mut rows_now = loaded.init_rows;

    let flush = |b: &mut Vec<u8>, v: &mut PinotVt, r: &mut PinotRecorder| {
        if !b.is_empty() {
            v.feed(r, b);
            b.clear();
        }
    };

    for ev in &loaded.events {
        let now = match ev {
            ReplayEvent::Write { now_ns, .. }
            | ReplayEvent::Cursor { now_ns, .. }
            | ReplayEvent::CursorFlags { now_ns, .. }
            | ReplayEvent::Scroll { now_ns, .. }
            | ReplayEvent::Resize { now_ns, .. }
            | ReplayEvent::Screen { now_ns, .. }
            | ReplayEvent::Extra { now_ns, .. }
            | ReplayEvent::Bell { now_ns } => Some(*now_ns),
            ReplayEvent::BeginChange | ReplayEvent::EndChange => None,
        };
        if let Some(ns) = now {
            let b = ns.saturating_sub(loaded.origin_ns) / BEAT_NS;
            if saw_any && b > cur_beat && !in_sync {
                flush(&mut buf, &mut vt, &mut rec);
                rec.commit_beat(cur_beat);
                cur_beat = b;
            } else if !saw_any {
                cur_beat = b;
                saw_any = true;
            }
        }
        match ev {
            ReplayEvent::BeginChange => { in_sync = true; buf.extend_from_slice(b"\x1b[?2026h"); }
            ReplayEvent::EndChange => { buf.extend_from_slice(b"\x1b[?2026l"); in_sync = false; }
            ReplayEvent::Resize { rows, cols, .. } => {
                flush(&mut buf, &mut vt, &mut rec);
                vt.on_resize(&mut rec, *rows, *cols);
                rows_now = *rows;
                mtop = 0;
                mbot = rows.saturating_sub(1);
            }
            ReplayEvent::Screen { alternate, .. } => {
                buf.extend_from_slice(if *alternate { b"\x1b[?1049h" } else { b"\x1b[?1049l" });
            }
            ReplayEvent::Scroll { top, bottom, k, .. } => {
                if *top != mtop || *bottom != mbot {
                    tmp.clear();
                    if *top == 0 && *bottom + 1 >= rows_now {
                        tmp.push_str("\x1b[r");
                    } else {
                        let _ = write!(tmp, "\x1b[{};{}r", top + 1, bottom + 1);
                    }
                    buf.extend_from_slice(tmp.as_bytes());
                    mtop = *top;
                    mbot = *bottom;
                }
                tmp.clear();
                if *k > 0 { let _ = write!(tmp, "\x1b[{}S", *k); }
                else if *k < 0 { let _ = write!(tmp, "\x1b[{}T", -*k); }
                buf.extend_from_slice(tmp.as_bytes());
            }
            ReplayEvent::Write { row, col, cells, .. } => {
                tmp.clear();
                let _ = write!(tmp, "\x1b[{};{}H", row + 1, col + 1);
                buf.extend_from_slice(tmp.as_bytes());
                let mut skip_trail = false;
                for c in cells {
                    let w = (c.attr >> 12) & 3;
                    if skip_trail && w == 0 && c.text.is_empty() {
                        skip_trail = false;
                        continue;
                    }
                    skip_trail = w == 2;
                    tmp.clear();
                    tmp.push_str("\x1b[0");
                    if (1..=256).contains(&c.fg) { let _ = write!(tmp, ";38;5;{}", c.fg - 1); }
                    if (1..=256).contains(&c.bg) { let _ = write!(tmp, ";48;5;{}", c.bg - 1); }
                    tmp.push('m');
                    buf.extend_from_slice(tmp.as_bytes());
                    if c.text.is_empty() { buf.push(b' '); } else { buf.extend_from_slice(&c.text); }
                }
            }
            ReplayEvent::Cursor { row, col, .. } => {
                tmp.clear();
                let _ = write!(tmp, "\x1b[{};{}H", row + 1, col + 1);
                buf.extend_from_slice(tmp.as_bytes());
            }
            ReplayEvent::CursorFlags { flags, .. } => {
                buf.extend_from_slice(if (*flags & 1) != 0 { b"\x1b[?25h" } else { b"\x1b[?25l" });
            }
            ReplayEvent::Bell { .. } => buf.push(b'\x07'),
            ReplayEvent::Extra { .. } => {}
        }
    }
    if in_sync {
        buf.extend_from_slice(b"\x1b[?2026l");
    }
    flush(&mut buf, &mut vt, &mut rec);
    rec.commit_beat(cur_beat);
    (rec.finish(), cur_beat)
}

fn view_text(player: &mut PinotPlayer) -> String {
    let v = player.compose_native();
    let mut out = String::new();
    for r in 0..v.screen.rows {
        for c in 0..v.screen.cols {
            let cell = v.screen.get_cell(r, c);
            if (cell[3] & th::pinot::color::attr::WIDE_TRAIL) != 0 { continue; }
            let g = cell[L_GLYPH];
            out.push_str(if g == 0 { " " } else { player.glyphs.resolve(g) });
        }
        out.push('\n');
    }
    out
}

#[test]
fn format6_replay_into_pinot_roundtrip() {
    let path = std::env::temp_dir().join(format!("th_pinot_replay_{}.th6", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut fr = FileRecorder::create(&path, 12, 40, 1_000_000_000, 12).expect("create th6");
    let r = fr.recorder();

    let write_line = |rec: &mut th::rec::recorder::Recorder, ns: u64, row: u16, s: &str| {
        let owned: Vec<String> = s.chars().map(|ch| ch.to_string()).collect();
        let cells: Vec<CellIn<'_>> = owned
            .iter()
            .map(|ch| CellIn { text: ch.as_bytes(), fg: 3, bg: 0, attr: 1 << 12, underline_color: 0, link: 0 })
            .collect();
        rec.write(ns, row, 0, &cells).expect("write");
    };

    write_line(r, 1_000_000_000, 0, "hello format6");
    r.scroll(1_062_500_000, 0, 11, 1).expect("scroll");
    write_line(r, 1_062_500_000, 11, "scrolled line");
    r.begin_change();
    write_line(r, 1_125_000_000, 1, "sync update ok");
    r.try_end_change().expect("end change");
    r.resize(1_250_000_000, 16, 50).expect("resize");
    write_line(r, 1_250_000_000, 0, "after resize 16x50");
    fr.finish(1_312_500_000).expect("finish th6");

    let loaded = extract_replay(&path).expect("extract_replay");
    let _ = std::fs::remove_file(&path);
    let (archive, max_beat) = replay_loaded(&loaded, Codec::Zstd);
    let encoded = archive.encode().expect("encode pinot");
    let decoded = PinotArchive::decode(&encoded).expect("decode pinot");
    assert_eq!(decoded.blocks.len(), archive.blocks.len());

    let mut player = PinotPlayer::from_archive(decoded);
    player.seek_beat(max_beat).expect("seek end");
    assert!(view_text(&mut player).contains("after resize 16x50"));
    player.seek_beat(0).expect("seek start");
    assert!(view_text(&mut player).contains("hello format6"));
}

#[test]
fn real_session_recording_playback() {
    let env_path = std::env::var("BACKMUX_REAL_RECORDING").ok();
    let candidate = env_path
        .as_deref()
        .map(Path::new)
        .unwrap_or_else(|| Path::new("/Users/rich/backmux/real.html"));
    if !candidate.exists() {
        eprintln!("skipping real_session_recording_playback: {} not present", candidate.display());
        return;
    }
    let loaded = extract_replay(candidate).expect("extract real recording");
    let (archive, max_beat) = replay_loaded(&loaded, Codec::Zstd);
    let encoded = archive.encode().expect("encode real pinot");
    let decoded = PinotArchive::decode(&encoded).expect("decode real pinot");
    assert_eq!(decoded.blocks.len(), archive.blocks.len());

    let mut player = PinotPlayer::from_archive(decoded);
    for pct in [0u64, 50, 100] {
        player.seek_beat(max_beat * pct / 100).expect("seek");
        assert!(player.last_seek_ops <= 20, "unexpected seek ops: {}", player.last_seek_ops);
        assert!(!view_text(&mut player).trim().is_empty() || pct == 0);
    }
}
