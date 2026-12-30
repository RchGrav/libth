//! Resizing an alternate-screen TUI need not produce another byte of PTY output.
use th::pinot::{
    archive::PinotArchive, layers::CursorState, player::PinotPlayer, recorder::PinotRecorder,
    search_pinot::dump_screen_text, vt::PinotVt, Codec,
};

#[test]
fn alt_resize_without_repaint_preserves_picture_cursor_and_reverse_playback() {
    let mut vt = PinotVt::new(28, 100);
    let mut rec = PinotRecorder::new(28, 100, Codec::Stored);
    vt.feed(
        &mut rec,
        "\x1b[?1049h\x1b[1;1H\x1b[1;35m雪\x1b[0m\x1b[12;12HREC_FINISH".as_bytes(),
    );
    rec.commit_beat(0).unwrap();
    let initial = rec.spatial_curr.clone();
    assert!(matches!(
        initial.cursor,
        CursorState::Spatial {
            row: 11,
            col: 21,
            ..
        }
    ));

    for (beat, rows, cols) in [(1, 29, 100), (2, 29, 120), (3, 12, 32)] {
        vt.on_resize(&mut rec, rows, cols);
        assert_eq!(vt.active_screen(), &rec.spatial_curr.grid);
        rec.commit_beat(beat).unwrap();
    }
    assert!(rec.commit_beat(4).is_none());
    let archive = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    for (beat, rows, cols) in [(3, 12, 32), (1, 29, 100), (2, 29, 120), (0, 28, 100)] {
        p.seek_beat(beat).unwrap();
        let s = &p.spatial.grid;
        assert_eq!((s.rows, s.cols), (rows, cols));
        assert_eq!(p.spatial.cursor, initial.cursor);
        let text = dump_screen_text(s, &p.glyphs);
        assert!(
            text.starts_with('雪') && text.contains("REC_FINISH"),
            "{text:?}"
        );
        for r in 0..rows {
            for c in 0..cols {
                assert_eq!(s.get_cell(r, c), initial.grid.get_cell(r, c), "{r},{c}");
            }
        }
    }
}

#[test]
fn alt_shrink_keeps_used_rows_clips_columns_and_honors_a_real_clear() {
    let mut vt = PinotVt::new(6, 12);
    let mut rec = PinotRecorder::new(6, 12, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[3;1Hthird\x1b[5;1Hfifth row");
    rec.commit_beat(0).unwrap();
    vt.on_resize(&mut rec, 3, 5);
    rec.commit_beat(1).unwrap();
    assert_eq!(vt.visible_text(&rec), "third\n\nfifth\n");
    assert!(matches!(
        rec.spatial_curr.cursor,
        CursorState::Spatial { row: 2, col: 4, .. }
    ));
    vt.feed(&mut rec, b"\x1b[H!");
    rec.commit_beat(2).unwrap();
    assert_eq!(
        dump_screen_text(&rec.spatial_curr.grid, &rec.glyphs),
        "!hird\n\nfifth\n"
    );
    vt.feed(&mut rec, b"\x1b[2J");
    vt.on_resize(&mut rec, 4, 8);
    rec.commit_beat(3).unwrap();
    assert!(rec
        .spatial_curr
        .grid
        .data
        .iter()
        .all(|cell| *cell == [0; 6]));
}

#[test]
fn alt_resize_retires_a_promoted_spinner_at_its_last_literal_frame() {
    let mut vt = PinotVt::new(6, 24);
    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h");
    vt.feed(&mut rec, &b"|\x08/\x08-\x08\\\x08".repeat(84));
    rec.commit_beat(0).unwrap();
    assert!(rec.has_active_spinners());
    vt.feed(&mut rec, b"|");
    vt.on_resize(&mut rec, 7, 24);
    rec.commit_beat(1).unwrap();
    assert!(!rec.has_active_spinners());
    assert_eq!(
        rec.glyphs
            .raw_entry(rec.spatial_curr.grid.get_cell(0, 0)[0]),
        "|"
    );
    assert!(rec.commit_beat(2).is_none());
}

#[test]
fn alt_clipped_wide_glyph_no_longer_claims_an_offscreen_trailing_cell() {
    use th::pinot::{color::attr, layers::L_ATTR};
    let mut vt = PinotVt::new(3, 6);
    let mut rec = PinotRecorder::new(3, 6, Codec::Stored);
    vt.feed(&mut rec, "\x1b[?1049hABCD雪".as_bytes());
    rec.commit_beat(0).unwrap();
    vt.on_resize(&mut rec, 3, 5);
    assert_eq!(vt.visible_text(&rec), "ABCD雪\n\n\n");
    assert_eq!(
        rec.spatial_curr.grid.get_cell(0, 4)[L_ATTR] & attr::WIDE_LEAD,
        0
    );
}
