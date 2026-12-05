//! The C interface for recording format 5: `include/th_rec.h`.
//!
//! A host records with `th_rec`, plays with `th_play`, and exports a page
//! with `th_play_export_html`. Every call returns a `th_status`; a null
//! pointer where one is needed is `TH_ERR_INVALID_ARG`, never a crash.

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)] // one rule for all of them: pointers are null or valid, as th_rec.h says

use std::ffi::{c_char, c_int, CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::ffi::{code, shared, unique};
use crate::rec::file::Recording;
use crate::rec::frame::Frame;
use crate::rec::html::{Export, Theme};
use crate::rec::recorder::CellIn;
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

/// A recording opened to play, and the screen of its last seek.
pub struct th_play {
    recording: Recording,
    frame: Option<Frame>,
}

unsafe fn path<'a>(p: *const c_char) -> Result<&'a Path> {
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
pub unsafe extern "C" fn th_rec_write(r: *mut th_rec, now_ns: u64, row: u16, col: u16, cells: *const th_rec_cell, count: usize) -> c_int {
    code((|| {
        let r = unique(r)?;
        let cells = if count == 0 { &[] } else { std::slice::from_raw_parts(cells.as_ref().ok_or(Error::InvalidArg)?, count) };
        let mut given = Vec::with_capacity(count);
        for c in cells {
            given.push(CellIn { text: bytes(c.text, c.text_len)?, fg: c.fg, bg: c.bg, attr: c.attr, underline_color: c.underline_color, link: c.link });
        }
        r.0.recorder().write(now_ns, row, col, &given).map(|_| ())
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
pub unsafe extern "C" fn th_rec_resize(r: *mut th_rec, now_ns: u64, rows: u16, cols: u16) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().resize(now_ns, rows, cols)))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_screen(r: *mut th_rec, now_ns: u64, alternate: c_int) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().screen(now_ns, alternate != 0)))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_extra(r: *mut th_rec, now_ns: u64, data: *const u8, len: usize) -> c_int {
    code((|| unique(r)?.0.recorder().extra(now_ns, bytes(data, len)?))())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_bell(r: *mut th_rec, now_ns: u64) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().bell(now_ns)))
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

#[no_mangle]
pub unsafe extern "C" fn th_play_open(file: *const c_char, out: *mut *mut th_play) -> c_int {
    code((|| {
        let out = unique(out)?;
        *out = Box::into_raw(Box::new(th_play { recording: Recording::open(path(file)?)?, frame: None }));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_close(p: *mut th_play) {
    if !p.is_null() {
        drop(Box::from_raw(p));
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_play_range(p: *mut th_play, origin_ns_out: *mut u64, end_ns_out: *mut u64) -> c_int {
    code((|| {
        let p = unique(p)?;
        *unique(origin_ns_out)? = p.recording.origin_ns();
        *unique(end_ns_out)? = p.recording.end_ns()?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_seek(p: *mut th_play, time_ns: u64) -> c_int {
    code((|| {
        let p = unique(p)?;
        p.frame = None;
        p.frame = Some(p.recording.seek(time_ns, None)?);
        Ok(())
    })())
}

/// `th_play_screen`: the screen of the last seek, apart from its cells.
#[repr(C)]
pub struct th_play_screen {
    pub rows: u16,
    pub cols: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_flags: u8,
    pub alternate: u8,
}

#[no_mangle]
pub unsafe extern "C" fn th_play_get_screen(p: *const th_play, out: *mut th_play_screen) -> c_int {
    code((|| {
        let f = shared(p)?.frame.as_ref().ok_or(Error::NotFound)?;
        *unique(out)? = th_play_screen { rows: f.rows, cols: f.cols, cursor_row: f.cursor.0, cursor_col: f.cursor.1, cursor_flags: f.cursor_flags, alternate: f.active };
        Ok(())
    })())
}

/// One cell of the screen in view. Its text is borrowed: good until the
/// next seek on `p`.
#[no_mangle]
pub unsafe extern "C" fn th_play_get_cell(p: *const th_play, row: u16, col: u16, out: *mut th_rec_cell) -> c_int {
    code((|| {
        let p = shared(p)?;
        let f = p.frame.as_ref().ok_or(Error::NotFound)?;
        if row >= f.rows || col >= f.cols {
            return Err(Error::InvalidArg);
        }
        let c = f.screens[usize::from(f.active)].cell(f.index(row, col));
        let text = p.recording.text(c[L_GLYPH]).ok_or(Error::Corrupt)?;
        *unique(out)? = th_rec_cell { text: text.as_ptr(), text_len: text.len(), fg: c[1], bg: c[2], attr: c[3], underline_color: c[4], link: c[5] };
        Ok(())
    })())
}

/// Writes the recording as one HTML page. `theme`: 774 bytes (the default
/// foreground, the default background, then 256 palette colors, each red,
/// green, blue), or null for the xterm palette. `from_ns == to_ns == 0`:
/// all of it. `level < 0`: keep the chunks as the file has them.
#[no_mangle]
pub unsafe extern "C" fn th_play_export_html(p: *mut th_play, page: *const c_char, title: *const c_char, theme: *const u8, from_ns: u64, to_ns: u64, level: c_int) -> c_int {
    code((|| {
        let p = unique(p)?;
        let title = if title.is_null() { "" } else { CStr::from_ptr(title).to_str().map_err(|_| Error::InvalidArg)? };
        let mut colors = Theme::default();
        if !theme.is_null() {
            let rgb = |i: usize| [0, 1, 2].map(|k| *theme.add(i * 3 + k));
            colors = Theme { foreground: rgb(0), background: rgb(1), palette: std::array::from_fn(|i| rgb(2 + i)) };
        }
        let what = Export { title, theme: &colors, range_ns: (from_ns != 0 || to_ns != 0).then_some((from_ns, to_ns)), level: (level >= 0).then_some(level), page: true };
        let mut out = std::io::BufWriter::new(std::fs::File::create(path(page)?).map_err(|_| Error::Io)?);
        p.recording.export_html(&what, &mut out)?;
        std::io::Write::flush(&mut out).map_err(|_| Error::Io)
    })())
}
