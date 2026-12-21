//! Spec invariants ported from Codex's Format 6 suite (`record_feed.c`,
//! `record_moves.c`, `beat_capture.rs`, `rec6_scrollback.rs`) onto Pinot v2.0.

use th::pinot::archive::PinotArchive;
use th::pinot::block::BeatOp;
use th::pinot::color::attr;
use th::pinot::layers::{Screen, L_ATTR, L_BG, L_GLYPH};
use th::pinot::player::PinotPlayer;
use th::pinot::raw_beat::{RawBeatStream, RawBeatWriter};
use th::pinot::recorder::PinotRecorder;
use th::pinot::vt::PinotVt;
use th::pinot::{Codec, Speed, Tick};

fn screen_text(screen: &Screen, player: &PinotPlayer) -> String {
    let mut s = String::new();
    for r in 0..screen.rows {
        for c in 0..screen.cols {
            let g = screen.get_cell(r, c)[L_GLYPH];
            s.push_str(if g == 0 { " " } else { player.glyphs.resolve(g) });
        }
        s.push('\n');
    }
    s
}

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
    assert_eq!(kept.len(), 12, "ED 2 must preserve prior scrollback without truncating LOGICAL_ARENA, got {kept:?}");
    assert_eq!(kept[0], "SCROLL LINE 00");
    assert_eq!(kept[5], "SCROLL LINE 05");

    let mut p = PinotPlayer::from_archive(arch);
    p.seek_beat(1).unwrap();
    assert!(dump_view(&mut p).contains("AFTER ED2"));
    p.scroll_up = 6;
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

#[test]
fn continuous_3000_clear_redraw_pictures_and_multi_cycle_single_feed_survive() {
    let mut rec = PinotRecorder::new(4, 24, Codec::Stored);
    let mut vt = PinotVt::new(4, 24);
    vt.feed(&mut rec, b"\x1b[?1049h");

    // 100 beats x 30 complete `CSI 2 J + draw` cycles in a SINGLE `vt.feed()` read = 3,000 pictures.
    const BEATS: usize = 100;
    const PER_READ: usize = 30;
    for b in 0..BEATS {
        let mut chunk = Vec::with_capacity(PER_READ * 32);
        for k in 0..PER_READ {
            let id = b * PER_READ + k;
            use std::io::Write as _;
            let _ = write!(chunk, "\x1b[2J\x1b[1;1HFRAME #{id:04}");
        }
        vt.feed(&mut rec, &chunk);
        assert!(vt.on_beat_boundary(&mut rec), "drawn clear hold must release at beat {b}");
        rec.commit_beat(b as u64);
    }

    let wire = rec.finish().encode().unwrap();
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&wire).unwrap());
    let mut observed = 0usize;
    for b in 0..BEATS {
        let pics = p.beat_pictures(b as u64).unwrap();
        assert_eq!(pics.len(), PER_READ, "beat {b} must preserve all {PER_READ} pictures");
        for (k, grid) in pics.iter().enumerate() {
            let expected = format!("FRAME #{:04}", b * PER_READ + k);
            let txt = screen_text(grid, &p);
            assert!(txt.contains(&expected), "missing {expected} in beat {b} pic {k}: {txt:?}");
            observed += 1;
        }
    }
    assert_eq!(observed, 3_000, "all 3,000 continuous clear/redraw pictures must survive");

    // Verify chronological SlowSubBeat stepping on beat 1 (first, intermediate, final).
    p.speed = Speed::from_shift(-7).unwrap();
    p.step_to(Tick::new(1, 0)).unwrap();
    assert!(screen_text(p.spatial_grid(), &p).contains("FRAME #0030"), "SlowSubBeat(1, 0) must show first picture");
    p.step_to(Tick::new(1, 32)).unwrap();
    assert!(screen_text(p.spatial_grid(), &p).contains("FRAME #0045"), "SlowSubBeat(1, 32) must show intermediate picture");
    p.step_to(Tick::new(1, 63)).unwrap();
    assert!(screen_text(p.spatial_grid(), &p).contains("FRAME #0059"), "SlowSubBeat(1, 63) must show final picture");

    // Verify A -> B -> A within a single beat retains intermediate B and steps chronologically.
    let mut rec_aba = PinotRecorder::new(4, 16, Codec::Stored);
    let mut vt_aba = PinotVt::new(4, 16);
    vt_aba.feed(&mut rec_aba, b"\x1b[?1049h\x1b[1;1HSTATE_A");
    rec_aba.commit_beat(0);
    vt_aba.feed(&mut rec_aba, b"\x1b[2J\x1b[1;1HSTATE_B\x1b[2J\x1b[1;1HSTATE_A");
    assert!(vt_aba.on_beat_boundary(&mut rec_aba));
    assert!(rec_aba.commit_beat(1).is_some(), "A->B->A beat must not be dropped as silent");
    let mut p_aba = PinotPlayer::from_archive(PinotArchive::decode(&rec_aba.finish().encode().unwrap()).unwrap());
    let pics = p_aba.beat_pictures(1).unwrap();
    assert_eq!(pics.len(), 2);
    assert!(screen_text(&pics[0], &p_aba).contains("STATE_B"));
    assert!(screen_text(&pics[1], &p_aba).contains("STATE_A"));
    p_aba.speed = Speed::from_shift(-7).unwrap();
    for (sub, want) in [(0, "STATE_B"), (1, "STATE_B"), (32, "STATE_A"), (63, "STATE_A")] {
        p_aba.step_to(Tick::new(1, sub)).unwrap();
        let txt = screen_text(p_aba.spatial_grid(), &p_aba);
        assert!(txt.contains(want), "SlowSubBeat(1, {sub}) expected {want}, got {txt:?}");
    }
}

#[test]
fn bare_clear_without_redraw_visible_at_beat_plus_2_and_at_eof() {
    // 1. Bare clear with no redraw held at beat+1, visible at beat+2 (repeated clear keeps deadline).
    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HVISIBLE_BEFORE");
    rec.commit_beat(0);

    vt.feed(&mut rec, b"\x1b[2J");
    assert!(!vt.on_beat_boundary(&mut rec), "bare clear must be held at beat+1");
    vt.feed(&mut rec, b"\x1b[2J"); // repeated bare clear must not extend deadline
    assert!(vt.on_beat_boundary(&mut rec), "bare clear must become visible at beat+2");
    rec.commit_beat(2);

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(0).unwrap();
    assert!(dump_view(&mut p).contains("VISIBLE_BEFORE"));
    p.seek_beat(2).unwrap();
    assert!(!dump_view(&mut p).contains("VISIBLE_BEFORE"), "beat+2 must show genuine blank");

    // 2. Bare clear with no redraw at EOF via RawBeatStream.
    let mut w = RawBeatWriter::new(6, 24);
    w.write_vt_out(0, b"\x1b[?1049h\x1b[1;1HEOF_BEFORE");
    w.write_beat();
    w.write_vt_out(10, b"\x1b[2J");
    w.write_beat();
    w.write_end(0);
    let (arch, last) = RawBeatStream::decode(&w.into_bytes()).unwrap().replay_into_pinot(Codec::Stored);
    let mut p2 = PinotPlayer::from_archive(PinotArchive::decode(&arch.encode().unwrap()).unwrap());
    p2.seek_beat(0).unwrap();
    assert!(dump_view(&mut p2).contains("EOF_BEFORE"));
    p2.seek_beat(last).unwrap();
    assert!(!dump_view(&mut p2).contains("EOF_BEFORE"), "bare clear must resolve as blank at EOF");
}

#[test]
fn clear_hold_resolves_before_resize_and_alt_screen_barriers() {
    // 1. Resize barrier in RawBeatStream preserves old-geometry picture without shifting REC_BEAT timeline.
    let mut w = RawBeatWriter::new(6, 20);
    w.write_vt_out(0, b"\x1b[?1049h\x1b[1;1HOLD_FRAME");
    w.write_beat();
    w.write_vt_out(5, b"\x1b[2J\x1b[1;1HBEFORE_RESIZE");
    w.write_resize(10, 8, 30);
    w.write_vt_out(15, b"\x1b[1;1HAFTER_RESIZE");
    w.write_beat();
    w.write_vt_out(0, b"\x1b[1;1HBEAT_TWO");
    w.write_beat();
    w.write_end(0);

    let (arch, last) = RawBeatStream::decode(&w.into_bytes()).unwrap().replay_into_pinot(Codec::Stored);
    assert_eq!(last, 2, "resize must not insert an extra beat or shift REC_BEAT timeline");
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&arch.encode().unwrap()).unwrap());
    let pics1 = p.beat_pictures(1).unwrap();
    assert_eq!(pics1.len(), 2);
    assert_eq!((pics1[0].rows, pics1[0].cols), (6, 20));
    assert!(screen_text(&pics1[0], &p).contains("BEFORE_RESIZE"));
    assert_eq!((pics1[1].rows, pics1[1].cols), (8, 30));
    assert!(screen_text(&pics1[1], &p).contains("AFTER_RESIZE"));
    p.seek_beat(2).unwrap();
    assert!(dump_view(&mut p).contains("BEAT_TWO"));

    // 2. Direct multi-cycle [A, B] + bare clear before ?1049l and direct vt.on_resize(5, 20).
    for use_resize in [false, true] {
        for bare_only in [false, true] {
            let mut rec = PinotRecorder::new(4, 16, Codec::Stored);
            let mut vt = PinotVt::new(4, 16);
            vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HZ");
            rec.commit_beat(0);
            if bare_only {
                vt.feed(&mut rec, b"\x1b[2J");
            } else {
                vt.feed(&mut rec, b"\x1b[2J\x1b[1;1HA\x1b[2J\x1b[1;1HB");
            }
            if use_resize {
                vt.on_resize(&mut rec, 5, 20);
            } else {
                vt.feed(&mut rec, b"\x1b[?1049l");
            }
            assert!(!vt.clear_held);
            assert!(vt.on_beat_boundary(&mut rec));
            rec.commit_beat(1);

            let mut pl = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
            let pics = pl.beat_pictures(1).unwrap();
            if bare_only {
                assert_eq!(pics.len(), 2, "bare clear before barrier must survive");
                assert_eq!((pics[0].rows, pics[0].cols), (4, 16));
                assert!(!screen_text(&pics[0], &pl).contains('Z'), "old-screen bare blank must be blank");
            } else {
                assert_eq!(pics.len(), 3, "both A and B must survive before barrier");
                assert_eq!((pics[0].rows, pics[0].cols), (4, 16));
                assert_eq!((pics[1].rows, pics[1].cols), (4, 16));
                assert!(screen_text(&pics[0], &pl).contains('A'));
                assert!(screen_text(&pics[1], &pl).contains('B'));
                pl.speed = Speed::from_shift(-7).unwrap();
                pl.step_to(Tick::new(1, 0)).unwrap();
                assert!(screen_text(pl.spatial_grid(), &pl).contains('A'));
                pl.step_to(Tick::new(1, 32)).unwrap();
                assert!(screen_text(pl.spatial_grid(), &pl).contains('B'));
            }
            let last_pic = pics.last().unwrap();
            let want_dims = if use_resize { (5, 20) } else { (0, 16) };
            assert_eq!((last_pic.rows, last_pic.cols), want_dims);
        }
    }

    // 3. ?1049h barrier preserves pending primary clear+draw before switching to alt screen.
    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);
    vt.feed(&mut rec, b"\x1b[2J\x1b[1;1HPRIMARY_NEW\x1b[?1049h\x1b[1;1HALT_SCREEN");
    assert!(!vt.clear_held);
    rec.commit_beat(0);
    let mut p2 = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    let pics0 = p2.beat_pictures(0).unwrap();
    assert_eq!(pics0.len(), 2);
    assert!(screen_text(&pics0[0], &p2).contains("PRIMARY_NEW"));
    assert!(screen_text(&pics0[1], &p2).contains("ALT_SCREEN"));
}

#[test]
fn clear_hold_is_subordinate_to_outer_sync_2026_hold() {
    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HBASE");
    rec.commit_beat(0);

    // Inside ?2026h, multiple CSI 2 J + draw cycles must NOT release or leak subbeats.
    vt.feed(&mut rec, b"\x1b[?2026h\x1b[2J\x1b[1;1HPARTIAL_1\x1b[2J\x1b[1;1HPARTIAL_2\x1b[2J");
    assert!(vt.sync_held() && !vt.clear_held);
    assert_eq!(rec.pending_subbeat_count(), 0, "clears inside ?2026h must not leak subbeats");
    for _ in 0..5 {
        assert!(!vt.on_beat_boundary(&mut rec), "clear inside ?2026h must not expire at beat+2");
    }
    vt.feed(&mut rec, b"\x1b[1;1HFINAL_SYNC\x1b[?2026l");
    assert!(!vt.hold_active());
    assert!(vt.on_beat_boundary(&mut rec));
    rec.commit_beat(6);

    // Bare CSI 2 J before ?2026h is subsumed so ?2026l releases cleanly.
    vt.feed(&mut rec, b"\x1b[2J\x1b[?2026h\x1b[1;1HSUBSUMED_OK\x1b[?2026l");
    assert!(!vt.hold_active(), "?2026l must release subsumed bare clear");
    rec.commit_beat(7);

    // Unclosed ?2026h + bare clear respects 16-beat watchdog.
    vt.feed(&mut rec, b"\x1b[?2026h\x1b[2J");
    for _ in 0..15 {
        assert!(!vt.on_beat_boundary(&mut rec));
    }
    assert!(vt.on_beat_boundary(&mut rec), "16-beat watchdog must release unclosed ?2026h");
    assert!(!vt.hold_active());
    rec.commit_beat(23);

    // Unclosed ?2026h resolves cleanly at EOF via vt.finish().
    vt.feed(&mut rec, b"\x1b[?2026h\x1b[1;1HEOF_SYNC");
    assert!(vt.sync_held());
    vt.finish(&mut rec);
    assert!(!vt.hold_active());
    rec.commit_beat(24);

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(6).unwrap();
    assert!(dump_view(&mut p).contains("FINAL_SYNC"));
    assert_eq!(p.beat_pictures(6).unwrap().len(), 1, "synced group publishes once");
    p.seek_beat(7).unwrap();
    assert!(dump_view(&mut p).contains("SUBSUMED_OK"));
    p.seek_beat(23).unwrap();
    assert!(!dump_view(&mut p).contains("SUBSUMED_OK"), "watchdog releases genuine blank");
    p.seek_beat(24).unwrap();
    assert!(dump_view(&mut p).contains("EOF_SYNC"), "vt.finish must flush unclosed ?2026h");
}

#[test]
fn partial_el_ech_ed_and_visibly_styled_blanks_preserved() {
    let mut rec = PinotRecorder::new(4, 16, Codec::Stored);
    let mut vt = PinotVt::new(4, 16);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HABCDEFGH\x1b[2;1H12345678\x1b[3;1HQRSTUVWX");
    rec.commit_beat(0);

    // Partial ECH (3X at col 2), EL (0K at row 2 col 4), and partial ED (0J at row 3 col 2).
    vt.feed(&mut rec, b"\x1b[1;3H\x1b[3X\x1b[2;5H\x1b[K\x1b[3;3H\x1b[0J");
    assert!(!vt.clear_held, "partial EL/ECH/ED must not enter clear hold");
    rec.commit_beat(1);

    // Visibly styled blanks after CSI 2 J: UNDERLINE, REVERSE, STRIKE, bg != 0.
    vt.feed(
        &mut rec,
        b"\x1b[2J\x1b[1;1H\x1b[4m \x1b[0;7m \x1b[0;9m \x1b[0;44m \x1b[0m",
    );
    assert!(vt.clear_drawn, "visibly styled blanks must count as visible drawing");
    assert!(vt.on_beat_boundary(&mut rec), "styled blank must release at beat+1");
    rec.commit_beat(2);

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(1).unwrap();
    let v1 = dump_view(&mut p);
    assert!(v1.contains("AB   FGH"), "ECH must erase 3 cells in place: {v1:?}");
    assert!(v1.contains("1234    "), "EL must erase tail of row 2: {v1:?}");
    assert!(v1.contains("QR      "), "partial ED must erase from cursor onward: {v1:?}");

    p.seek_beat(2).unwrap();
    let g = p.spatial_grid();
    assert_ne!(g.get_cell(0, 0)[L_ATTR] & attr::UNDERLINE, 0, "UNDERLINE blank preserved");
    assert_ne!(g.get_cell(0, 1)[L_ATTR] & attr::REVERSE, 0, "REVERSE blank preserved");
    assert_ne!(g.get_cell(0, 2)[L_ATTR] & attr::STRIKE, 0, "STRIKE blank preserved");
    assert_ne!(g.get_cell(0, 3)[L_BG], 0, "bg != 0 blank preserved");
}

#[test]
fn csi_3j_reversible_logical_truncate_vs_csi_2j_preserving_logical_arena() {
    // 1. CSI 2 J preserves LOGICAL_ARENA history.
    let mut rec2 = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt2 = PinotVt::new(6, 24);
    vt2.feed(&mut rec2, b"LOG_0\r\nLOG_1\r\nLOG_2\r\nLOG_3\r\n");
    rec2.commit_beat(0);
    vt2.feed(&mut rec2, b"\x1b[2J\x1b[1;1HAFTER_2J");
    assert!(vt2.on_beat_boundary(&mut rec2));
    rec2.commit_beat(1);

    let mut p2 = PinotPlayer::from_archive(PinotArchive::decode(&rec2.finish().encode().unwrap()).unwrap());
    p2.seek_beat(1).unwrap();
    assert!(dump_view(&mut p2).contains("AFTER_2J"));
    assert_eq!(p2.logical_head, 4, "CSI 2 J must keep all 4 logical lines");
    for id in 0..4 {
        assert!(!p2.get_line(id).unwrap().truncated, "CSI 2 J must not truncate line {id}");
    }

    // 2. CSI 3 J emits reversible LOGICAL_TRUNCATE.
    let mut rec3 = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt3 = PinotVt::new(6, 24);
    vt3.feed(&mut rec3, b"LOG_0\r\nLOG_1\r\nLOG_2\r\nLOG_3\r\n");
    rec3.commit_beat(0);
    vt3.feed(&mut rec3, b"\x1b[3J");
    let b1 = rec3.commit_beat(1).expect("CSI 3 J must commit a beat");
    assert!(
        b1.ops.iter().any(|o| matches!(o, BeatOp::LogicalTruncate { old_count: 4, new_count: 0, .. })),
        "CSI 3 J must emit LogicalTruncate(4 -> 0)"
    );

    let mut p3 = PinotPlayer::from_archive(PinotArchive::decode(&rec3.finish().encode().unwrap()).unwrap());
    p3.seek_beat(1).unwrap();
    for id in 0..4 {
        assert!(p3.get_line(id).unwrap().truncated, "CSI 3 J must mark line {id} truncated at beat 1");
    }
    p3.apply_backward(&b1).unwrap();
    for id in 0..4 {
        assert!(!p3.get_line(id).unwrap().truncated, "reversing CSI 3 J must restore line {id}");
    }
}
