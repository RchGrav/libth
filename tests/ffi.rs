//! The C interface (`th.h`, `src/ffi.rs`), called the way a C host calls it:
//! through pointers and callbacks, with the archive kept by the caller.

use std::ffi::{c_int, c_void};

use th::ffi::*;

/// The host's side of `th_io`: an archive in memory.
unsafe extern "C" fn append(ctx: *mut c_void, data: *const c_void, len: usize, at: *mut u64) -> c_int {
    let v = &mut *(ctx as *mut Vec<u8>);
    *at = v.len() as u64;
    v.extend_from_slice(std::slice::from_raw_parts(data as *const u8, len));
    0
}

unsafe extern "C" fn read_at(ctx: *mut c_void, offset: u64, data: *mut c_void, len: usize) -> c_int {
    let v = &*(ctx as *const Vec<u8>);
    let Some(end) = (offset as usize).checked_add(len).filter(|e| *e <= v.len()) else { return 1 };
    std::ptr::copy_nonoverlapping(v[offset as usize..end].as_ptr(), data as *mut u8, len);
    0
}

unsafe extern "C" fn truncate(ctx: *mut c_void, size: u64) -> c_int {
    (*(ctx as *mut Vec<u8>)).truncate(size as usize);
    0
}

unsafe extern "C" fn size(ctx: *mut c_void, out: *mut u64) -> c_int {
    *out = (*(ctx as *const Vec<u8>)).len() as u64;
    0
}

unsafe extern "C" fn nothing(_: *mut c_void) -> c_int {
    0
}

fn io(archive: &mut Vec<u8>) -> th_io {
    th_io { ctx: archive as *mut Vec<u8> as *mut c_void, append: Some(append), read_at: Some(read_at), truncate: Some(truncate), size: Some(size), flush: Some(nothing), sync: Some(nothing) }
}

const PLAIN: th_color = th_color { kind: 0, value: 0 };

unsafe fn put(s: *mut th_state, row: u32, col: u32, text: &str, fg: th_color) {
    let style = th_style { flags: 0, underline: 0, fg, bg: PLAIN, underline_color: PLAIN, hyperlink_id: 0 };
    let cell = th_cell { role: 1, width: 1, meaningful: 1, style, utf8: text.as_ptr().cast(), utf8_len: text.len() as u16 };
    assert_eq!(th_state_set_cell(s, 0, row, col, &cell), 0);
}

unsafe fn text_at(s: *const th_state, row: u32, col: u32) -> String {
    let mut cell: th_cell = std::mem::zeroed();
    assert_eq!(th_state_get_cell(s, 0, row, col, &mut cell), 0);
    if cell.utf8_len == 0 {
        assert!(cell.utf8.is_null());
        return String::new();
    }
    String::from_utf8(std::slice::from_raw_parts(cell.utf8 as *const u8, cell.utf8_len as usize).to_vec()).unwrap()
}

const S: u64 = 1_000_000_000;
const T0: u64 = 1_700_000_000 * S;

/// A host records a screen changing over three seconds, closes the archive,
/// and reads each moment back.
#[test]
fn a_recording_made_through_the_c_interface_reads_back() {
    let mut archive = Vec::new();
    unsafe {
        let host = io(&mut archive);
        let (mut w, mut screen) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(th_writer_open(&mut w, &host, std::ptr::null()), 0);
        assert_eq!(th_state_create(&mut screen, 20, 4), 0);
        put(screen, 0, 0, "a", PLAIN);
        assert_eq!(th_begin_run(w, T0, 1, "xterm".as_ptr().cast(), 5, std::ptr::null_mut()), 0);
        assert_eq!(th_begin_spatial_span(w, T0, screen, std::ptr::null_mut()), 0);

        // One state, changed in place; the writer's own screen is the before.
        put(screen, 0, 0, "b", th_color { kind: 2, value: 0x00ff8800 });
        assert_eq!(th_diff_states(std::ptr::null(), screen, 0, w, T0 + S / 2), 0);
        // The same screen again records nothing.
        assert_eq!(th_diff_states(std::ptr::null(), screen, 0, w, T0 + S / 2 + 1), 0);
        put(screen, 1, 3, "\u{28ff}", PLAIN); // a Braille spinner frame: three bytes
        let cursor = th_cursor { row: 1, column: 4, shape: 2, blink: 0, visible: 1, wrap_pending: 0 };
        assert_eq!(th_state_set_cursor(screen, 0, &cursor), 0);
        assert_eq!(th_diff_states(std::ptr::null(), screen, 0, w, T0 + S + S / 4), 0);
        assert_eq!(th_advance_time(w, T0 + 3 * S), 0);
        assert_eq!(th_end_span(w, T0 + 3 * S), 0);
        assert_eq!(th_end_run(w, T0 + 3 * S, 1, 0), 0);
        assert_eq!(th_writer_close(w), 0);
        th_state_destroy(screen);

        let mut r = std::ptr::null_mut();
        assert_eq!(th_reader_open(&mut r, &host), 0);
        let (mut first, mut through) = (0, 0);
        assert_eq!(th_reader_time_range(r, &mut first, &mut through), 0);
        assert_eq!((first, through), (T0, T0 + 3 * S));

        let mut at: *const th_state = std::ptr::null();
        assert_eq!(th_get_state(r, &mut at), -7, "nothing is lent before a seek");
        let mut seek: th_seek_result = std::mem::zeroed();
        assert_eq!(th_seek_time(r, T0 + S / 4, &mut seek), 0);
        assert_eq!(th_get_state(r, &mut at), 0);
        assert_eq!(text_at(at, 0, 0), "a");
        assert_eq!(th_seek_time(r, T0 + S - 1, &mut seek), 0);
        assert_eq!(th_get_state(r, &mut at), 0);
        assert_eq!((text_at(at, 0, 0).as_str(), text_at(at, 1, 3).as_str()), ("b", ""));
        let mut cell: th_cell = std::mem::zeroed();
        assert_eq!(th_state_get_cell(at, 0, 0, 0, &mut cell), 0);
        assert_eq!((cell.style.fg.kind, cell.style.fg.value), (2, 0x00ff8800));
        assert_eq!(th_seek_time(r, T0 + 2 * S, &mut seek), 0);
        assert_eq!(th_get_state(r, &mut at), 0);
        assert_eq!(text_at(at, 1, 3), "\u{28ff}");
        let mut cur: th_cursor = std::mem::zeroed();
        assert_eq!(th_state_get_cursor(at, 0, &mut cur), 0);
        assert_eq!((cur.row, cur.column, cur.shape, cur.visible), (1, 4, 2, 1));
        assert_eq!((seek.run_id, seek.span_id, seek.representation), (1, 1, 1));
        assert_eq!(th_advance_playhead(r, S, -1.0, std::ptr::null_mut(), &mut seek), 0);
        assert_eq!(seek.selected_time_ns, T0 + S);
        assert_eq!(th_get_state(r, &mut at), 0);
        assert_eq!(text_at(at, 1, 3), "");
        assert_eq!(th_advance_playhead(r, S, 32.0, std::ptr::null_mut(), &mut seek), 0);
        assert_eq!(seek.selected_time_ns, T0 + 3 * S);
        th_reader_close(r);
    }
}

/// A terminal that changes size is recorded, and each moment reads back at
/// the size it had.
#[test]
fn a_resize_is_recorded() {
    let mut archive = Vec::new();
    unsafe {
        let host = io(&mut archive);
        let (mut w, mut screen) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_eq!(th_writer_open(&mut w, &host, std::ptr::null()), 0);
        assert_eq!(th_state_create(&mut screen, 10, 3), 0);
        put(screen, 2, 9, "z", PLAIN);
        assert_eq!(th_begin_run(w, T0, 1, std::ptr::null(), 0, std::ptr::null_mut()), 0);
        assert_eq!(th_begin_spatial_span(w, T0, screen, std::ptr::null_mut()), 0);
        assert_eq!(th_state_resize(screen, 14, 5), 0);
        put(screen, 4, 13, "q", PLAIN);
        assert_eq!(th_diff_states(std::ptr::null(), screen, 1, w, T0 + S / 2), 0);
        assert_eq!(th_state_resize(screen, 6, 2), 0);
        assert_eq!(th_diff_states(std::ptr::null(), screen, 1, w, T0 + S + S / 2), 0);
        assert_eq!(th_end_span(w, T0 + 2 * S), 0);
        assert_eq!(th_end_run(w, T0 + 2 * S, 1, 0), 0);
        assert_eq!(th_writer_close(w), 0);
        th_state_destroy(screen);

        let mut r = std::ptr::null_mut();
        assert_eq!(th_reader_open(&mut r, &host), 0);
        let mut at: *const th_state = std::ptr::null();
        let dims = |at: *const th_state| {
            let (mut c, mut rws) = (0, 0);
            assert_eq!(th_state_get_dims(at, &mut c, &mut rws), 0);
            (c, rws)
        };
        assert_eq!(th_seek_time(r, T0 + 1, std::ptr::null_mut()), 0);
        assert_eq!(th_get_state(r, &mut at), 0);
        assert_eq!((dims(at), text_at(at, 2, 9).as_str()), ((10, 3), "z"));
        assert_eq!(th_seek_time(r, T0 + S, std::ptr::null_mut()), 0);
        assert_eq!(th_get_state(r, &mut at), 0);
        assert_eq!((dims(at), text_at(at, 4, 13).as_str(), text_at(at, 2, 9).as_str()), ((14, 5), "q", "z"));
        assert_eq!(th_seek_time(r, T0 + 2 * S - 1, std::ptr::null_mut()), 0);
        assert_eq!(th_get_state(r, &mut at), 0);
        assert_eq!(dims(at), (6, 2));
        th_reader_close(r);
    }
}

/// Null pointers and bad values are refused, not followed.
#[test]
fn bad_arguments_are_refused() {
    unsafe {
        assert_eq!(th_state_create(std::ptr::null_mut(), 80, 24), -1);
        let mut s = std::ptr::null_mut();
        assert_eq!(th_state_create(&mut s, 0, 24), -1);
        assert_eq!(th_state_create(&mut s, 80, 24), 0);
        assert_eq!(th_state_set_cell(s, 0, 0, 0, std::ptr::null()), -1);
        let style = th_style { flags: 0, underline: 0, fg: PLAIN, bg: PLAIN, underline_color: PLAIN, hyperlink_id: 0 };
        // A leading cell needs text; a cell outside the screen has no place.
        let no_text = th_cell { role: 1, width: 1, meaningful: 1, style, utf8: std::ptr::null(), utf8_len: 0 };
        assert_eq!(th_state_set_cell(s, 0, 0, 0, &no_text), -1);
        let ok = th_cell { role: 1, width: 1, meaningful: 1, style, utf8: "x".as_ptr().cast(), utf8_len: 1 };
        assert_eq!(th_state_set_cell(s, 0, 24, 0, &ok), -1);
        assert_eq!(th_state_set_active_buffer(s, 2), -1);
        let mut w = std::ptr::null_mut();
        let empty = th_io { ctx: std::ptr::null_mut(), append: None, read_at: None, truncate: None, size: None, flush: None, sync: None };
        assert_eq!(th_writer_open(&mut w, &empty, std::ptr::null()), -1);
        assert_eq!(th_advance_time(std::ptr::null_mut(), 1), -1);
        assert_eq!(th_writer_close(std::ptr::null_mut()), -1);
        th_reader_close(std::ptr::null_mut());
        th_state_destroy(s);
    }
}
