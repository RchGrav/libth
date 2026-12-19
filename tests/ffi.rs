use th::ffi::*;
use th::ffi_calls::th_runs_open;
const PLAIN: th_color = th_color { kind: 0, value: 0 };
/// Null pointers and bad values are refused, not followed.
#[test]
fn bad_arguments_are_refused() {
    unsafe {
        assert_eq!(th_state_create(std::ptr::null_mut(), 80, 24), -1);
        let mut s = std::ptr::null_mut();
        assert_eq!(th_state_create(&mut s, 0, 24), -1);
        assert_eq!(th_state_create(&mut s, 80, 24), 0);
        assert_eq!(th_state_set_cell(s, 0, 0, 0, std::ptr::null()), -1);
        let style = th_style {
            flags: 0,
            underline: 0,
            fg: PLAIN,
            bg: PLAIN,
            underline_color: PLAIN,
            hyperlink_id: 0,
        };
        // A leading cell needs text; a cell outside the screen has no place.
        let no_text = th_cell {
            role: 1,
            width: 1,
            meaningful: 1,
            style,
            utf8: std::ptr::null(),
            utf8_len: 0,
        };
        assert_eq!(th_state_set_cell(s, 0, 0, 0, &no_text), -1);
        let ok = th_cell {
            role: 1,
            width: 1,
            meaningful: 1,
            style,
            utf8: "x".as_ptr().cast(),
            utf8_len: 1,
        };
        assert_eq!(th_state_set_cell(s, 0, 24, 0, &ok), -1);
        assert_eq!(th_state_set_active_buffer(s, 2), -1);
        let mut w = std::ptr::null_mut();
        let empty = th_io {
            ctx: std::ptr::null_mut(),
            append: None,
            read_at: None,
            truncate: None,
            size: None,
            flush: None,
            sync: None,
        };
        assert_eq!(th_runs_open(&mut w, &empty), -1);
        assert_eq!(th_commit(std::ptr::null_mut()), -1);
        assert_eq!(th_writer_close(std::ptr::null_mut()), -1);
        th_reader_close(std::ptr::null_mut());
        th_state_destroy(s);
    }
}
