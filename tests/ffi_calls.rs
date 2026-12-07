//! A call log through the C interface (`th.h`, A22): a host logs a
//! writer's calls, and another replays them on an archive's writer.

use std::ffi::{c_int, c_void};

use th::ffi::*;
use th::ffi_calls::*;
use th::ffi_lines::*;

unsafe extern "C" fn append(ctx: *mut c_void, data: *const c_void, len: usize, at: *mut u64) -> c_int {
    let v = &mut *(ctx as *mut Vec<u8>);
    *at = v.len() as u64;
    v.extend_from_slice(std::slice::from_raw_parts(data as *const u8, len));
    0
}

unsafe extern "C" fn read_at(ctx: *mut c_void, offset: u64, data: *mut c_void, len: usize) -> c_int {
    let v = &*(ctx as *const Vec<u8>);
    let Some(src) = v.get(offset as usize..offset as usize + len) else { return -1 };
    std::ptr::copy_nonoverlapping(src.as_ptr(), data as *mut u8, len);
    0
}

unsafe extern "C" fn size(ctx: *mut c_void, out: *mut u64) -> c_int {
    *out = (*(ctx as *const Vec<u8>)).len() as u64;
    0
}

unsafe extern "C" fn nothing(_: *mut c_void) -> c_int {
    0
}

fn io(bytes: &mut Vec<u8>, whole: bool) -> th_io {
    let ctx = bytes as *mut Vec<u8> as *mut c_void;
    if whole {
        th_io { ctx, append: Some(append), read_at: Some(read_at), truncate: None, size: Some(size), flush: Some(nothing), sync: Some(nothing) }
    } else {
        th_io { ctx, append: Some(append), read_at: None, truncate: None, size: None, flush: Some(nothing), sync: None }
    }
}

const PLAIN: th_color = th_color { kind: 0, value: 0 };

/// What a recorder does with lines of text, through the C calls.
unsafe fn record(w: *mut th_writer) {
    assert_eq!(th_begin_run(w, 1_000, 1, std::ptr::null(), 0, std::ptr::null_mut()), 0);
    assert_eq!(th_begin_logical_span(w, 1_000, std::ptr::null_mut()), 0);
    let theme = th_theme { fg_rgb: [1; 3], bg_rgb: [2; 3], cursor_rgb: [3; 3], palette_rgb: [4; 768] };
    let mut theme_id = 0;
    assert_eq!(th_register_theme(w, &theme, &mut theme_id), 0);
    let mut line = 0;
    assert_eq!(th_begin_line(w, 2_000, 3, &mut line), 0);
    let style = th_style { flags: 1, underline: 0, fg: PLAIN, bg: PLAIN, underline_color: PLAIN, hyperlink_id: 0 };
    let glyphs: Vec<th_glyph> = ["o", "k"].iter().map(|t| th_glyph { utf8: t.as_ptr().cast(), utf8_len: 1, display_width: 1, style }).collect();
    let edit = th_text_edit { start_glyph: 0, removed_glyphs: 0, inserted_glyphs: glyphs.as_ptr(), inserted_count: 2, theme_id, cursor_glyph: u64::MAX };
    assert_eq!(th_edit_line(w, 3_000, line, &edit), 0);
    assert_eq!(th_end_line(w, 4_000, line, 2), 0);
    assert_eq!(th_end_span(w, 5_000), 0);
    assert_eq!(th_end_run(w, 5_000, 1, 0), 0);
    assert_eq!(th_writer_close(w), 0);
}

#[test]
fn a_c_host_logs_calls_and_another_replays_them() {
    unsafe {
        let (mut direct, mut log, mut replayed) = (Vec::new(), Vec::new(), Vec::new());
        let mut w = std::ptr::null_mut();
        assert_eq!(th_writer_open(&mut w, &io(&mut direct, true), std::ptr::null()), 0);
        record(w);

        // A call log needs only append and flush.
        assert_eq!(th_writer_open_calls(&mut w, &io(&mut log, false)), 0);
        // A call that reads the archive is not one a call log takes.
        assert_eq!(th_sync(w), -4);
        record(w);

        assert_eq!(th_writer_open(&mut w, &io(&mut replayed, true), std::ptr::null()), 0);
        let mut c = std::ptr::null_mut();
        assert_eq!(th_calls_open(&mut c), 0);
        let mut used = 0;
        // A frame cut short is left for later.
        assert_eq!(th_calls_apply(c, w, log.as_ptr(), 3, &mut used), 0);
        assert_eq!(used, 0);
        assert_eq!(th_calls_apply(c, w, log.as_ptr(), log.len(), &mut used), 0);
        assert_eq!(used, log.len());
        assert_eq!(th_calls_apply(c, std::ptr::null_mut(), log.as_ptr(), 1, &mut used), -1);
        th_calls_close(c);
        // The log holds the commit that closing made there; closing here
        // commits once more.
        let got = replayed.clone();
        assert_eq!(th_writer_close(w), 0);
        assert_eq!(direct, got);
    }
}
