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
    assert!(cursor.ops.is_empty());
    assert_eq!(cursor.cursor, CursorState::Spatial {row:58,col:173,flags:3});
    vt.feed(&mut rec, b"B");
    assert_eq!(rec.changed_cells, Some((10613, 10614)));
    let delta = rec.commit_beat(3).unwrap();
    let BeatOp::SpatialXor(bytes) = &delta.ops[0] else { panic!("expected XOR") };
    // Extended skip to cell 10613, ASCII A XOR B, then frame end.
    assert_eq!(bytes, &[0xf1, 0x75, 0x29, 3, 0xff]);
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

#[test]
fn elapsed_origin_survives_pauses_and_direction_changes() {
    use th::pinot::{clock::PlaybackClock, Speed, Tick};
    let mut clock = PlaybackClock::new(Tick(0), 0);
    let slow = Speed::from_shift(-7);
    clock.set_rate(0, slow, false);
    for ns in 1..128 { assert_eq!(clock.position(ns * 976562), Tick(0)); }
    clock.set_rate(62_500_000, None, false);
    assert_eq!(clock.ordinal(999_000_000, 1536), 192);
    clock.set_rate(1_000_000_000, slow, false);
    assert_eq!(clock.position(1_437_500_000), Tick(1));
    clock.set_rate(1_437_500_000, Some(Speed::ONE), true);
    clock.set_rate(1_437_600_000, Some(Speed::from_shift(1).unwrap()), false);
    assert_eq!(clock.position(1_437_650_000), Tick(1));
}

#[test]
fn archive_steps_match_independent_seeks_through_anchors() {
    use th::pinot::{archive::PinotArchive, player::PinotPlayer, Tick};
    let mut vt = PinotVt::new(8, 80);
    let mut rec = PinotRecorder::new(8, 80, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h");
    for n in 0..80 {
        vt.feed(&mut rec, format!("\x1b[3;{}H{}", n % 50 + 1, n % 10).as_bytes());
        rec.commit_beat(n);
    }
    let bytes = rec.finish().encode().unwrap();
    let mut a = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    let mut b = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    for n in (0..80).rev().chain(1..80) {
        a.step_to(Tick::from_beat(n)).unwrap();
        b.seek_beat(n).unwrap();
        assert!(b.last_seek_ops <= 32, "beat {n} took {} operations", b.last_seek_ops);
        assert_eq!(a.spatial.cursor, b.spatial.cursor, "cursor at {n}");
        assert_eq!(a.spatial.grid, b.spatial.grid, "grid at {n}");
    }
}

#[test]
fn hyper_scrub_handles_an_unfinished_interval_and_a_sparse_gap() {
    use th::pinot::{archive::PinotArchive, player::PinotPlayer, Speed, Tick};
    let mut vt = PinotVt::new(8, 80);
    let mut rec = PinotRecorder::new(8, 80, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h");
    let mut pictures = Vec::new();
    for n in 0..16 {
        vt.feed(&mut rec, format!("\x1b[3;{}HX", n + 1).as_bytes());
        rec.commit_beat(n).unwrap();
        pictures.push((rec.spatial_curr.cursor, rec.spatial_curr.grid.clone()));
    }
    for end in [15, 112] {
        if end == 112 {
            vt.feed(&mut rec, b"\x1b[3;30HY");
            rec.commit_beat(end).unwrap();
        }
        let bytes = rec.finish().encode().unwrap();
        let archive = PinotArchive::decode(&bytes).unwrap();
        assert!(archive.blocks[0].records.iter().all(|r|r.is_differential() ^ r.is_keyframe()));
        let mut player = PinotPlayer::from_archive(archive);
        player.speed = Speed::from_shift(10).unwrap();
        for n in (0..end).rev().chain([15]) {
            player.step_to(Tick::from_beat(n)).unwrap();
            let (cursor, grid) = &pictures[n.min(15) as usize];
            assert_eq!(&player.spatial.cursor, cursor);
            assert_eq!(&player.spatial.grid, grid);
            assert!(player.last_seek_ops <= 10, "at {n}: {}", player.last_seek_ops);
        }
    }
}
