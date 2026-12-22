#![cfg(unix)]
use std::{fs, path::PathBuf};
use th::pinot::{
    chunks::{read_chunks, repair_chunks, split_after, ChunkWriter},
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    Codec,
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pinot-chunks-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn files(&self) -> Vec<PathBuf> {
        let mut names = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_none())
            .collect::<Vec<_>>();
        names.sort();
        names
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn early_shards_keep_their_original_window_and_the_last_half_minute_has_grace() {
    for base in [0, 3840, 38400] {
        assert!(!split_after(base + 3359, 256 * 1024 - 1));
        assert!(split_after(base + 3359, 256 * 1024));
        assert!(!split_after(base + 3360, 256 * 1024));
        assert!(!split_after(base + 3838, 288 * 1024));
        assert!(split_after(base + 3838, 288 * 1024 + 1));
    }
}

#[test]
fn a_live_tail_can_be_read_without_sealing_and_repaired_without_changing_time() {
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 123).unwrap();
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    assert!(dir.files().is_empty());
    for (beat, data) in [
        (57600, "first\r\n"),
        (57601, "second"),
        (57602, "\rSECOND"),
        (57603, "\r\nthird"),
    ] {
        vt.feed(&mut rec, data.as_bytes());
        let frame = rec.commit_beat(beat).unwrap();
        writer.append(&rec, &frame).unwrap();
    }
    assert!(repair_chunks(&dir.0).is_err());
    drop(writer);
    let path = dir.files().pop().unwrap();
    let data = fs::read(&path).unwrap();
    assert_eq!(read_chunks(&dir.0).unwrap().total_beats, 57604);
    assert_eq!(fs::read(&path).unwrap(), data);
    fs::write(&path, &data[..data.len() - 1]).unwrap();
    repair_chunks(&dir.0).unwrap();
    let a = read_chunks(&dir.0).unwrap();
    assert_eq!(a.total_beats, 57603);
    let mut p = PinotPlayer::from_archive(a);
    p.seek_beat(57601).unwrap();
    assert_eq!(p.get_line(1).unwrap().text, "second");
    p.seek_beat(57602).unwrap();
    assert_eq!(p.get_line(1).unwrap().text, "second");
    assert_eq!(th::pinot::search_pinot::dump_view_text(&p.compose_native(), &p.glyphs).trim(), "first\nSECOND");
}

#[test]
fn missing_chunk_writes_sidecars_without_changing_either_neighbor() {
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 456).unwrap();
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    vt.feed(&mut rec, b"\x1b[?1049h");
    for i in 0..10 {
        vt.feed(
            &mut rec,
            format!("\x1b[{};1Habcdefghijklmnopqrstuvwxyz0123456789", i + 1).as_bytes(),
        );
    }
    vt.feed(&mut rec, b"\x1b[20;1H");
    for (i, beat) in [0, 3820, 3840, 7680, 7681, 11520].into_iter().enumerate() {
        vt.feed(&mut rec, &[b'A' + i as u8]);
        let f = rec.commit_beat(beat).unwrap();
        assert_eq!(f.is_keyframe(), i == 0);
        writer.append(&rec, &f).unwrap();
    }
    writer.seal().unwrap();
    drop(writer);
    let files = dir.files();
    assert_eq!(files.len(), 4);
    assert_eq!(files[0].file_name().unwrap(), "0_0");
    assert_eq!(
        files[2].file_name().unwrap().to_str().unwrap(),
        format!("2_{:x}", 7680u64 * 62_500_000)
    );
    let missing = fs::read(&files[1]).unwrap();
    let before=files.iter().map(|p|fs::read(p).unwrap()).collect::<Vec<_>>();
    fs::remove_file(&files[1]).unwrap();
    repair_chunks(&dir.0).unwrap();
    for i in [0,2,3] {assert_eq!(fs::read(&files[i]).unwrap(),before[i]);}
    for (i,ext) in [(0,"ekey"),(2,"skey")] {assert!(files[i].with_extension(ext).is_file());}
    let a = read_chunks(&dir.0).unwrap();
    assert_eq!(
        a.blocks
            .iter()
            .flat_map(|b| &b.records)
            .filter(|f| f.is_keyframe())
            .count(),
        3
    );
    let mut p = PinotPlayer::from_archive(a);
    for (beat, n) in [(7000, 2), (7680, 4), (7681, 5), (11520, 6)] {
        p.seek_beat(beat).unwrap();
        for col in 0..6 {
            let g = p.glyphs.resolve(p.spatial.grid.get_cell(19, col)[0]);
            assert_eq!(
                g.as_bytes().first().copied(),
                (col < n).then_some(b'A' + col as u8),
                "beat {beat}, col {col}"
            );
        }
    }
    fs::write(&files[1], missing).unwrap();
    let mut p = PinotPlayer::from_archive(read_chunks(&dir.0).unwrap());
    p.seek_beat(3840).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(19, 2)[0]), "C");
    assert_eq!(dir.files(), files);
}

#[test]
fn native_playback_reads_the_same_spatial_cursor_and_rewinds_the_prompt() {
    use std::ffi::CString;
    use th::ffi_rec::*;
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 1_000_000_000).unwrap();
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    for (beat, data) in [
        (0, b"\x1b[?1049h\x1b[7;3HA".as_slice()),
        (4, b"B"),
        (50, b"C"),
    ] {
        vt.feed(&mut rec, data);
        let record = rec.commit_beat(beat).unwrap();
        writer.append(&rec, &record).unwrap();
    }
    writer.seal().unwrap();
    let name = CString::new(dir.0.as_os_str().as_encoded_bytes()).unwrap();
    let mut handle = std::ptr::null_mut();
    unsafe {
        assert_eq!(th_play_open(name.as_ptr(), &mut handle), 0);
        for (beat, x) in [(50, 5), (4, 4), (0, 3)] {
            assert_eq!(
                th_play_seek(handle, 1_000_000_000 + 62_500_000 * beat, false),
                0
            );
            let mut screen = std::mem::zeroed();
            assert_eq!(th_play_get_screen(handle, &mut screen), 0);
            assert_eq!(
                (
                    screen.rows,
                    screen.cols,
                    screen.cursor_row,
                    screen.cursor_col
                ),
                (8, 40, 6, x)
            );
            for col in 2..5 {
                let mut c = std::mem::zeroed();
                assert_eq!(th_play_get_cell(handle, 6, col, &mut c), 0);
                assert_eq!(c.text_len, usize::from(col < x));
                if col < x {
                    assert_eq!(*c.text, b'A' + col as u8 - 2);
                }
            }
        }
        th_play_close(handle);
    }
}

#[test]
fn native_live_tail_reflows_history_and_refreshes_without_reopening_the_handle() {
    use std::ffi::CString;
    use th::{ffi::*, ffi_rec::*};
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 1_000_000_000).unwrap();
    let mut rec = PinotRecorder::new(4, 40, Codec::Stored);
    let mut vt = PinotVt::new(4, 40);
    vt.feed(&mut rec, b"123456789\r\nsecond\r\nthird\r\nfourth\r\nfifth");
    let frame = rec.commit_beat(1).unwrap();
    writer.append(&rec, &frame).unwrap();
    let name = CString::new(dir.0.as_os_str().as_encoded_bytes()).unwrap();
    let mut p = std::ptr::null_mut();
    let mut state = std::ptr::null_mut();
    unsafe {
        assert_eq!(th_play_open(name.as_ptr(), &mut p), 0);
        assert_eq!(th_state_create(&mut state, 1, 1), 0);
        let mut count = 0;
        assert_eq!(th_play_scrollback_size(p, 3, 8, &mut count), 0);
        assert_eq!(count, 3);
        assert_eq!(th_play_scrollback_view(p, 3, 3, 8, state), 0);
        let mut c = std::mem::zeroed();
        for (row, expected) in [(0, b'1'), (1, b'9'), (2, b's')] {
            assert_eq!(th_state_get_cell(state, 0, row, 0, &mut c), 0);
            assert_eq!(c.utf8_len, 1);
            assert_eq!(*c.utf8 as u8, expected);
        }
        vt.feed(&mut rec, b"\r\nsixth");
        let frame = rec.commit_beat(300).unwrap();
        writer.append(&rec, &frame).unwrap();
        assert_eq!(th_play_refresh(p), 0);
        assert_eq!(th_play_scrollback_size(p, 3, 8, &mut count), 0);
        assert_eq!(count, 4);
        assert_eq!(th_play_scrollback_at(p, 1_062_500_000), 0);
        assert_eq!(th_play_scrollback_size(p, 3, 8, &mut count), 0);
        assert_eq!(count, 3);
        th_state_destroy(state);
        th_play_close(p);
    }
}

#[test]
fn separate_erasures_do_not_hide_text_written_in_between() {
    use th::pinot::logical::LineRecord;
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 123).unwrap();
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    for beat in 0..3 {
        if beat == 0 {
            rec.logical_append(LineRecord::plain("old", true));
        }
        if beat == 1 {
            rec.logical_truncate(0);
            rec.logical_append(LineRecord::plain("keep", true));
            rec.logical_append(LineRecord::plain("partial", true));
        }
        if beat == 2 {
            rec.logical_truncate(2);
            rec.logical_append(LineRecord::plain("prompt", true));
        }
        let frame = rec.commit_beat(beat).unwrap();
        writer.append(&rec, &frame).unwrap();
    }
    let mut player = PinotPlayer::from_archive(read_chunks(&dir.0).unwrap());
    for (beat, expected) in [
        (2, vec!["keep", "prompt"]),
        (1, vec!["keep", "partial"]),
        (0, vec!["old"]),
    ] {
        player.seek_beat(beat).unwrap();
        let lines: Vec<_> = (0..player.logical_head)
            .filter_map(|i| player.get_line(i as usize))
            .filter(|l| !l.truncated)
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(lines, expected);
    }
}

#[test]
fn lost_base_holds_last_picture_until_the_next_independent_frame() {
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 123).unwrap();
    let mut r = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    vt.feed(&mut r, b"\x1b[?1049h");
    for (i, beat) in [0, 1, 3840, 7680, 11520].into_iter().enumerate() {
        if matches!(i, 0 | 2 | 4) {
            for y in 1..=12 {
                let line = (0..60)
                    .map(|x| ((x + i * 3) % 26 + b'A' as usize) as u8 as char)
                    .collect::<String>();
                vt.feed(&mut r, format!("\x1b[{y};1H{line}").as_bytes());
            }
        } else {
            vt.feed(&mut r, b"\x1b[18;1H!");
        }
        let frame = r.commit_beat(beat).unwrap();
        assert_eq!(frame.is_keyframe(), matches!(i, 0 | 2 | 4));
        writer.append(&r, &frame).unwrap();
    }
    writer.seal().unwrap();
    drop(writer);
    let files = dir.files();
    let saved = fs::read(&files[1]).unwrap();
    let orphan = fs::read(&files[2]).unwrap();
    fs::remove_file(&files[1]).unwrap();
    let check = |missing: bool| {
        let mut p = PinotPlayer::from_archive(read_chunks(&dir.0).unwrap());
        for (beat, want) in [
            (11520, "M"),
            (7680, if missing { "A" } else { "G" }),
            (1, "A"),
        ] {
            p.seek_beat(beat).unwrap();
            assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(0, 0)[0]), want);
        }
    };
    check(true);
    repair_chunks(&dir.0).unwrap();
    check(true);
    assert_eq!(fs::read(&files[2]).unwrap(), orphan);
    fs::write(&files[1], saved).unwrap();
    check(false);
}

#[test]
fn native_history_preserves_the_text_above_each_kind_of_widget() {
    use std::ffi::CString;
    use th::{ffi::*, ffi_rec::*, pinot::logical::LineRecord};
    for flags in [0, 2] {
        let dir = Temp::new();
        let mut writer = ChunkWriter::new(&dir.0, 1_000_000_000).unwrap();
        let mut r = PinotRecorder::new(5, 12, Codec::Stored);
        for c in 'A'..='G' {
            r.logical_append(LineRecord::plain(c.to_string(), true));
        }
        r.resize_spatial(12, 2, 5, flags, false);
        for (y, c) in b"XY".iter().copied().enumerate() {
            r.spatial_curr
                .grid
                .set_cell(y as u16, 0, [u32::from(c - 31), 0, 0, 0, 0, 0]);
        }
        let frame = r.commit_beat(0).unwrap();
        writer.append(&r, &frame).unwrap();
        writer.seal().unwrap();
        let name = CString::new(dir.0.as_os_str().as_encoded_bytes()).unwrap();
        let mut p = std::ptr::null_mut();
        let mut state = std::ptr::null_mut();
        // SAFETY: handles and scratch cells live through the reads and are released once.
        unsafe {
            assert_eq!(th_play_open(name.as_ptr(), &mut p), 0);
            assert_eq!(th_state_create(&mut state, 1, 1), 0);
            let want = if flags == 0 {
                [b"EFGXY", b"DEFGX", b"CDEFG", b"ABCDE"]
            } else {
                [b"EFGXY", b"DEFXY", b"CDEXY", b"ABCXY"]
            };
            for (up, lines) in [0, 1, 2, 4].into_iter().zip(want) {
                assert_eq!(th_play_scrollback_view(p, up, 5, 7, state), 0);
                for (row, ch) in lines.iter().enumerate() {
                    let mut c = std::mem::zeroed();
                    assert_eq!(th_state_get_cell(state, 0, row as u32, 0, &mut c), 0);
                    assert_eq!(c.utf8_len, 1);
                    assert_eq!(*c.utf8 as u8, *ch);
                }
            }
            th_state_destroy(state);
            th_play_close(p);
        }
    }
}

#[test]
fn a_storage_promotion_never_bursts_the_live_stream() {
    use th::pinot::{block::BeatRecord, holder::HolderCore, wire::WireFrame, BEAT_NS};
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 10).unwrap();
    let mut h = HolderCore::new(5, 120, Codec::Stored, ());
    h.on_pty_output(b"\x1b[?1049h");
    let line = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for _ in 0..8 {
        h.on_pty_output(line);
    }
    let first = h.try_commit_beat_at(0).unwrap();
    writer.append(&h.rec, &first).unwrap();
    let mut viewer = PinotPlayer::from_archive(h.rec.finish());
    viewer.seek_beat(0).unwrap();
    let mut packets = Vec::new();
    for beat in 1..=256 {
        let idx = 130 + beat as usize;
        let row = (idx / 120) + 1;
        let col = (idx % 120) + 1;
        let (r, g, b) = (
            (100 + (beat % 150) as u8) | 1,
            (100 + ((beat * 7) % 150) as u8) | 1,
            (100 + ((beat * 13) % 150) as u8) & !1,
        );
        h.on_pty_output(format!("\x1b[38;2;{r};{g};{b}m\x1b[{row};{col}H~").as_bytes());
        let f = h.try_commit_beat_at(beat * BEAT_NS).unwrap();
        writer.append(&h.rec, &f).unwrap();
        let mut bytes = vec![];
        f.encode(&mut bytes);
        let (msg, used) = BeatRecord::decode(&bytes, f.beat_in_block).unwrap();
        assert_eq!(used, bytes.len());
        viewer.apply_forward(&msg).unwrap();
        assert_eq!(viewer.spatial.grid, h.rec.spatial_curr.grid);
        assert_eq!(viewer.spatial.cursor, h.rec.spatial_curr.cursor);
        packets.push(WireFrame::Frame(bytes).encode().len());
    }
    writer.seal().unwrap();
    let archive = read_chunks(&dir.0).unwrap();
    let full = archive
        .blocks
        .iter()
        .flat_map(|b| &b.records)
        .filter(|r| r.is_keyframe())
        .count();
    assert!(full > 1);
    let mut disk = PinotPlayer::from_archive(archive);
    for beat in (1..=256).rev() {
        let idx = 130 + beat as usize;
        let row = (idx / 120) as u16;
        let col = (idx % 120) as u16;
        disk.seek_beat(beat).unwrap();
        assert_eq!(disk.spatial.grid.get_cell(row, col)[0], u32::from(b'~' - 31));
    }
    println!(
        "changes={} full={} min={} max={} sum={}",
        packets.len(),
        full,
        packets.iter().min().unwrap(),
        packets.iter().max().unwrap(),
        packets.iter().sum::<usize>()
    );
    assert_eq!(packets.iter().min(), packets.iter().max());
}

#[test]
fn a_growing_direct_literal_run_is_independently_addressable() {
    let dir = Temp::new();
    let mut writer = ChunkWriter::new(&dir.0, 42).unwrap();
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
    // Stored blocks retain LIVE_STEP transport steps interspersed with
    // Direct Differential Anchors whenever accumulated stream > direct.
    let raw = fs::read(&dir.files()[0]).unwrap();
    let mut src = &raw[48..];
    let mut index = 0;
    let mut steps = 0usize;
    let mut anchors = 0usize;
    while src[0] != 0 {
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
    let mut p = PinotPlayer::from_archive(read_chunks(&dir.0).unwrap());
    for i in (0..letters.len()).rev() {
        p.seek_beat(240 + i as u64).unwrap();
        assert!(p.last_seek_ops <= 24, "seek {i} took {} ops", p.last_seek_ops);
        for (x, c) in letters.iter().enumerate() {
            let id = p.spatial.grid.get_cell(11, x as u16)[0];
            assert_eq!(id, if x <= i { u32::from(*c - 31) } else { 0 });
        }
    }
}
