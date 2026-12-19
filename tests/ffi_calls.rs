//! A call log through the C interface (`th.h`): a host logs a
//! writer's calls, and another replays them on an archive's writer.

use std::ffi::{c_int, c_void};

use th::ffi::*;
use th::ffi_calls::*;

unsafe extern "C" fn append(
    ctx: *mut c_void,
    data: *const c_void,
    len: usize,
    at: *mut u64,
) -> c_int {
    let v = &mut *(ctx as *mut Vec<u8>);
    *at = v.len() as u64;
    v.extend_from_slice(std::slice::from_raw_parts(data as *const u8, len));
    0
}

unsafe extern "C" fn read_at(
    ctx: *mut c_void,
    offset: u64,
    data: *mut c_void,
    len: usize,
) -> c_int {
    let v = &*(ctx as *const Vec<u8>);
    let Some(src) = v.get(offset as usize..offset as usize + len) else {
        return -1;
    };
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
        th_io {
            ctx,
            append: Some(append),
            read_at: Some(read_at),
            truncate: None,
            size: Some(size),
            flush: Some(nothing),
            sync: Some(nothing),
        }
    } else {
        th_io {
            ctx,
            append: Some(append),
            read_at: None,
            truncate: None,
            size: None,
            flush: Some(nothing),
            sync: None,
        }
    }
}

unsafe fn record(w: *mut th_writer) {
    assert_eq!(
        th_begin_run(w, 1_000, 1, std::ptr::null(), 0, std::ptr::null_mut()),
        0
    );
    assert_eq!(th_end_run(w, 5_000, 1, 0), 0);
    assert_eq!(th_writer_close(w), 0);
}

#[test]
fn a_c_host_logs_calls_and_another_replays_them() {
    unsafe {
        let (mut direct, mut log, mut replayed) = (Vec::new(), Vec::new(), Vec::new());
        let mut w = std::ptr::null_mut();
        assert_eq!(th_runs_open(&mut w, &io(&mut direct, true)), 0);
        record(w);

        // A call log needs only append and flush.
        assert_eq!(th_writer_open_calls(&mut w, &io(&mut log, false)), 0);
        record(w);

        assert_eq!(th_runs_open(&mut w, &io(&mut replayed, true)), 0);
        let mut c = std::ptr::null_mut();
        assert_eq!(th_calls_open(&mut c), 0);
        let mut used = 0;
        // A frame cut short is left for later.
        assert_eq!(th_calls_apply(c, w, log.as_ptr(), 3, &mut used), 0);
        assert_eq!(used, 0);
        assert_eq!(th_calls_apply(c, w, log.as_ptr(), log.len(), &mut used), 0);
        assert_eq!(used, log.len());
        assert_eq!(
            th_calls_apply(c, std::ptr::null_mut(), log.as_ptr(), 1, &mut used),
            -1
        );
        th_calls_close(c);
        let got = replayed.clone();
        assert_eq!(th_writer_close(w), 0);
        assert_eq!(direct, got);
        assert_eq!(direct, replayed);
        assert_eq!(direct.len(), 69);
    }
}
