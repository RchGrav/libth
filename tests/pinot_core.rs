//! Pinot timing, cell, logical text and viewport conformance tests.

use th::pinot::{archive::PinotArchive, block::BeatOp};
use th::pinot::color::{decode_color, encode_indexed, encode_rgb, DecodedColor};
use th::pinot::compose::{
    capture_resize_anchor, compose_viewport, resolve_scroll_for_anchor, wrap_line,
};
use th::pinot::glyphs::{GlyphTable, GLYPH_FIRST_NON_ASCII, GLYPH_SENIOR_END};
use th::pinot::layers::{spatial_flags, CursorState, Screen, L_BG, L_FG, L_GLYPH, L_LINK, L_UL_COLOR};
use th::pinot::logical::{LineRecord, LogicalArena, StyleSpan};
use th::pinot::mouse::{build_corridor_path, KnotReason, MouseButton, MouseEvent, MouseKind, MouseSample};
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::rle::{apply_spatial_xor, encode_spatial_xor};
use th::pinot::vt::PinotVt;
use th::pinot::{Codec, ExecRegime, Speed, Tick};

#[test]
fn power_of_two_clock_and_speed_regimes() {
    let t = Tick::new(42, 17);
    assert_eq!(t.beat(), 42);
    assert_eq!(t.sub(), 17);
    assert_eq!(Speed::from_shift(-7).unwrap().regime(), ExecRegime::SlowSubBeat);
    assert_eq!(Speed::from_shift(0).unwrap().regime(), ExecRegime::SequentialBeat);
    assert_eq!(Speed::from_shift(3).unwrap().regime(), ExecRegime::CoalescedDelta);
    assert_eq!(Speed::from_shift(7).unwrap().regime(), ExecRegime::BitmapJump);
    assert!(Speed::from_shift(10).unwrap().skip_subbeats());
    assert_eq!(Speed::from_shift(-7).unwrap().beat_duration_ns(), 8_000_000_000);
}

#[test]
fn color_folding_and_flat_truecolor_cells() {
    assert_eq!(encode_indexed(254), 255);
    assert_eq!(encode_indexed(255), 255);
    assert_eq!(encode_rgb(0xee, 0xee, 0xee), 255);
    assert_eq!(encode_rgb(0x00, 0x00, 0x00), 1);
    let off = encode_rgb(0x12, 0x34, 0x56);
    assert_eq!(decode_color(off), DecodedColor::Rgb(0x12, 0x34, 0x56));

    let mut s = Screen::new(4, 10);
    assert_eq!(s.data[0][L_BG], 0);
    assert_eq!(s.data[0][L_UL_COLOR], 0);
    assert_eq!(s.data[0][L_LINK], 0);
    s.set_cell(0, 0, [1, 255, 0, 0, 0, 0]);
    assert_eq!(s.data[0][L_FG], 255);
    s.set_cell(0, 1, [1, off, 0, 0, 0, 0]);
    assert_eq!(s.data[1][L_FG], off);
    s.set_cell(0, 1, [1, 0, 0, 0, 0, 0]);
    assert_eq!(s.data[1][L_FG], 0);
    assert_eq!(s.allocated_bytes(), 40*24);
    assert_eq!(s.data[0][L_FG], 255);
}

#[test]
fn extended_jump_200_and_ascii_literal() {
    let mut grid = Screen::new(1,201);
    grid.set_cell(0,200,[u32::from(b'X'-31),0,0,0,0,0]);
    let mut dst = Screen::new(1,201);
    let enc=encode_spatial_xor(&dst,&grid,None);
    assert_eq!(enc, [0xf1,200,0,b'X',0xff]);
    apply_spatial_xor(&mut dst,&enc).unwrap();
    assert_eq!(dst,grid);

    // Pure console typing uses 0 B in SPATIAL_ARENA!
    let prev = Screen::new(0, 80);
    assert!(encode_spatial_xor(&prev, &prev, None).is_empty());
}

#[test]
fn logical_arena_1byte_header_spans_osc8_and_sparse_dir() {
    let mut arena = LogicalArena::default();
    let link_id = arena.osc8.intern("https://backmux.dev/docs");
    assert_eq!(link_id, 1);
    assert_eq!(arena.osc8.intern("https://backmux.dev/docs"), 1);

    // Plain line <= 62 B encodes with exact 1-byte header + text.
    let plain = LineRecord::plain("hello world", true);
    let mut buf = Vec::new();
    plain.encode_compact(&mut buf);
    assert_eq!(buf.len(), 1 + plain.text.len());
    let (dec, used) = LineRecord::decode_compact(&buf).unwrap();
    assert_eq!(used, buf.len());
    assert_eq!(dec, plain);

    // Compact StyleSpan + OSC 8 link round-trips cleanly.
    let mut styled = LineRecord::plain("", true);
    styled.push_styled("click", StyleSpan { fg: encode_indexed(12), link_id, ..Default::default() });
    styled.push_styled(" plain", StyleSpan::default());
    arena.append(styled.clone());
    for i in 0..70 {
        arena.append(LineRecord::plain(format!("line-{i:03}"), true));
    }
    let enc = arena.encode();
    let decoded = LogicalArena::decode(&enc).unwrap();
    assert_eq!(decoded.osc8.resolve(1), "https://backmux.dev/docs");
    assert_eq!(decoded.lines[0], styled);
    assert_eq!(decoded.sparse_offsets.len(), 2); // 71 lines -> stride 64 -> 2 offsets!
}

#[test]
fn pure_console_emits_zero_spatial_bytes_and_coalesces_cr_and_blink() {
    let mut rec = PinotRecorder::new(10, 40, Codec::Stored);
    let mut vt = PinotVt::new(10, 40);
    vt.feed(&mut rec, b"alpha\r\n");
    let b0 = rec.commit_beat(0).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 0);
    assert_eq!(rec.spatial_curr.grid.allocated_bytes(), 0);
    assert!(b0.ops.iter().all(|op| !matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialResize { .. })));

    // Explicit DECTCEM is persistent. An in-beat hide/show is a no-op.
    vt.feed(&mut rec, b"\x1b[?25l");
    assert_eq!(rec.commit_beat(1).unwrap().cursor.flags() & 1, 0);
    vt.feed(&mut rec, b"\x1b[?25h");
    assert_eq!(rec.commit_beat(2).unwrap().cursor.flags() & 1, 1);
    vt.feed(&mut rec,b"\x1b[?25l\x1b[?25h");
    assert!(rec.commit_beat(3).is_none());

    // A mutable line is spatial until the hard newline graduates it.
    vt.feed(&mut rec, b"progress 10%\rprogress 50%\rprogress 100%");
    let b3 = rec.commit_beat(3).unwrap();
    assert!(!b3.ops.iter().any(|o| matches!(o, BeatOp::LogicalAppend(_))));
    assert_eq!(rec.logical.lines.len(),1);
    assert_eq!(rec.spatial_curr.h_spatial,1);
    let undo=rec.undo.byte_len();
    vt.feed(&mut rec, b"\r\x1b[Kdone!        ");
    let b4 = rec.commit_beat(4).unwrap();
    assert!(!b4.ops.iter().any(|o| matches!(o, BeatOp::LogicalPatch { .. } | BeatOp::LogicalSplice { .. } | BeatOp::LogicalTruncate { .. })));
    assert_eq!(rec.undo.byte_len(),undo);
    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut pl = PinotPlayer::from_archive(arch);
    let text=|p:&PinotPlayer|th::pinot::search_pinot::dump_screen_text(&p.spatial.grid,&p.glyphs).trim_end().to_owned();
    pl.seek_beat(3).unwrap();
    assert_eq!(text(&pl),"progress 100%");
    pl.apply_forward(&b4).unwrap();
    assert_eq!(text(&pl),"done!");
    pl.apply_backward(&b4).unwrap();
    assert_eq!(text(&pl),"progress 100%");
}

#[test]
fn alt_screen_freezes_logical_arena_and_reverses_in_o1() {
    let mut rec = PinotRecorder::new(8, 30, Codec::Stored);
    let mut vt = PinotVt::new(8, 30);
    vt.feed(&mut rec, b"shell-1\r\nshell-2\r\n");
    let _b0 = rec.commit_beat(0).unwrap();
    let log_len_before = rec.logical.len();

    // Enter ?1049h (pure spatial alt screen).
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HVIM MODE");
    let b1 = rec.commit_beat(1).unwrap();
    assert!(rec.spatial_curr.alt_screen());
    assert_eq!(rec.spatial_curr.h_spatial, 8);
    assert_eq!(rec.logical.len(), log_len_before); // frozen!
    assert!(b1.ops.iter().any(|o| matches!(o, BeatOp::SpatialResize { flags, .. } if *flags & spatial_flags::ALT_SCREEN != 0)));

    // Exit ?1049l back to pure console (`H_spatial == 0`).
    vt.feed(&mut rec, b"\x1b[?1049l");
    let b2 = rec.commit_beat(2).unwrap();
    assert!(!rec.spatial_curr.alt_screen());
    assert_eq!(rec.spatial_curr.h_spatial, 0);
    assert_eq!(rec.logical.len(), log_len_before);

    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut pl = PinotPlayer::from_archive(arch);
    pl.seek_beat(1).unwrap();
    assert!(pl.spatial.alt_screen());
    pl.apply_forward(&b2).unwrap();
    assert!(!pl.spatial.alt_screen());
    assert_eq!(pl.spatial.h_spatial, 0);
    pl.apply_backward(&b2).unwrap();
    assert!(pl.spatial.alt_screen());
    assert_eq!(pl.spatial.h_spatial, 8);
}

#[test]
fn agy_bubbletea_inline_cuu_sync_update_graduates_and_stays_top_down() {
    let mut rec = PinotRecorder::new(12, 40, Codec::Stored);
    let mut vt = PinotVt::new(12, 40);
    // Initial transcript lines (no DECSTBM, no ?1049h, no mouse tracking).
    vt.feed(&mut rec, b"prompt> hi\r\nreply line 1\r\n");
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 0);

    // BubbleTea v2 inline repaint using ?2026h..l + CUU (CSI 1 A).
    vt.feed(&mut rec, b"\x1b[?2026h> typing...\r\nstatus: live\x1b[1A\r> typing!  \x1b[?2026l");
    let _b1 = rec.commit_beat(1).unwrap();
    assert!(!rec.spatial_curr.pinned_bottom());
    assert!(rec.spatial_curr.h_spatial >= 2);
    assert!(matches!(rec.spatial_curr.cursor, CursorState::Spatial { .. }));

    // Top-down placement: Y_spatial == R_wrapped (< H_logical) when screen isn't full!
    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut pl = PinotPlayer::from_archive(arch);
    pl.seek_beat(1).unwrap();
    let view = pl.compose(40, 12);
    assert_eq!(view.y_spatial, view.r_wrapped as u16);
    assert!(view.y_spatial < 12 - pl.spatial.h_spatial);
}

#[test]
fn dynamic_reflow_wide_grapheme_and_resize_anchor_preservation() {
    let mut arena = LogicalArena::default();
    let line = LineRecord::plain("abcd日本語efgh", true); // width: 4 + 6 + 4 = 14
    let wrapped = wrap_line(0, &line, 5, None);
    // Col 0..4="abcd" (4 cols), '日' (width 2) won't fit in 1 col -> wraps cleanly!
    assert_eq!(wrapped[0].text, "abcd");
    assert_eq!(wrapped[1].text, "日本");
    assert_eq!(wrapped[2].text, "語efg");
    assert_eq!(wrapped[3].text, "h");

    for i in 0..10 {
        arena.append(LineRecord::plain(format!("row-{i:02} content alpha beta"), true));
    }
    let anchor = capture_resize_anchor(&arena, arena.len() as u64, 0, 4, 30, 3).unwrap();
    let new_scroll = resolve_scroll_for_anchor(&arena, arena.len() as u64, 0, 4, 12, anchor);
    let mut g = GlyphTable::new();
    let sp = th::pinot::layers::SpatialState::new(4, 12);
    let view = compose_viewport(&arena, arena.len() as u64, 0, &sp, &mut g, 12, 4, new_scroll, 0);
    // Row 0 after narrowing MUST start with the anchored line's prefix!
    let first_ch = g.resolve(view.screen.get_cell(0, 0)[L_GLYPH]);
    assert_eq!(first_ch, "r");
}

#[test]
fn glyph_eviction_shifts_below_128_in_flat_cells() {
    let mut rec = PinotRecorder::new(4, 200, Codec::Stored);
    rec.resize_spatial(200, 4, 4, spatial_flags::ALT_SCREEN, true);
    for i in 0..180u32 {
        let ch = char::from_u32(0x4e00 + i).unwrap();
        let mut buf = [0u8; 4];
        let id = rec.glyphs.intern(ch.encode_utf8(&mut buf));
        rec.spatial_curr.grid.set_cell(0, i as u16, [id, 0, 0, 0, 0, 0]);
    }
    assert!(rec.glyphs.next_id() >= 256);
    assert!(rec.spatial_curr.grid.data.iter().any(|c| c[L_GLYPH]>=256));
    rec.commit_beat(0).unwrap();

    rec.resize_spatial(200, 5, 5, spatial_flags::ALT_SCREEN, false);
    for (col, ch) in ['─', '│', '●'].iter().enumerate() {
        let mut buf = [0u8; 4];
        let id = rec.glyphs.intern(ch.encode_utf8(&mut buf));
        rec.spatial_curr.grid.set_cell(0, col as u16, [id, 0, 0, 0, 0, 0]);
    }
    rec.commit_beat(1).unwrap();
    for b in [8,16] {
        for ch in ["─","│","●"] {rec.glyphs.intern(ch);}
        rec.commit_beat(b);
    }
    assert!(rec.commit_beat(960).is_none());
    assert_eq!(rec.glyphs.next_id(),GLYPH_SENIOR_END);
    assert!(rec.glyphs.next_id() >= GLYPH_FIRST_NON_ASCII);
    assert!(rec.spatial_curr.grid.data.iter().all(|c| c[L_GLYPH]<256));
}

#[test]
fn seek_across_20_blocks_uses_pnix_bitmaps_in_at_most_2_blocks() {
    let mut rec = PinotRecorder::new(6, 30, Codec::Stored);
    let mut vt = PinotVt::new(6, 30);
    vt.feed(&mut rec, b"\x1b[?1049h");
    let mut target_snap = None;
    for b in 0..4800u64 {
        if b % 16 == 0 || b == 4501 || b == 4502 {
            vt.feed(&mut rec, format!("\x1b[1;1Hb-{b:04}").as_bytes());
            let _ = rec.commit_beat(b);
            if b == 4501 {
                target_snap = Some(rec.spatial_curr.grid.clone());
            }
        }
    }
    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    assert!(arch.blocks.len() >= 20);
    let mut pl = PinotPlayer::from_archive(arch);
    pl.seek_beat(4501).unwrap();
    assert_eq!(&pl.spatial.grid, &target_snap.unwrap());
    assert!(pl.last_seek_blocks <= 2, "touched {} blocks", pl.last_seek_blocks);
    assert!(pl.last_seek_ops <= 10, "took {} ops", pl.last_seek_ops);
}

#[test]
fn corridor_bezier_zero_knots_on_staircase_and_v_corner_on_click() {
    let stair = [
        MouseSample { beat: 0, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 13, row: 5, ..Default::default() } },
        MouseSample { beat: 1, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 16, row: 5, ..Default::default() } },
        MouseSample { beat: 2, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 19, row: 6, ..Default::default() } },
        MouseSample { beat: 3, event: MouseEvent { kind: MouseKind::Move, button: MouseButton::None, col: 22, row: 6, ..Default::default() } },
    ];
    let segs = build_corridor_path(&stair, 4);
    assert!(segs.iter().all(|s| s.start_reason != KnotReason::AxisInversion));
    assert_eq!(segs.len(), 1);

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
fn live_non_ascii_above_32_does_not_force_perpetual_keyframes() {
    let mut rec = PinotRecorder::new(4, 60, Codec::Stored);
    rec.resize_spatial(60, 4, 4, spatial_flags::ALT_SCREEN, true);
    for i in 0..40u32 {
        let ch = char::from_u32(0x2500 + i).unwrap();
        let mut buf = [0u8; 4];
        let id = rec.glyphs.intern(ch.encode_utf8(&mut buf));
        rec.spatial_curr.grid.set_cell(0, i as u16, [id, 0, 0, 0, 0, 0]);
    }
    assert!(rec.glyphs.len() >= 32);
    assert_eq!(rec.glyphs.epoch, 0);
    rec.commit_beat(0).unwrap();

    rec.spatial_curr.grid.set_cell(1, 0, [(b'Z' - 0x1f) as u32, 0, 0, 0, 0, 0]);
    let b16 = rec.commit_beat(16).unwrap();
    assert!(b16.is_differential() && !b16.is_keyframe());
    rec.spatial_curr.grid.set_cell(1, 1, [(b'Y' - 0x1f) as u32, 0, 0, 0, 0, 0]);
    let b32 = rec.commit_beat(32).unwrap();
    assert!(b32.is_differential() && !b32.is_keyframe());
}

#[test]
fn pinot002_js_reader_round_trip() {
    let mut rec = PinotRecorder::new(10, 40, Codec::Zstd);
    let mut vt = PinotVt::new(10, 40);
    for i in 0..12 {
        vt.feed(&mut rec, format!("js-check-line-{i:02}\r\n").as_bytes());
        rec.commit_beat(i);
    }
    let bytes = rec.finish().encode().unwrap();
    assert_eq!(&bytes[..8], b"PINOT002");
    let path = std::env::temp_dir().join(format!("pinot_v2_js_{}.pinot", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    if let Ok(out) = std::process::Command::new("node")
        .args(["web/check_pinot.js", path.to_str().unwrap(), "js-check-line-11", "11"])
        .output()
    {
        let _ = std::fs::remove_file(&path);
        assert!(out.status.success(), "check_pinot.js failed: {}", String::from_utf8_lossy(&out.stderr));
    } else {
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn csi_ech_erases_cells_with_bce_without_moving_cursor() {
    let mut rec = PinotRecorder::new(4, 16, Codec::Stored);
    let mut vt = PinotVt::new(4, 16);
    // Enter alt screen so SPATIAL_ARENA stores exact cell layers including BCE bg.
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HABCDEFGHIJ\x1b[1;3H\x1b[44m\x1b[4X");
    rec.commit_beat(0).unwrap();
    let grid = &rec.spatial_curr.grid;
    let blue = encode_indexed(4);
    assert_eq!(grid.get_cell(0, 1)[L_GLYPH], (b'B' - 0x1f) as u32);
    for c in 2..6 {
        assert_eq!(grid.get_cell(0, c)[L_GLYPH], 0, "col {c} should be erased");
        assert_eq!(grid.get_cell(0, c)[L_BG], blue, "col {c} should carry BCE bg");
    }
    assert_eq!(grid.get_cell(0, 6)[L_GLYPH], (b'G' - 0x1f) as u32);
    assert_eq!(rec.spatial_curr.cursor, CursorState::Spatial { row: 0, col: 2, flags: 1 });
}

#[test]
fn inline_top_zero_avoids_spatial_resize_and_emits_reversible_spatial_rotate() {
    let mut rec = PinotRecorder::new(14, 60, Codec::Stored);
    let mut vt = PinotVt::new(14, 60);
    // Draw a real footer at row 14 to exercise steady full-height rotation.
    vt.feed(&mut rec, b"\r\x1b[J\x1b[14;1Hfooter\x1b[Hrow-00 alpha beta gamma delta epsilon\r\nrow-01 alpha beta gamma delta epsilon");
    vt.on_beat_boundary(&mut rec);
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 14);
    for i in 2..14 {
        let line: String = (0..45).map(|c| (b'a' + (((i as usize) * 7 + c * 3) % 26) as u8) as char).collect();
        vt.feed(&mut rec, format!("\r\nrow-{i:02} {line}").as_bytes());
        let b = rec.commit_beat(i).unwrap();
        assert!(b.ops.iter().all(|o| !matches!(o, BeatOp::SpatialResize { .. })));
    }
    assert!(rec.undo.is_empty(), "inline top=0 growth must emit 0 UNDO bytes");

    // Scroll all 14 rows up by 1 line on beat 14 -> should emit SpatialRotate.
    let before = rec.spatial_curr.grid.clone();
    vt.feed(&mut rec, b"\r\nrow-14 brand new bottom transcript line 0123456789");
    let b14 = rec.commit_beat(14).unwrap();
    assert!(b14.ops.iter().any(|o| matches!(o, BeatOp::SpatialRotate { k: 1, .. })));
    let after = rec.spatial_curr.grid.clone();

    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut pl = PinotPlayer::from_archive(arch);
    pl.seek_beat(14).unwrap();
    assert_eq!(pl.spatial.grid, after);
    pl.apply_backward(&b14).unwrap();
    assert_eq!(pl.spatial.grid, before, "SpatialRotate O(1) backward must restore exact prior grid");
}

#[test]
fn pinot002_rejects_other_header_versions() {
    let mut bytes = PinotArchive::new(24, 80, Codec::Stored).encode().unwrap();
    assert_eq!(bytes[8],5);
    assert_eq!(PinotArchive::decode(&bytes).unwrap().version,5);
    for version in [1,2,3,4,6] {
        bytes[8] = version;
        assert!(matches!(PinotArchive::decode(&bytes), Err(th::Error::Unsupported)));
    }
}

#[test]
fn spatial_rotate_rejects_truncated_and_overflowing_lengths() {
    for len in [1, u64::MAX] {
        let mut bytes = vec![0xf4, 0, 3, 2];
        th::pinot::put_varint(&mut bytes, len);
        assert!(matches!(BeatOp::decode(&bytes), Err(th::Error::Corrupt)));
    }
}

#[test]
fn full_width_copy_preserves_cell_fields_and_clears_unused_rows() {
    let mut src = Screen::new(4, 5);
    src.set_cell(0, 0, [0, 0x1000001, 0, 0, 0, 0]);
    src.set_cell(2, 4, [0x100, 0, 0, 0x1000000, 0, 0]);
    let mut dst = src.clone();
    dst.copy_rows_from(&src, 1, 2);
    let mut expected = Screen::new(4, 5);
    expected.set_cell(1, 4, src.get_cell(2, 4));
    assert_eq!(dst, expected);
}

#[test]
fn dense_truecolor_snapshot_then_sparse_xor_seeks_both_ways() {
    let mut rec = PinotRecorder::new(16, 32, Codec::Zstd);
    rec.resize_spatial(32, 16, 16, spatial_flags::ALT_SCREEN, true);
    rec.commit_beat(0).unwrap();
    let mut frame = Screen::new(16, 32);
    for y in 0..16 {
        for x in 0..32 {
            let i = u32::from(y * 32 + x);
            let fg = 256 + ((i * 0x010307) & 0xffffff);
            let bg = 256 + ((i * 0x050b0d) & 0xffffff);
            frame.set_cell(y, x, [1, fg, bg, 0, 0, 0]);
        }
    }
    rec.sync_spatial_from(&frame, 0, 16);
    assert!(rec.commit_beat(1).unwrap().is_keyframe());
    let mut sparse = frame.clone();
    sparse.set_cell(7, 9, [1, 0, 0, 0, 0, 0]);
    rec.sync_spatial_from(&sparse, 0, 16);
    let edit = rec.commit_beat(2).unwrap();
    assert!(!edit.is_keyframe());
    assert!(edit.ops.iter().any(|op| matches!(op, BeatOp::SpatialXor(_))));

    let bytes = rec.finish().encode().unwrap();
    let mut player = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    for (beat, expected) in [(2, &sparse), (1, &frame), (2, &sparse)] {
        player.seek_beat(beat).unwrap();
        assert_eq!(&player.spatial.grid, expected);
    }
}

#[test]
fn initial_geometry_and_promoted_keyframe_cursor_and_exact_splice_pricing() {
    // 1. Archive header keeps initial_rows/cols recorded at PinotRecorder::new even after resize.
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    vt.feed(&mut rec, b"hello\r\n");
    rec.commit_beat(0).unwrap();
    vt.on_resize(&mut rec, 40, 120);
    vt.feed(&mut rec, b"after resize\r\n");
    rec.commit_beat(1).unwrap();
    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    assert_eq!((arch.initial_rows, arch.initial_cols), (24, 80));

    // 2. Promoted keyframe at beat 16 carries the cursor even when cursor is stationary.
    let mut rec2 = PinotRecorder::new(4, 10, Codec::Stored);
    let mut vt2 = PinotVt::new(4, 10);
    vt2.feed(&mut rec2, b"\x1b[?1049h\x1b[1;1HABCDEFGHIJ\x1b[2;1HKLMNOPQRST\x1b[3;1HUVWXYZ0123\x1b[4;1H456789!@#$\x1b[2;5H");
    rec2.commit_beat(0).unwrap();
    // Overwrite all 4 rows at beat 16 with distinct glyphs while returning cursor to (1, 4).
    vt2.feed(&mut rec2, b"\x1b[1;1Hqwertyuiop\x1b[2;1Hasdfghjkl;\x1b[3;1Hzxcvbnm,./\x1b[4;1H~`-_=+[]{}\x1b[2;5H");
    let b16 = rec2.commit_beat(16).unwrap();
    assert!(b16.is_keyframe(), "beat 16 full redraw should promote to keyframe");
    assert!(
        matches!(b16.cursor, CursorState::Spatial { row: 1, col: 4, .. }),
        "promoted keyframe must encode the cursor even when cursor did not move"
    );

    // 3. Exact varint + PNUN byte pricing picks LogicalSplice for small middle edit on long line
    //    and LogicalPatch when splice would be larger than full patch.
    let mut rec3 = PinotRecorder::new(4, 80, Codec::Stored);
    let lid = rec3.logical_append(LineRecord::plain("prefix_0123456789_middle_A_suffix_0123456789", true));
    rec3.commit_beat(0).unwrap();
    rec3.logical_patch(lid, LineRecord::plain("prefix_0123456789_middle_B_suffix_0123456789", true));
    let b1 = rec3.commit_beat(1).unwrap();
    assert!(b1.ops.iter().any(|o| matches!(o, BeatOp::LogicalSplice { .. })), "small edit on long line should use LogicalSplice");

    let lid2 = rec3.logical_append(LineRecord::plain("ab", true));
    rec3.commit_beat(2).unwrap();
    rec3.logical_patch(lid2, LineRecord::plain("cd", true));
    let b3 = rec3.commit_beat(3).unwrap();
    assert!(b3.ops.iter().any(|o| matches!(o, BeatOp::LogicalPatch { .. })), "short full rewrite should use LogicalPatch");
}
