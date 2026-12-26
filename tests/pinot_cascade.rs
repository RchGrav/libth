//! Integration tests for the Pinot v2.0 two-buffer RLE cascade, direct
//! differential anchors, promoted keyframe cursor retention, and splice pricing.

use th::pinot::{
    archive::PinotArchive,
    block::BeatOp,
    layers::CursorState,
    logical::LineRecord,
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    Codec,
};

#[cfg(unix)]
fn zstd_decode_for_test(src: &[u8]) -> Vec<u8> {
    let clen = zstd_safe::get_frame_content_size(src).unwrap().unwrap() as usize;
    let mut out = Vec::with_capacity(clen);
    zstd_safe::DCtx::create().decompress(&mut out, src).unwrap();
    out
}

#[test]
fn a_growing_direct_literal_run_is_independently_addressable() {
    use std::{fs, path::PathBuf};
    use th::pinot::chunks::{read_chunks, ChunkWriter};

    let dir = std::env::temp_dir().join(format!(
        "pinot-cascade-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let guard = Guard(dir);

    let mut writer = ChunkWriter::new(&guard.0, 42).unwrap();
    let mut r = PinotRecorder::new(12, 120, Codec::Stored);
    let mut vt = PinotVt::new(12, 120);
    vt.feed(&mut r, b"\x1b[?1049h");
    for _ in 0..15 {
        vt.feed(
            &mut r,
            b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ",
        );
    }
    vt.feed(&mut r, b"\x1b[12;1H");
    let full = r.commit_beat(0).unwrap();
    writer.append(&r, &full).unwrap();
    let letters = b"AaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRrSsTtUuVvWwXxYyZz";
    for (i, c) in letters.iter().enumerate() {
        vt.feed(&mut r, std::slice::from_ref(c));
        let f = r.commit_beat(240 + i as u64).unwrap();
        assert!(!f.is_keyframe());
        writer.append(&r, &f).unwrap();
    }
    writer.seal().unwrap();
    drop(writer);
    let mut files: Vec<PathBuf> = fs::read_dir(&guard.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let raw = fs::read(&files[0]).unwrap();
    let decoded_body;
    let mut src = if (raw[7] & (1 << 1)) != 0 {
        let end = raw.len();
        let bmlen = u16::from_le_bytes([raw[end - 6], raw[end - 5]]) as usize;
        let foot = end - 7 - bmlen;
        decoded_body = zstd_decode_for_test(&raw[48..foot]);
        &decoded_body[..]
    } else {
        &raw[48..]
    };
    let mut index = 0;
    let mut steps = 0usize;
    let mut anchors = 0usize;
    while !src.is_empty() && src[0] != 0 {
        let (n, size) = th::pinot::get_varint(src).unwrap();
        let mut frame = &src[size..size + n as usize];
        src = &src[size + n as usize..];
        for _ in 0..3 {
            frame = &frame[th::pinot::get_varint(frame).unwrap().1..];
        }
        assert_ne!(frame[0], 0);
        let (decoded, read) = th::pinot::block::BeatRecord::decode(frame, 0).unwrap();
        if index == 0 {
            assert!(decoded.is_keyframe());
        } else if (decoded.flags & th::pinot::block::flags::LIVE_STEP) != 0 {
            steps += 1;
        } else {
            anchors += 1;
        }
        assert_eq!(read, frame.len());
        index += 1;
    }
    assert_eq!(index, letters.len() + 1);
    assert!(steps > 0 && anchors > 0, "steps={steps} anchors={anchors}");
    let mut p = PinotPlayer::from_archive(read_chunks(&guard.0).unwrap());
    for i in (0..letters.len()).rev() {
        p.seek_beat(240 + i as u64).unwrap();
        assert!(p.last_seek_ops <= 24, "seek {i} took {} ops", p.last_seek_ops);
        for (x, c) in letters.iter().enumerate() {
            let id = p.spatial.grid.get_cell(11, x as u16)[0];
            assert_eq!(id, if x <= i { u32::from(*c - 31) } else { 0 });
        }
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
    vt2.feed(
        &mut rec2,
        b"\x1b[?1049h\x1b[1;1HABCDEFGHIJ\x1b[2;1HKLMNOPQRST\x1b[3;1HUVWXYZ0123\x1b[4;1H456789!@#$\x1b[2;5H",
    );
    rec2.commit_beat(0).unwrap();
    vt2.feed(
        &mut rec2,
        b"\x1b[1;1Hqwertyuiop\x1b[2;1Hasdfghjkl;\x1b[3;1Hzxcvbnm,./\x1b[4;1H~`-_=+[]{}\x1b[2;5H",
    );
    let b16 = rec2.commit_beat(16).unwrap();
    assert!(b16.is_keyframe(), "beat 16 full redraw should promote to keyframe");
    assert!(
        matches!(b16.cursor, CursorState::Spatial { row: 1, col: 4, .. }),
        "promoted keyframe must encode the cursor even when cursor did not move"
    );

    // 3. Exact varint + PNUN byte pricing picks LogicalSplice for small middle edit on long line
    //    and LogicalPatch when splice would be larger than full patch.
    let mut rec3 = PinotRecorder::new(4, 80, Codec::Stored);
    let lid = rec3.logical_append(LineRecord::plain(
        "prefix_0123456789_middle_A_suffix_0123456789",
        true,
    ));
    rec3.commit_beat(0).unwrap();
    rec3.logical_patch(
        lid,
        LineRecord::plain("prefix_0123456789_middle_B_suffix_0123456789", true),
    );
    let b1 = rec3.commit_beat(1).unwrap();
    assert!(
        b1.ops.iter().any(|o| matches!(o, BeatOp::LogicalSplice { .. })),
        "small edit on long line should use LogicalSplice"
    );

    let lid2 = rec3.logical_append(LineRecord::plain("ab", true));
    rec3.commit_beat(2).unwrap();
    rec3.logical_patch(lid2, LineRecord::plain("cd", true));
    let b3 = rec3.commit_beat(3).unwrap();
    assert!(
        b3.ops.iter().any(|o| matches!(o, BeatOp::LogicalPatch { .. })),
        "short full rewrite should use LogicalPatch"
    );
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
#[test]
fn catchup_frames_replay_full_history_with_inline_glyphs_and_newcomers() {
    use th::pinot::holder::HolderCore;
    use th::pinot::search_pinot::dump_screen_text;
    use th::pinot::wire::{TimedFrameKind, WireFrame};

    let mut holder = HolderCore::new(6, 40, Codec::Stored, ());
    holder.on_pty_output("line one\r\nline two\r\n\x1b[?1049h┌──┐".as_bytes());
    holder.try_commit_beat_at(0).unwrap();
    holder.on_pty_output("\x1b[2;1H⚡".as_bytes());
    holder.try_commit_beat_at(160 * th::pinot::BEAT_NS).unwrap();

    let frames = holder.catchup_frames();
    assert!(frames.len() >= 4, "expected Welcome + historical TimedFrames + LiveResync");
    assert!(matches!(frames.first(), Some(WireFrame::Welcome(_))));
    assert!(matches!(
        frames.last(),
        Some(WireFrame::TimedFrame { kind: TimedFrameKind::LiveResync, .. })
    ));

    let mut player = PinotPlayer::from_archive(PinotArchive::new(6, 40, Codec::Stored));
    let mut live_beats = 0usize;
    for wf in &frames {
        if let WireFrame::TimedFrame { kind: TimedFrameKind::Live, abs_tick, frame_bytes, .. } = wf {
            let bib = (((*abs_tick) >> 6) % 240) as u16;
            let (rec, _) = th::pinot::block::BeatRecord::decode(frame_bytes, bib).unwrap();
            player.apply_forward(&rec).unwrap();
            live_beats += 1;
        }
    }
    assert_eq!(live_beats, 2);
    let txt = dump_screen_text(&player.spatial.grid, &player.glyphs);
    assert!(txt.contains("┌──┐") && txt.contains("⚡"), "catchup replay screen: {txt:?}");
    assert_eq!(player.get_line(0).unwrap().text, "line one");
    assert_eq!(player.get_line(1).unwrap().text, "line two");
}
