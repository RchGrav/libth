//! Section 1–7 conformance tests for the Pinot core engine.

use th::pinot::archive::PinotArchive;
use th::pinot::color::{decode_color, encode_indexed, encode_rgb, DecodedColor};
use th::pinot::glyphs::{GLYPH_FIRST_NON_ASCII, GLYPH_SENIOR_END};
use th::pinot::layers::{FrameState, L_BG, L_FG, L_GLYPH, L_LINK, L_UL_COLOR};
use th::pinot::mouse::{build_corridor_path, KnotReason, MouseButton, MouseEvent, MouseKind, MouseSample};
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::rle::{apply_plane_xor, encode_frame_xor, encode_plane_xor};
use th::pinot::scrollback::{compose_scrolled_view, detect_cup_shift};
use th::pinot::vt::PinotVt;
use th::pinot::{Codec, ExecRegime, RecordMode, ScrollKind, Speed, Tick};

#[test]
fn power_of_two_clock_and_speed_regimes() {
    let t = Tick::new(42, 17);
    assert_eq!(t.beat(), 42);
    assert_eq!(t.sub(), 17);
    assert_eq!(Speed::from_shift(-7).unwrap().regime(), ExecRegime::SlowSubBeat);
    assert_eq!(Speed::from_shift(-1).unwrap().regime(), ExecRegime::SlowSubBeat);
    assert_eq!(Speed::from_shift(0).unwrap().regime(), ExecRegime::SequentialBeat);
    assert_eq!(Speed::from_shift(2).unwrap().regime(), ExecRegime::SequentialBeat);
    assert_eq!(Speed::from_shift(3).unwrap().regime(), ExecRegime::CoalescedDelta);
    assert_eq!(Speed::from_shift(6).unwrap().regime(), ExecRegime::CoalescedDelta);
    assert_eq!(Speed::from_shift(7).unwrap().regime(), ExecRegime::BitmapJump);
    assert_eq!(Speed::from_shift(10).unwrap().regime(), ExecRegime::BitmapJump);
    assert!(Speed::from_shift(10).unwrap().skip_subbeats());
    assert!(!Speed::from_shift(2).unwrap().skip_subbeats());
    assert_eq!(Speed::from_shift(-7).unwrap().beat_duration_ns(), 8_000_000_000);
    assert_eq!(Speed::from_shift(0).unwrap().beat_duration_ns(), 62_500_000);
}

#[test]
fn color_folding_and_lazy_truecolor_planes() {
    // Index 255 folds to 254 -> encoded value 255 (1 byte plane).
    assert_eq!(encode_indexed(254), 255);
    assert_eq!(encode_indexed(255), 255);
    assert_eq!(encode_rgb(0xee, 0xee, 0xee), 255);
    assert_eq!(encode_rgb(0x00, 0x00, 0x00), 1);
    assert_eq!(encode_rgb(0xff, 0x00, 0x00), 10);
    // Off-palette RGB escalates lazily to 256 + rgb.
    let off = encode_rgb(0x12, 0x34, 0x56);
    assert_eq!(off, 256 + 0x123456);
    assert_eq!(decode_color(off), DecodedColor::Rgb(0x12, 0x34, 0x56));

    let mut f = FrameState::new(4, 10);
    assert_eq!(f.screens[0].layers[L_BG].allocated_bytes(), 0);
    assert_eq!(f.screens[0].layers[L_UL_COLOR].allocated_bytes(), 0);
    assert_eq!(f.screens[0].layers[L_LINK].allocated_bytes(), 0);
    f.screens[0].set_cell(0, 0, [1, 255, 0, 0, 0, 0]);
    assert_eq!(f.screens[0].layers[L_FG].plane_count(), 1);
    f.screens[0].set_cell(0, 1, [1, off, 0, 0, 0, 0]);
    assert_eq!(f.screens[0].layers[L_FG].plane_count(), 3);
    f.screens[0].set_cell(0, 1, [1, 0, 0, 0, 0, 0]);
    f.reclaim_upper_planes();
    assert_eq!(f.screens[0].layers[L_FG].plane_count(), 1);
}

#[test]
fn forward_jump_200_fake_damages_is_exact_2_bytes_and_sparse_typing_is_4_bytes() {
    // 200 zeros followed by 1 byte encodes the skip as exact [0x7F, 0x48]!
    let mut plane = vec![0u8; 201];
    plane[200] = b'X';
    let mut enc = Vec::new();
    encode_plane_xor(&plane, &mut enc);
    assert_eq!(enc, vec![0x7f, 0x48, 0x80, b'X']);
    let mut dst = vec![0u8; 201];
    apply_plane_xor(&mut dst, &enc).unwrap();
    assert_eq!(dst, plane);

    // 1 ASCII char at col 50 of row 0 = 4 bytes raw (mask + 0x31 + 0x80 + char).
    let prev = FrameState::new(10, 80);
    let mut curr = prev.clone();
    let gid = (b'A' - 0x1f) as u32;
    curr.screens[0].set_cell(0, 50, [gid, 0, 0, 0, 0, 0]);
    let delta = encode_frame_xor(&prev, &curr, None);
    assert_eq!(delta.len(), 4);
    assert_eq!(delta, vec![0x01, 0x31, 0x80, gid as u8]);

    // 200 fake damages via \r\x1b[K + rewrite + 1 changed char at col 200 = 5 bytes raw.
    let mut rec = PinotRecorder::new(5, 220, Codec::Stored);
    let mut vt = PinotVt::new(5, 220);
    let base = "a".repeat(200);
    vt.feed(&mut rec, base.as_bytes());
    rec.commit_beat(0).unwrap();
    let burst = format!("\r\x1b[K{base}Z");
    vt.feed(&mut rec, burst.as_bytes());
    let beat1 = rec.commit_beat(1).unwrap();
    assert_eq!(beat1.payload.len(), 5);
    assert_eq!(&beat1.payload[..3], &[0x01, 0x7f, 0x48]);
}

#[test]
fn cursor_blink_and_idle_beats_emit_zero_bytes() {
    let mut rec = PinotRecorder::new(4, 20, Codec::Stored);
    let mut vt = PinotVt::new(4, 20);
    vt.feed(&mut rec, b"hello");
    assert!(rec.commit_beat(0).is_some());
    // Toggle cursor visibility only (DECTCEM ?25l / ?25h).
    vt.feed(&mut rec, b"\x1b[?25l");
    assert!(rec.commit_beat(1).is_none());
    vt.feed(&mut rec, b"\x1b[?25h");
    assert!(rec.commit_beat(2).is_none());
}

#[test]
fn stateless_forward_backward_xor_symmetry_and_hybrid_composer_unshift() {
    let mut rec = PinotRecorder::new(8, 20, Codec::Stored);
    let mut vt = PinotVt::new(8, 20);
    // Explicit DECSTBM 1..6 -> footer_rows = 2 (rows 6, 7 pinned).
    vt.feed(&mut rec, b"\x1b[1;6r");
    for i in 0..6 {
        vt.feed(&mut rec, format!("\x1b[{};1Hline-{i}", i + 1).as_bytes());
    }
    vt.feed(&mut rec, b"\x1b[7;1H> prompt");
    vt.feed(&mut rec, b"\x1b[8;1Hstatus: ok");
    let b0 = rec.commit_beat(0).unwrap();
    let snap0 = rec.b_prev.clone();
    assert_eq!(rec.mode, RecordMode::HybridComposer);
    assert_eq!(rec.footer_rows, 2);

    // Scroll upper transcript up by 1 while keeping footer intact.
    vt.feed(&mut rec, b"\x1b[6;1H\nline-6");
    let b1 = rec.commit_beat(1).unwrap();
    let snap1 = rec.b_prev.clone();
    assert!(!b1.scrolls.is_empty());
    assert_eq!(b1.scrolls[0].kind, ScrollKind::PrimaryHistory);

    let archive = rec.finish();
    let mut player = PinotPlayer::new(archive, rec.scrollback.clone());
    player.apply_forward(&b0).unwrap();
    assert_eq!(player.frame.screens[0], snap0.screens[0]);
    player.apply_forward(&b1).unwrap();
    assert_eq!(player.frame.screens[0], snap1.screens[0]);
    // Exact backward Unshift with ZERO Vec<Note> undo stack!
    player.apply_backward(&b1).unwrap();
    assert_eq!(player.frame.screens[0], snap0.screens[0]);

    // Footer slides out cleanly as scroll_up increases (visible_footer = max(0, 2 - u)).
    let scrolled1 = compose_scrolled_view(&snap1.screens[0], &rec.scrollback, 2, 1);
    assert_eq!(scrolled1.get_cell(7, 0)[L_GLYPH], (b'>' - 0x1f) as u32);
    let scrolled2 = compose_scrolled_view(&snap1.screens[0], &rec.scrollback, 2, 2);
    assert_ne!(scrolled2.get_cell(7, 0)[L_GLYPH], (b'>' - 0x1f) as u32);
}

#[test]
fn cup_row_hash_detects_hybrid_composer_without_decstbm() {
    let mut prev = FrameState::new(8, 20);
    let mut curr = FrameState::new(8, 20);
    let put = |f: &mut FrameState, r: u16, s: &str| {
        for (c, b) in s.bytes().enumerate() {
            f.screens[0].set_cell(r, c as u16, [(b - 0x1f) as u32, 0, 0, 0, 0, 0]);
        }
    };
    for r in 0..6 {
        put(&mut prev, r, &format!("msg-{r}"));
    }
    put(&mut prev, 6, "> input");
    put(&mut prev, 7, "hud");
    // Shifted up by 2 rows with bottom 2 pinned.
    for r in 0..4 {
        put(&mut curr, r, &format!("msg-{}", r + 2));
    }
    put(&mut curr, 4, "msg-6");
    put(&mut curr, 5, "msg-7");
    put(&mut curr, 6, "> input");
    put(&mut curr, 7, "hud");
    assert_eq!(detect_cup_shift(&prev.screens[0], &curr.screens[0]), Some((2, 2)));
}

#[test]
fn glyph_eviction_shifts_below_128_and_reclaims_upper_plane() {
    let mut rec = PinotRecorder::new(4, 200, Codec::Stored);
    // Intern > 160 distinct non-ASCII glyphs to force Plane 1 allocation.
    for i in 0..180u32 {
        let ch = char::from_u32(0x4e00 + i).unwrap();
        let mut buf = [0u8; 4];
        let id = rec.glyphs.intern(ch.encode_utf8(&mut buf));
        rec.b_curr.screens[0].set_cell(0, i as u16, [id, 0, 0, 0, 0, 0]);
    }
    assert!(rec.glyphs.next_id() >= 256);
    assert!(rec.b_curr.screens[0].layers[L_GLYPH].plane_count() >= 2);
    rec.commit_beat(0).unwrap();

    // Clear all glyphs except 3 hot ones and force a Full Keyframe compaction.
    rec.b_curr.screens[0].clear();
    for (col, ch) in ['─', '│', '●'].iter().enumerate() {
        let mut buf = [0u8; 4];
        let id = rec.glyphs.intern(ch.encode_utf8(&mut buf));
        rec.b_curr.screens[0].set_cell(0, col as u16, [id, 0, 0, 0, 0, 0]);
    }
    rec.resize(5, 200);
    rec.b_curr.screens[0].clear();
    for (col, ch) in ['─', '│', '●'].iter().enumerate() {
        let mut buf = [0u8; 4];
        let id = rec.glyphs.intern(ch.encode_utf8(&mut buf));
        rec.b_curr.screens[0].set_cell(0, col as u16, [id, 0, 0, 0, 0, 0]);
    }
    rec.commit_beat(1).unwrap();
    assert!(rec.glyphs.next_id() < GLYPH_SENIOR_END);
    assert!(rec.glyphs.next_id() >= GLYPH_FIRST_NON_ASCII);
    assert_eq!(rec.b_curr.screens[0].layers[L_GLYPH].plane_count(), 1);
}

#[test]
fn radix_16_seek_bounds_and_archive_round_trip_with_zstd() {
    let mut rec = PinotRecorder::new(6, 40, Codec::Zstd);
    let mut vt = PinotVt::new(6, 40);
    let mut expected = Vec::new();
    for b in 0..=48u64 {
        vt.feed(&mut rec, format!("\x1b[1;1Hbeat-{b:03}").as_bytes());
        let _ = rec.commit_beat(b);
        expected.push(rec.b_prev.clone());
    }
    let archive = rec.finish();
    let encoded = archive.encode().unwrap();
    let decoded = PinotArchive::decode(&encoded).unwrap();
    assert_eq!(decoded.blocks.len(), 1);

    let mut player = PinotPlayer::new(decoded, rec.scrollback.clone());
    for target in [0usize, 5, 11, 16, 23, 31, 32, 47] {
        player.seek_beat(target as u64).unwrap();
        assert_eq!(player.frame.screens[0], expected[target].screens[0], "beat {target}");
        // 2-tier radix-16 bound: 1 K + 1 A + <= 8 beat XORs = <= 10 ops!
        assert!(player.last_seek_ops <= 10, "seek ops {} at beat {}", player.last_seek_ops, target);
    }
}

#[test]
fn corridor_bezier_zero_knots_on_staircase_and_v_corner_on_click() {
    // Shallow diagonal staircase: dx >= 0, dy >= 0 -> ZERO interior knots!
    let stair = [
        MouseSample { beat: 0, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 13, row: 5, ..Default::default() } },
        MouseSample { beat: 1, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 16, row: 5, ..Default::default() } },
        MouseSample { beat: 2, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 19, row: 6, ..Default::default() } },
        MouseSample { beat: 3, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 22, row: 6, ..Default::default() } },
    ];
    let segs = build_corridor_path(&stair, 4);
    assert!(segs.iter().all(|s| s.start_reason != KnotReason::AxisInversion));
    assert_eq!(segs.len(), 1);

    // Discrete click breaks tangent continuity for crisp V corner.
    let v_click = [
        MouseSample { beat: 0, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 2, row: 2, ..Default::default() } },
        MouseSample { beat: 1, event: MouseEvent { kind: MouseKind::Press, button: MouseButton::Left, col: 10, row: 2, ..Default::default() } },
        MouseSample { beat: 2, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 10, row: 10, ..Default::default() } },
    ];
    let psegs = build_corridor_path(&v_click, 4);
    assert_eq!(psegs.len(), 2);
    assert_eq!(psegs[1].start_reason, KnotReason::DiscreteAction);
}

#[test]
fn scrollback_persists_through_disk_archive_round_trip() {
    let mut rec = PinotRecorder::new(6, 30, Codec::Zstd);
    let mut vt = PinotVt::new(6, 30);
    for i in 0..10 {
        vt.feed(&mut rec, format!("row-{i:02}\r\n").as_bytes());
        rec.commit_beat(i);
    }
    let before = rec.b_prev.clone();
    let expected_hist = rec.scrollback.scoped_primary_len();
    assert!(expected_hist >= 4);

    let encoded = rec.finish().encode().unwrap();
    let decoded = PinotArchive::decode(&encoded).unwrap();
    assert_eq!(decoded.scrollback.scoped_primary_len(), expected_hist);

    let mut player = PinotPlayer::from_archive(decoded);
    player.seek_beat(9).unwrap();
    assert_eq!(player.frame.screens[0], before.screens[0]);
    // Step backward across a scrolled beat purely from persisted PNSB scrollback!
    let rec9 = player.archive.blocks[0].get_beat(9).unwrap().clone();
    player.apply_backward(&rec9).unwrap();
}

#[test]
fn multi_scroll_15_lines_in_one_beat_is_bit_exact_and_keeps_all_history() {
    let mut rec = PinotRecorder::new(6, 30, Codec::Stored);
    let mut vt = PinotVt::new(6, 30);
    vt.feed(&mut rec, b"init-0\r\ninit-1\r\ninit-2\r\ninit-3\r\ninit-4\r\ninit-5");
    let b0 = rec.commit_beat(0).unwrap();
    let snap0 = rec.b_prev.clone();

    // 15 lines in a single beat (burst K >= H).
    let mut burst = String::new();
    for i in 0..15 {
        burst.push_str(&format!("\r\nburst-{i:02}"));
    }
    vt.feed(&mut rec, burst.as_bytes());
    let b1 = rec.commit_beat(1).unwrap();
    let snap1 = rec.b_prev.clone();
    assert_eq!(rec.scrollback.scoped_primary_len(), 15);

    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut pl = PinotPlayer::from_archive(arch);
    pl.apply_forward(&b0).unwrap();
    assert_eq!(pl.frame.screens[0], snap0.screens[0]);
    pl.apply_forward(&b1).unwrap();
    assert_eq!(pl.frame.screens[0], snap1.screens[0]);
    pl.apply_backward(&b1).unwrap();
    assert_eq!(pl.frame.screens[0], snap0.screens[0]);
}

#[test]
fn seek_across_20_blocks_uses_pnix_bitmaps_in_at_most_2_blocks() {
    let mut rec = PinotRecorder::new(6, 30, Codec::Stored);
    let mut vt = PinotVt::new(6, 30);
    let mut target_snap = None;
    for b in 0..4800u64 {
        if b % 16 == 0 || b == 4501 || b == 4502 {
            vt.feed(&mut rec, format!("\x1b[1;1Hb-{b:04}").as_bytes());
            let _ = rec.commit_beat(b);
            if b == 4501 {
                target_snap = Some(rec.b_prev.clone());
            }
        }
    }
    let bytes = rec.finish().encode().unwrap();
    let arch = PinotArchive::decode(&bytes).unwrap();
    assert!(arch.blocks.len() >= 20);
    let mut pl = PinotPlayer::from_archive(arch);
    pl.seek_beat(4501).unwrap();
    assert_eq!(pl.frame.screens[0], target_snap.unwrap().screens[0]);
    assert!(pl.last_seek_blocks <= 2, "touched {} blocks", pl.last_seek_blocks);
    assert!(pl.last_seek_ops <= 10, "took {} ops", pl.last_seek_ops);
}

#[test]
fn live_non_ascii_above_32_does_not_force_perpetual_keyframes() {
    let mut rec = PinotRecorder::new(4, 60, Codec::Stored);
    // Keep 40 non-ASCII glyphs permanently live on screen (next_id = 136 >= 128).
    for i in 0..40u32 {
        let ch = char::from_u32(0x2500 + i).unwrap();
        let mut buf = [0u8; 4];
        let id = rec.glyphs.intern(ch.encode_utf8(&mut buf));
        rec.b_curr.screens[0].set_cell(0, i as u16, [id, 0, 0, 0, 0, 0]);
    }
    assert!(rec.glyphs.next_id() >= GLYPH_SENIOR_END);
    assert!(!rec.glyphs.has_evictable_above_senior(&rec.b_curr.screens));
    rec.commit_beat(0).unwrap();

    // Small change at beat 16 and beat 32 must stay Tier-1 Anchors, NOT Full Keyframes!
    rec.b_curr.screens[0].set_cell(1, 0, [(b'Z' - 0x1f) as u32, 0, 0, 0, 0, 0]);
    let b16 = rec.commit_beat(16).unwrap();
    assert!(b16.is_anchor() && !b16.is_keyframe());
    rec.b_curr.screens[0].set_cell(1, 1, [(b'Y' - 0x1f) as u32, 0, 0, 0, 0, 0]);
    let b32 = rec.commit_beat(32).unwrap();
    assert!(b32.is_anchor() && !b32.is_keyframe());
}
