use th::pinot::{block::BeatOp, layers::CursorState, recorder::PinotRecorder, vt::PinotVt, Codec};

#[test]
fn spatial_write_advances_even_if_the_cell_is_identical() {
    let mut vt = PinotVt::new(60, 180);
    let mut rec = PinotRecorder::new(60, 180, Codec::Stored);
    vt.feed(&mut rec, "\x1b[?1049h\x1b[59;171H───A\x1b[H".as_bytes());
    rec.commit_beat(0).unwrap();
    vt.feed(&mut rec, "\x1b[59;171H───A\x1b[H".as_bytes());
    assert_eq!(rec.changed_cells, None);
    assert!(rec.commit_beat(1).is_none());
    vt.feed(&mut rec, "\x1b[59;171H───".as_bytes());
    assert_eq!(rec.changed_cells, None);
    assert!(matches!(rec.spatial_curr.cursor, CursorState::Spatial { row: 58, col: 173, .. }));
    let cursor = rec.commit_beat(2).unwrap();
    assert!(matches!(cursor.ops.as_slice(), [BeatOp::Cursor(_)]));
    vt.feed(&mut rec, b"B");
    assert_eq!(rec.changed_cells, Some((10613, 10614)));
    let delta = rec.commit_beat(3).unwrap();
    let BeatOp::SpatialXor(bytes) = &delta.ops[0] else { panic!("expected XOR") };
    // Glyph mask, one long jump (10613 - 128), one literal, XOR of glyph IDs.
    assert_eq!(bytes, &[1, 0x7f, 0xf5, 0x51, 0x80, 1]);
}

#[test]
fn erase_changes_cells_without_moving_the_cursor() {
    let mut vt = PinotVt::new(4, 80);
    let mut rec = PinotRecorder::new(4, 80, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[2;6Habc\x1b[2;6H");
    rec.commit_beat(0).unwrap();
    let cursor = rec.spatial_curr.cursor;
    vt.feed(&mut rec, b"\x1b[K");
    assert_eq!(rec.spatial_curr.cursor, cursor);
    assert_eq!(rec.changed_cells, Some((85, 88)));
    assert!(matches!(rec.commit_beat(1).unwrap().ops.as_slice(), [BeatOp::SpatialXor(_)]));
}

#[test]
fn absolute_cursor_moves_restore_the_previous_position_on_reverse() {
    use th::pinot::player::PinotPlayer;
    let mut vt = PinotVt::new(6, 80);
    let mut rec = PinotRecorder::new(6, 80, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[2;6Habc");
    rec.commit_beat(0).unwrap();
    let mut positions = vec![rec.spatial_curr.cursor];
    let mut moves = Vec::new();
    for n in 1..=17 {
        vt.feed(&mut rec, format!("\x1b[4;{n}HX").as_bytes());
        positions.push(rec.spatial_curr.cursor);
        moves.push(rec.commit_beat(n).unwrap());
    }
    let mut player = PinotPlayer::from_archive(rec.finish());
    player.seek_beat(0).unwrap();
    for beat in &moves[..3] { player.apply_forward(beat).unwrap(); }
    for i in (0..3).rev() {
        player.apply_backward(&moves[i]).unwrap();
        assert_eq!(player.spatial.cursor, positions[i]);
    }
    for i in [17, 15, 12, 3, 1, 0] {
        player.seek_beat(i).unwrap();
        assert_eq!(player.spatial.cursor, positions[i as usize]);
    }
}
