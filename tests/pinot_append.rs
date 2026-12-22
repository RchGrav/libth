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
        976_562,
        976_563,
        62_499_999,
        62_500_000,
        3_600_000_000_000,
        u64::MAX,
    ] {
        let whole = ns / 1_000_000_000;
        let frac = ns % 1_000_000_000;
        assert_eq!(
            Tick::from_elapsed_ns(ns).raw(),
            whole * 1024 + frac * 1024 / 1_000_000_000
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
    assert_eq!(batch.cursor_delta, 5);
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
    assert_eq!((advances.len(), cursors.len()), (398, 3));
    assert_eq!(records.len(), 941);
    assert_eq!(block.encode().len(), 20 + records.len() + 401 + 60);
    assert_eq!(a.logical.encode().len(), 6715);
    assert_eq!(a.undo.byte_len(), 0);
    assert_eq!(bytes.len(), 22 + 9 + 1422 + 13 + 6715 + 13 + 56);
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
    assert!(rec.commit_beat(257).unwrap().is_anchor());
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
