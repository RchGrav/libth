use th::pinot::layers::{CursorState,L_GLYPH};
use th::pinot::archive::PinotArchive;
use th::pinot::block::{BeatOp, BeatRecord};
use th::pinot::logical::LineRecord;
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::search_pinot::dump_view_text;
use th::pinot::vt::PinotVt;
use th::pinot::{Codec, Tick};

#[test]
fn elapsed_ticks_floor_once_even_when_multiplication_would_overflow() {
    for ns in [
        0,
        3_906_249,
        3_906_250,
        62_499_999,
        62_500_000,
        3_600_000_000_000,
        u64::MAX,
    ] {
        let whole = ns / 1_000_000_000;
        let frac = ns % 1_000_000_000;
        assert_eq!(
            Tick::from_elapsed_ns(ns).raw(),
            whole * 256 + frac * 256 / 1_000_000_000
        );
    }
    assert_eq!(
        Tick::from_elapsed_ns(3_600_000_000_000),
        Tick::from_beat(57_600)
    );
}

#[test]
fn idle_hour_has_no_blocks_or_beats_and_seeks_to_predecessor() {
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    vt.feed(&mut rec, b"before\r\n");
    rec.commit_beat(0).unwrap();
    let before = rec.finish().encode().unwrap();
    for beat in 1..=57_600 {
        assert!(rec.commit_beat(beat).is_none());
    }
    assert_eq!(rec.sealed_block_count(), 0);
    assert_eq!(rec.finish().encode().unwrap(), before);
    vt.feed(&mut rec, b"after\r\n");
    rec.commit_beat(57_601).unwrap();
    let bytes = rec.finish().encode().unwrap();
    let a = PinotArchive::decode(&bytes).unwrap();
    assert_eq!(a.total_beats, 57_602);
    assert_eq!(a.index.len(), 2);
    assert_eq!(a.blocks.len(), 2);
    for (blk, index) in a.blocks.iter().zip([0, 240]) {
        assert_eq!(blk.block_index, index);
        assert_eq!(blk.records.len(), 1);
    }
    let mut player = PinotPlayer::from_archive(a);
    assert_eq!(player.next_active_beat(1), Some(57_601));
    player.seek_beat(57_601).unwrap();
    assert_eq!(player.logical_head, 2);
    for beat in [1, 239, 240, 28_800, 57_599, 57_600] {
        assert_eq!(player.prev_active_beat(beat), Some(0));
        player.seek_beat(beat).unwrap();
        assert_eq!(player.pos, Tick::from_beat(beat));
        assert_eq!(player.logical_head, 1);
        assert_eq!(
            dump_view_text(&player.compose_native(), &player.glyphs).trim(),
            "before"
        );
    }
}

#[test]
fn contiguous_appends_fold_only_within_a_timing_group() {
    let append = |s, hard| BeatOp::LogicalAppend(vec![LineRecord::plain(s, hard)]);
    let rec = BeatRecord {
        ops: vec![append("abc", true), append("def", true), append("é", false)],
        ..BeatRecord::default()
    };
    let mut buf = vec![];
    rec.encode_archived(&mut buf);
    let (decoded, used) = BeatRecord::decode(&buf, 0).unwrap();
    assert_eq!(used, buf.len());
    assert_eq!(
        decoded.ops,
        [BeatOp::LogicalAdvance {
            count: 3,
            open_tail_bytes: Some(2)
        }]
    );
}

#[test]
fn tail_then_batch_replays_without_future_suffix_or_extra_undo() {
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    vt.feed(&mut rec, b"first");
    rec.commit_beat(0).unwrap();
    vt.feed(&mut rec, b" suffix\r\nsecond\r\nthird\r\n");
    let live = rec.commit_beat(1).unwrap();
    assert!(live
        .ops
        .iter()
        .any(|op| matches!(op, BeatOp::LogicalAppend(v) if v.len() == 2)));
    let bytes = rec.finish().encode().unwrap();
    let a = PinotArchive::decode(&bytes).unwrap();
    assert_eq!(a.undo.byte_len(), 0);
    let batch = a.blocks[0].records[1].clone();
    assert!(matches!(
        batch.ops.as_slice(),
        [
            BeatOp::LogicalTailAdvance {
                delta_bytes: 7,
                hard_newline: true
            },
            BeatOp::LogicalAdvance {
                count: 2,
                open_tail_bytes: None
            }
        ]
    ));
    assert_eq!(batch.cursor, th::pinot::layers::CursorState::Logical{byte_offset:0, flags:3});
    let mut p = PinotPlayer::from_archive(a);
    p.seek_beat(1).unwrap();
    assert_eq!(
        dump_view_text(&p.compose_native(), &p.glyphs).trim(),
        "first suffix\nsecond\nthird"
    );
    p.apply_backward(&batch).unwrap();
    assert_eq!(
        dump_view_text(&p.compose_native(), &p.glyphs).trim(),
        "first"
    );
    let path = std::env::temp_dir().join(format!("append-{}.pinot", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let out = std::process::Command::new("node").args(["-e", r#"
        const Reader = require('./web/pinot_reader.js')(require('./web/fzstd.js').decompress);
        const p = new Reader(require('fs').readFileSync(process.argv[1]));
        const text = () => Array.from(p.f.s[p.f.active][0], i => p.glyphs[i] || ' ').join('').trim();
        p.seekBeat(1);
        require('assert').equal(text().replace(/ +/g, ' '), 'first suffix second third');
        p.seekBeat(0);
        require('assert').equal(text(), 'first');
    "#]).arg(&path).output();
    std::fs::remove_file(path).unwrap();
    let out = out.unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn scroll_200_lines_section_budget_and_timing() {
    let mut rec = PinotRecorder::new(40, 120, Codec::Stored);
    let mut vt = PinotVt::new(40, 120);
    let mut pty = 0;
    for b in 0..200 {
        let line = format!("[{b:04}] building crate item-{b} ok\r\n");
        pty += line.len();
        vt.feed(&mut rec, line.as_bytes());
        rec.commit_beat(b).unwrap();
    }
    assert_eq!(pty, 6890);
    let bytes = rec.finish().encode().unwrap();
    let a = PinotArchive::decode(&bytes).unwrap();
    let block = &a.blocks[0];
    let mut records = vec![];
    let mut advances = vec![];
    let mut cursors = vec![];
    for r in &block.records {
        r.encode(&mut records);
        assert_eq!(r.cursor,th::pinot::layers::CursorState::default());
        for op in &r.ops {
            match op {
                BeatOp::LogicalAdvance {
                    count: 1,
                    open_tail_bytes: None,
                } => op.encode(&mut advances),
                BeatOp::Cursor(_) => op.encode(&mut cursors),
                _ => panic!("unexpected console op {op:?}"),
            }
        }
    }
    assert_eq!(block.records.len(), 200);
    assert_eq!((advances.len(), cursors.len()), (398, 0));
    assert!(records.len()<=941);
    assert_eq!(records.len(), 689);
    assert_eq!(block.encode().len(), 20 + records.len() + 401 + 60);
    assert_eq!(a.logical.encode().len(), 6915);
    assert_eq!(a.undo.byte_len(), 0);
    assert_eq!(bytes.len(), 22 + 9 + 1170 + 13 + 6915 + 13 + 56);
    let mut p = PinotPlayer::from_archive(a);
    for b in (0..200).rev() {
        p.seek_beat(b).unwrap();
        assert_eq!(p.logical_head, b + 1);
        assert_eq!(
            p.logical_tail_bytes as usize,
            p.get_line(b as usize).unwrap().text.len()
        );
    }
}

#[test]
fn leading_silence_and_deferred_anchor_restore_the_cursor() {
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    assert!(rec.commit_beat(0).is_none());
    vt.feed(&mut rec, b"hello");
    rec.commit_beat(241).unwrap();
    let first = rec.spatial_curr.cursor;
    assert!(rec.commit_beat(256).is_none());
    vt.feed(&mut rec, b" world");
    assert!(rec.commit_beat(257).unwrap().is_differential());
    let bytes = rec.finish().encode().unwrap();
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    p.seek_beat(257).unwrap();
    assert_eq!(p.spatial.cursor, rec.spatial_curr.cursor);
    p.seek_beat(256).unwrap();
    assert_eq!(p.spatial.cursor, first);
    for beat in [0, 240] {
        p.seek_beat(257).unwrap();
        p.seek_beat(beat).unwrap();
        assert_eq!(p.logical_head, 0);
        assert_eq!(p.pos, Tick::from_beat(beat));
    }
}

#[test]
fn compose_clipped_wrapped_tail_logical_cursor() {
    use th::pinot::compose::compose_viewport;
    use th::pinot::glyphs::GlyphTable;
    use th::pinot::layers::SpatialState;
    use th::pinot::logical::LogicalArena;

    let mut arena = LogicalArena::default();
    arena.append(LineRecord::plain("HELLO", true));
    arena.append(LineRecord::plain("TAIL", false));
    let mut sp = SpatialState::new(4, 20);
    sp.h_spatial = 0;
    sp.cursor = CursorState::Logical { byte_offset: 2, flags: 1 };
    let mut glyphs = GlyphTable::new();

    let v = compose_viewport(&arena, 2, 4, &sp, &mut glyphs, 1, 2, 0, 0);
    assert_eq!((v.cursor_row, v.cursor_col, v.cursor_flags), (0, 0, 1));
    assert_eq!(v.screen.get_cell(0, 0)[L_GLYPH], (b'I' - 0x1f) as u32);
    assert_eq!(v.screen.get_cell(1, 0)[L_GLYPH], (b'L' - 0x1f) as u32);

    let v_up = compose_viewport(&arena, 2, 4, &sp, &mut glyphs, 1, 2, 1, 0);
    assert_eq!((v_up.cursor_row, v_up.cursor_col, v_up.cursor_flags), (1, 0, 1));
    assert_eq!(v_up.screen.get_cell(0, 0)[L_GLYPH], (b'A' - 0x1f) as u32);
    assert_eq!(v_up.screen.get_cell(1, 0)[L_GLYPH], (b'I' - 0x1f) as u32);
}

#[test]
fn open_tail_growing_splice_does_not_also_extend() {
    for replacement in ["abé", "abXY"] {
        let mut rec = PinotRecorder::new(4, 80, Codec::Stored);
        let id = rec.logical_append(LineRecord::plain("abc", false));
        rec.commit_beat(0).unwrap();
        rec.logical_patch(id, LineRecord::plain(replacement, false));
        let b1 = rec.commit_beat(1).unwrap();

        let splice_count = b1.ops.iter().filter(|o| matches!(o, BeatOp::LogicalSplice { target_line_id, .. } if *target_line_id == id)).count();
        let extend_count = b1.ops.iter().filter(|o| matches!(o, BeatOp::LogicalExtend { .. })).count();
        assert_eq!(splice_count, 1, "expected single LogicalSplice for {replacement:?}, got ops: {:?}", b1.ops);
        assert_eq!(extend_count, 0, "open-tail LogicalSplice must not also emit LogicalExtend for {replacement:?}");

        let raw = rec.finish().encode().unwrap();
        let arch = PinotArchive::decode(&raw).unwrap();
        let mut pl = PinotPlayer::from_archive(arch);
        pl.seek_beat(1).unwrap();
        assert_eq!(pl.get_line(id as usize).unwrap().text, replacement);
        assert_eq!(pl.logical_tail_bytes, replacement.len() as u32);
        pl.seek_beat(0).unwrap();
        assert_eq!(pl.get_line(id as usize).unwrap().text, "abc");
        assert_eq!(pl.logical_tail_bytes, 3);
    }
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
    assert!(dump_view_text(&p2.compose_native(), &p2.glyphs).contains("AFTER_2J"));
    assert_eq!(p2.logical_head, 4, "CSI 2 J must keep all 4 logical lines");
    // All four lines were visible on the six-row terminal. The clear
    // removes them from playback without losing the original text.
    for id in 0..4 {
        let line=p2.get_line(id).unwrap();
        assert!(line.truncated);
        assert_eq!(line.text,format!("LOG_{id}"));
    }
    p2.seek_beat(0).unwrap();
    for id in 0..4 {
        assert!(!p2.get_line(id).unwrap().truncated, "rewinding ED2 must restore visible line {id}");
    }
    assert!(dump_view_text(&p2.compose_native(), &p2.glyphs).contains("LOG_3"));

    // 2. CSI 3 J is a non-destructive no-op on LOGICAL_ARENA; subsequent output appends.
    let mut rec3 = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt3 = PinotVt::new(6, 24);
    vt3.feed(&mut rec3, b"LOG_0\r\nLOG_1\r\nLOG_2\r\nLOG_3\r\n");
    rec3.commit_beat(0);
    vt3.feed(&mut rec3, b"\x1b[3J");
    assert!(rec3.commit_beat(1).is_none(), "bare CSI 3 J must emit 0 B");
    vt3.feed(&mut rec3, b"LOG_4\r\n");
    rec3.commit_beat(2).unwrap();

    let mut p3 = PinotPlayer::from_archive(PinotArchive::decode(&rec3.finish().encode().unwrap()).unwrap());
    p3.seek_beat(2).unwrap();
    for id in 0..5 {
        let line = p3.get_line(id).unwrap();
        assert!(!line.truncated, "CSI 3 J must preserve line {id}");
        assert_eq!(line.text, format!("LOG_{id}"));
    }
}
