//! Spec invariants ported from Codex's Format 6 suite (`record_feed.c`,
//! `record_moves.c`, `beat_capture.rs`, `rec6_scrollback.rs`) onto Pinot v2.0.

use th::pinot::archive::PinotArchive;
use th::pinot::block::BeatOp;
use th::pinot::layers::L_GLYPH;
use th::pinot::player::PinotPlayer;
use th::pinot::raw_beat::{RawBeatStream, RawBeatWriter};
use th::pinot::recorder::PinotRecorder;
use th::pinot::vt::PinotVt;
use th::pinot::Codec;

fn dump_view(player: &mut PinotPlayer) -> String {
    let v = player.compose_native();
    let mut s = String::new();
    for r in 0..v.screen.rows {
        for c in 0..v.screen.cols {
            let g = v.screen.get_cell(r, c)[L_GLYPH];
            s.push_str(if g == 0 { " " } else { player.glyphs.resolve(g) });
        }
        s.push('\n');
    }
    s
}

#[test]
fn fake_clear_screen_redraw_across_beat_suppresses_blank_and_false_keyframe() {
    let mut w = RawBeatWriter::new(10, 30);
    // Beat 0: draw a full stylized panel.
    let frame_a = b"\x1b[?1049h\x1b[1;1HHEADER ALPHA 01234567890\x1b[3;1HBODY LINE ONE XYZ\x1b[5;1HSTATUS: READY [A]";
    w.write_vt_out(0, frame_a);
    w.write_beat();

    // Beat 1: bare clear arrives right before beat boundary; redraw arrives on next beat!
    w.write_vt_out(60, b"\x1b[2J\x1b[2J");
    w.write_beat();
    let frame_b = b"\x1b[1;1HHEADER ALPHA 01234567890\x1b[3;1HBODY LINE ONE XYZ\x1b[5;1HSTATUS: READY [B]";
    w.write_vt_out(1, frame_b);
    w.write_beat();
    w.write_end(0);

    let stream = RawBeatStream::decode(&w.into_bytes()).unwrap();
    let (arch, _last) = stream.replay_into_pinot(Codec::Stored);
    let mut total_beats = 0usize;
    let mut kf_count = 0usize;
    for blk in &arch.blocks {
        for rec in &blk.records {
            total_beats += 1;
            if rec.is_keyframe() {
                kf_count += 1;
            }
        }
    }
    assert_eq!(kf_count, 1, "clear+redraw must not promote a false Full Keyframe (got {kf_count})");
    assert_eq!(total_beats, 2, "bare clear held across 1 beat must coalesce into 2 frames, not emit blank frame");

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&arch.encode().unwrap()).unwrap());
    p.seek_beat(0).unwrap();
    assert!(dump_view(&mut p).contains("[A]"));
    p.seek_beat(1).unwrap();
    let text_b = dump_view(&mut p);
    assert!(text_b.contains("[B]") && text_b.contains("HEADER ALPHA"));
}

#[test]
fn space_overwrite_and_el_erase_produce_zero_xor_delta() {
    let mut rec = PinotRecorder::new(6, 20, Codec::Stored);
    let mut vt = PinotVt::new(6, 20);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1H\x1b[31;1mHELLO\x1b[0m");
    rec.commit_beat(0);

    // Erase with EL (\x1b[K).
    vt.feed(&mut rec, b"\x1b[1;1H\x1b[K");
    rec.commit_beat(1);

    // Overwrite same region with plain spaces carrying fg/bold (non-visible attrs).
    vt.feed(&mut rec, b"\x1b[1;1H\x1b[32;1m     \x1b[0m");
    let delta = rec.commit_beat(2);
    assert!(
        delta.is_none_or(|d| !d.ops.iter().any(|o| matches!(o, BeatOp::SpatialXor(_)))),
        "plain spaces overwriting EL-erased cells must emit 0 SpatialXor bytes"
    );
}

#[test]
fn redraw_split_into_single_byte_reads_matches_bulk_read() {
    fn run(split: bool) -> PinotArchive {
        let mut rec = PinotRecorder::new(6, 20, Codec::Stored);
        let mut vt = PinotVt::new(6, 20);
        let init = b"\x1b[?1049h\x1b[1;1HHELLO";
        vt.feed(&mut rec, init);
        rec.commit_beat(0);
        let update = b"\x1b[?2026h\x1b[2J\x1b[1;1HHELLO!\x1b[?2026l";
        if split {
            for b in update {
                vt.feed(&mut rec, std::slice::from_ref(b));
            }
        } else {
            vt.feed(&mut rec, update);
        }
        rec.commit_beat(1);
        rec.finish()
    }
    let bulk = run(false).encode().unwrap();
    let byte_by_byte = run(true).encode().unwrap();
    assert_eq!(bulk, byte_by_byte, "single-byte PTY reads must match bulk read identically");
}

#[test]
fn interior_redraw_does_not_append_logical_history() {
    let mut rec = PinotRecorder::new(10, 30, Codec::Stored);
    let mut vt = PinotVt::new(10, 30);
    vt.feed(&mut rec, b"\x1b[1;8r\x1b[9;1HSTATUS 1\r\n");
    rec.commit_beat(0);
    let before = rec.logical.lines.len();
    // Rewrite interior rows inside [1..8] without scrolling row 0 off top.
    vt.feed(&mut rec, b"\x1b[3;1HINTERIOR A\x1b[4;1HINTERIOR B");
    rec.commit_beat(1);
    assert_eq!(rec.logical.lines.len(), before, "interior redraw must not pollute LOGICAL_ARENA");
}

#[test]
fn oversized_resize_is_ignored_and_unclosed_sync_releases_after_watchdog() {
    let mut rec = PinotRecorder::new(10, 20, Codec::Stored);
    let mut vt = PinotVt::new(10, 20);
    vt.on_resize(&mut rec, 4096, 4096);
    assert_eq!((vt.active_screen().rows, vt.active_screen().cols), (10, 20));
    vt.on_resize(&mut rec, 0, 80);
    assert_eq!((vt.active_screen().rows, vt.active_screen().cols), (10, 20));

    vt.feed(&mut rec, b"\x1b[?1049h\x1b[?2026h\x1b[1;1HHELD TEXT");
    for _ in 0..15 {
        assert!(!vt.on_beat_boundary(&mut rec));
    }
    assert!(vt.on_beat_boundary(&mut rec), "unclosed ?2026h must release on beat 16 watchdog");
    rec.commit_beat(16);
    let mut p = PinotPlayer::from_archive(rec.finish());
    p.seek_beat(16).unwrap();
    assert!(dump_view(&mut p).contains("HELD TEXT"));
}

#[test]
fn ed2_preserves_prior_console_scrollback_beyond_one_screen() {
    let mut rec = PinotRecorder::new(6, 30, Codec::Stored);
    let mut vt = PinotVt::new(6, 30);
    for i in 0..12 {
        vt.feed(&mut rec, format!("SCROLL LINE {i:02}\r\n").as_bytes());
    }
    rec.commit_beat(0);

    // ED 2 (CSI 2 J) clears the live screen but must preserve the 6 scrolled-off lines.
    vt.feed(&mut rec, b"\x1b[2J\x1b[1;1HAFTER ED2");
    vt.release_clear_hold(&mut rec);
    rec.commit_beat(1);

    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let kept: Vec<&str> = arch
        .logical
        .lines
        .iter()
        .filter(|l| !l.truncated)
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(kept.len(), 6, "ED 2 must preserve lines.len().saturating_sub(rows) prior scrollback, got {kept:?}");
    assert_eq!(kept[0], "SCROLL LINE 00");
    assert_eq!(kept[5], "SCROLL LINE 05");

    let mut p = PinotPlayer::from_archive(arch);
    p.seek_beat(1).unwrap();
    assert!(dump_view(&mut p).contains("AFTER ED2"));
    let scrolled = p.compose(30, 12);
    let mut back = String::new();
    for r in 0..scrolled.screen.rows {
        for c in 0..scrolled.screen.cols {
            let g = scrolled.screen.get_cell(r, c)[L_GLYPH];
            back.push_str(if g == 0 { " " } else { p.glyphs.resolve(g) });
        }
        back.push('\n');
    }
    assert!(back.contains("SCROLL LINE 00") && back.contains("SCROLL LINE 05"), "scrollback missing:\n{back}");
}
