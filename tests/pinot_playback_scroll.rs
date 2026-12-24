//! Regression tests for Pinot playback scrollback anchoring across ticks,
//! scrollbar visibility at `scroll_up == 0`, and explicit scroll reset.

use std::ffi::CString;
use std::fs;
use th::pinot::chunks::ChunkWriter;
use th::pinot::recorder::PinotRecorder;
use th::pinot::vt::PinotVt;
use th::pinot::Codec;
use th::BEAT_NS;

fn state_row_text(s: *mut th::ffi::th_state, row: u32, cols: u32) -> String {
    let mut out = String::new();
    for col in 0..cols {
        let mut cell: th::ffi::th_cell = unsafe { std::mem::zeroed() };
        let rc = unsafe { th::ffi::th_state_get_cell(s, 0, row, col, &mut cell) };
        if rc != 0 || cell.utf8.is_null() || cell.utf8_len == 0 {
            out.push(' ');
        } else {
            let slice =
                unsafe { std::slice::from_raw_parts(cell.utf8.cast::<u8>(), cell.utf8_len as usize) };
            out.push_str(&String::from_utf8_lossy(slice));
        }
    }
    out.trim_end().to_owned()
}

#[test]
fn playback_preserves_scrollback_anchor_and_reports_scrollbar_at_bottom() {
    let dir = std::env::temp_dir().join(format!(
        "pinot-play-scroll-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let origin = 100 * BEAT_NS;
    let mut writer = ChunkWriter::new(&dir, origin).unwrap();
    let mut vt = PinotVt::new(10, 40);
    let mut rec = PinotRecorder::new(10, 40, Codec::Stored);

    for i in 0..30 {
        vt.feed(&mut rec, format!("HIST-{i:03}\r\n").as_bytes());
    }
    let f0 = rec.commit_beat(0).unwrap();
    writer.append(&rec, &f0).unwrap();

    for beat in 1..=6u64 {
        vt.feed(&mut rec, format!("LIVE-{beat:03}\r\n").as_bytes());
        let f = rec.commit_beat(beat).unwrap();
        writer.append(&rec, &f).unwrap();
    }
    drop(writer);

    let c_path = CString::new(dir.to_str().unwrap()).unwrap();
    let mut play: *mut th::ffi_rec::th_play = std::ptr::null_mut();
    assert_eq!(unsafe { th::ffi_rec::th_play_open(c_path.as_ptr(), &mut play) }, 0);
    let mut st: *mut th::ffi::th_state = std::ptr::null_mut();
    assert_eq!(unsafe { th::ffi::th_state_create(&mut st, 40, 10) }, 0);

    // At beat 0, scrollback exists and scrollbar must report count > 0 even at up == 0.
    assert_eq!(unsafe { th::ffi_rec::th_play_seek(play, origin, true) }, 0);
    assert_eq!(unsafe { th::ffi_rec::th_play_fill_view(play, st, 10, 40) }, 0);
    let (mut count, mut up) = (0u64, 99u64);
    assert_eq!(unsafe { th::ffi_rec::th_play_scrollbar(play, &mut count, &mut up) }, 0);
    assert!(count >= 20, "expected >= 20 scrollback rows at beat 0, got {count}");
    assert_eq!(up, 0);

    // Scroll up 6 rows and capture the top visible row text.
    let mut changed = false;
    assert_eq!(unsafe { th::ffi_rec::th_play_wheel(play, 2, 2, 6, &mut changed) }, 0);
    assert!(changed);
    assert_eq!(unsafe { th::ffi_rec::th_play_fill_view(play, st, 10, 40) }, 0);
    let anchored_top = state_row_text(st, 0, 40);
    assert_eq!(unsafe { th::ffi_rec::th_play_scrollbar(play, &mut count, &mut up) }, 0);
    assert_eq!(up, 6);
    assert!(anchored_top.starts_with("HIST-"), "unexpected top row: {anchored_top:?}");

    // Advance forward across beats 1..=6 while playing: top row stays pinned and `up` grows.
    for beat in 1..=6u64 {
        let t = origin + beat * BEAT_NS;
        assert_eq!(unsafe { th::ffi_rec::th_play_seek(play, t, true) }, 0);
        assert_eq!(unsafe { th::ffi_rec::th_play_fill_view(play, st, 10, 40) }, 0);
        let top_now = state_row_text(st, 0, 40);
        let (mut c_now, mut u_now) = (0u64, 0u64);
        assert_eq!(unsafe { th::ffi_rec::th_play_scrollbar(play, &mut c_now, &mut u_now) }, 0);
        assert_eq!(top_now, anchored_top, "top row drifted at beat {beat}");
        assert_eq!(u_now, 6 + beat, "expected scroll_up to grow with appended rows at beat {beat}");
        assert_eq!(c_now, count + beat);
    }

    // Explicit reset returns cleanly to bottom (`up == 0`).
    changed = false;
    assert_eq!(unsafe { th::ffi_rec::th_play_wheel(play, 0, 0, i32::MIN + 1, &mut changed) }, 0);
    assert!(changed);
    assert_eq!(unsafe { th::ffi_rec::th_play_scrollbar(play, &mut count, &mut up) }, 0);
    assert_eq!(up, 0);

    unsafe {
        th::ffi::th_state_destroy(st);
        th::ffi_rec::th_play_close(play);
    }
    let _ = fs::remove_dir_all(dir);
}
