//! Native recording and playback. See `include/th_rec.h` for the C interface.
#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)] // one rule for all of them: pointers are null or valid, as th_rec.h says

use std::ffi::{c_char, c_int, CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::ffi::{code, shared, th_state, unique};
use crate::rec::file::{Calls, Recording};
use crate::rec::recorder::CellIn;
use crate::rec::receive::Receiver;
use crate::rec::save::{recover, FileRecorder};
use crate::rec::L_GLYPH;
use crate::{Error, Result};

/// `th_rec_cell`: one cell as the host hands it over, or reads it back.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct th_rec_cell {
    /// UTF-8 of the character with its combining marks. Not terminated.
    pub text: *const u8,
    pub text_len: usize,
    pub fg: u32,
    pub bg: u32,
    pub attr: u32,
    pub underline_color: u32,
    pub link: u32,
}

pub struct th_rec(FileRecorder);

/// A recording made in spool mode on another machine, put together here.
pub struct th_rec_rx(Receiver);

mod native;
mod relay;
pub use native::Native as PinotViewport;
mod playback;
pub use playback::*;

pub(crate) unsafe fn path<'a>(p: *const c_char) -> Result<&'a Path> {
    if p.is_null() {
        return Err(Error::InvalidArg);
    }
    Ok(Path::new(OsStr::from_bytes(CStr::from_ptr(p).to_bytes())))
}

unsafe fn bytes<'a>(p: *const u8, len: usize) -> Result<&'a [u8]> {
    match (p.is_null(), len) {
        (_, 0) => Ok(&[]),
        (true, _) => Err(Error::InvalidArg),
        (false, _) => Ok(std::slice::from_raw_parts(p, len)),
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_create(file: *const c_char, rows: u16, cols: u16, origin_ns: u64, level: c_int, out: *mut *mut th_rec) -> c_int {
    code((|| {
        let out = unique(out)?;
        if rows == 0 || cols == 0 {
            return Err(Error::InvalidArg);
        }
        *out = Box::into_raw(Box::new(th_rec(FileRecorder::create(path(file)?, rows, cols, origin_ns, level)?)));
        Ok(())
    })())
}

/// Spool mode: as `th_rec_create`, but nothing is compressed and each
/// closed chunk is a file of its own until the host deletes it.
#[no_mangle]
pub unsafe extern "C" fn th_rec_create_spool(file: *const c_char, rows: u16, cols: u16, origin_ns: u64, out: *mut *mut th_rec) -> c_int {
    code((|| {
        let out = unique(out)?;
        if rows == 0 || cols == 0 {
            return Err(Error::InvalidArg);
        }
        *out = Box::into_raw(Box::new(th_rec(FileRecorder::spool(path(file)?, rows, cols, origin_ns)?)));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_rx_open(file: *const c_char, level: c_int, out: *mut *mut th_rec_rx) -> c_int {
    code((|| {
        let out = unique(out)?;
        *out = Box::into_raw(Box::new(th_rec_rx(Receiver::open(path(file)?, level)?)));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_rx_chunk(rx: *mut th_rec_rx, record: *const u8, len: usize) -> c_int {
    code((|| unique(rx)?.0.chunk(bytes(record, len)?))())
}

/// Ends the file and frees `rx`, whatever the status.
#[no_mangle]
pub unsafe extern "C" fn th_rec_rx_finish(rx: *mut th_rec_rx, end_ns: u64) -> c_int {
    if rx.is_null() {
        return Error::InvalidArg.code();
    }
    code(Box::from_raw(rx).0.finish(end_ns))
}

/// Frees `rx` and leaves the file as it is: open it again to go on.
#[no_mangle]
pub unsafe extern "C" fn th_rec_rx_close(rx: *mut th_rec_rx) {
    if !rx.is_null() {
        drop(Box::from_raw(rx));
    }
}

/// Goes on in a recording that ended, or starts one if there is no file.
#[no_mangle]
pub unsafe extern "C" fn th_rec_append(file: *const c_char, rows: u16, cols: u16, now_ns: u64, level: c_int, out: *mut *mut th_rec) -> c_int {
    code((|| {
        let out = unique(out)?;
        if rows == 0 || cols == 0 {
            return Err(Error::InvalidArg);
        }
        *out = Box::into_raw(Box::new(th_rec(FileRecorder::append(path(file)?, rows, cols, now_ns, level)?)));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_run_start(r: *const th_rec, start: *mut u64) -> c_int {
    code((|| {
        *unique(start)? = shared(r)?.0.run_start_ns();
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_write(r: *mut th_rec, now_ns: u64, row: u16, col: u16, cells: *const th_rec_cell, count: usize) -> c_int {
    code((|| {
        let r = unique(r)?;
        let cells = if count == 0 { &[] } else { std::slice::from_raw_parts(cells.as_ref().ok_or(Error::InvalidArg)?, count) };
        // A write is most often one cell: a short one is converted on the
        // stack, and only a long one allocates.
        const SHORT: usize = 64;
        let mut short = [CellIn::default(); SHORT];
        let mut long = Vec::new();
        let given: &mut [CellIn] = if count <= SHORT {
            &mut short[..count]
        } else {
            long.resize(count, CellIn::default());
            &mut long
        };
        for (g, c) in given.iter_mut().zip(cells) {
            *g = CellIn { text: bytes(c.text, c.text_len)?, fg: c.fg, bg: c.bg, attr: c.attr, underline_color: c.underline_color, link: c.link };
        }
        r.0.recorder().write(now_ns, row, col, given).map(|_| ())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_cursor(r: *mut th_rec, now_ns: u64, row: u16, col: u16) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().cursor(now_ns, row, col)))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_cursor_flags(r: *mut th_rec, now_ns: u64, flags: u8) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().cursor_flags(now_ns, flags)))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_scroll(r: *mut th_rec, now_ns: u64, top: u16, bottom: u16, rows_up: i32) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().scroll(now_ns, top, bottom, rows_up)))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_scroll_rows(r: *mut th_rec, now_ns: u64, top: u16, bottom: u16, k: i32, wraps: u64) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().scroll_rows(now_ns, top, bottom, k, Some(wraps))))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_resize(r: *mut th_rec, now_ns: u64, rows: u16, cols: u16) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().resize(now_ns, rows, cols)))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_screen(r: *mut th_rec, now_ns: u64, alternate: c_int) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().screen(now_ns, alternate != 0)))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_extra(r: *mut th_rec, now_ns: u64, data: *const u8, len: usize) -> c_int {
    code((|| {
        let (w, b) = (unique(r)?.0.recorder(), bytes(data, len)?);
        if b.len() == 7 && b.starts_with(b"\0BM6A") { w.marker(now_ns, b) } else { w.extra(now_ns, b) }
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_bell(r: *mut th_rec, now_ns: u64) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().bell(now_ns)))
}

mod change;
pub use change::*;

/// The last moment of the beat before the one `now_ns` falls in, or
/// `now_ns`: see `Recorder::before_beat`.
#[no_mangle]
pub unsafe extern "C" fn th_rec_before_beat(r: *mut th_rec, now_ns: u64, out: *mut u64) -> c_int {
    code((|| {
        let at = unique(r)?.0.recorder().before_beat(now_ns)?;
        *out.as_mut().ok_or(Error::InvalidArg)? = at;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_flush(r: *mut th_rec) -> c_int {
    code(unique(r).and_then(|r| r.0.flush()))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_sync(r: *mut th_rec) -> c_int {
    code(unique(r).and_then(|r| r.0.sync()))
}

/// Ends the recording and frees `r`, whatever the status.
#[no_mangle]
pub unsafe extern "C" fn th_rec_finish(r: *mut th_rec, now_ns: u64) -> c_int {
    if r.is_null() {
        return Error::InvalidArg.code();
    }
    code(Box::from_raw(r).0.finish(now_ns))
}

/// Frees `r` and leaves the files as a crash would: `th_rec_recover` ends them.
#[no_mangle]
pub unsafe extern "C" fn th_rec_abort(r: *mut th_rec) {
    if !r.is_null() {
        drop(Box::from_raw(r));
    }
}

/// `*recovered_out` is 1 when there was something to put into the file.
#[no_mangle]
pub unsafe extern "C" fn th_rec_recover(file: *const c_char, level: c_int, recovered_out: *mut c_int) -> c_int {
    code((|| {
        let found = recover(path(file)?, level)?;
        if let Some(out) = recovered_out.as_mut() {
            *out = c_int::from(found);
        }
        Ok(())
    })())
}

mod mouse;
pub use mouse::*;

mod linked;
pub use linked::*;
