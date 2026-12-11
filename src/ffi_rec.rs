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

use crate::cell::{Cell, Cursor, RowMeta, ROW_SPATIAL};
use crate::ffi::{code, shared, th_state, unique};
use crate::ffi_reader::th_reader;
use crate::style::{Color, Style};
use crate::rec::file::{Calls, Recording};
use crate::rec::frame::Frame;
use crate::rec::html::{Export, HtmlOptions, Theme};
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

/// A recording opened to play, and the screen of its last seek.
pub struct th_play {
    recording: Recording,
    frame: Option<Frame>,
    /// What `th_play_fill_state` last wrote, and where: the next call
    /// writes only the cells that differ.
    filled: Option<(usize, u64, Frame)>,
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

/// The changes reported until `th_rec_change_end` are one change: see
/// `Recorder::begin_change`.
#[no_mangle]
pub unsafe extern "C" fn th_rec_change_begin(r: *mut th_rec) -> c_int {
    code(unique(r).map(|r| r.0.recorder().begin_change()))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_change_end(r: *mut th_rec) -> c_int {
    code(unique(r).map(|r| r.0.recorder().end_change()))
}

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

#[no_mangle]
pub unsafe extern "C" fn th_play_open(file: *const c_char, out: *mut *mut th_play) -> c_int {
    code((|| {
        let out = unique(out)?;
        *out = Box::into_raw(Box::new(th_play { recording: Recording::open(path(file)?)?, frame: None, filled: None }));
        Ok(())
    })())
}

/// `th_play_io`: the calls a recording on another machine is read through.
#[repr(C)]
pub struct th_play_io {
    pub ctx: *mut std::ffi::c_void,
    pub size: Option<unsafe extern "C" fn(*mut std::ffi::c_void, c_int, *mut u64) -> c_int>,
    pub read_at: Option<unsafe extern "C" fn(*mut std::ffi::c_void, c_int, u64, *mut std::ffi::c_void, usize) -> c_int>,
}

#[no_mangle]
pub unsafe extern "C" fn th_play_open_io(io: *const th_play_io, out: *mut *mut th_play) -> c_int {
    code((|| {
        let io = shared(io)?;
        let calls = Calls { ctx: io.ctx, size: io.size.ok_or(Error::InvalidArg)?, read_at: io.read_at.ok_or(Error::InvalidArg)? };
        let out = unique(out)?;
        *out = Box::into_raw(Box::new(th_play { recording: Recording::from_calls(calls)?, frame: None, filled: None }));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_kept_end(p: *const th_play, offset_out: *mut u64) -> c_int {
    code((|| {
        *unique(offset_out)? = shared(p)?.recording.kept_end();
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
pub unsafe extern "C" fn th_play_seek(p: *mut th_play, time_ns: u64, spread: bool) -> c_int {
    code((|| {
        let p = unique(p)?;
        p.frame = None;
        p.frame = Some(if spread { p.recording.seek_spread(time_ns, None)? } else { p.recording.seek(time_ns, None)? });
        Ok(())
    })())
}

/// Reads the file again when it has grown. Seek again afterwards.
#[no_mangle]
pub unsafe extern "C" fn th_play_refresh(p: *mut th_play) -> c_int {
    code((|| {
        let p = unique(p)?;
        p.frame = None;
        p.recording.refresh()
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

fn color(v: u32) -> Color {
    match v {
        0 => Color::default(),
        1..=256 => Color::indexed((v - 1) as u8),
        _ => Color { kind: crate::style::COLOR_RGB, value: v - 257 },
    }
}

/// One cell of a frame as a `th_state` cell. `before`: the cell to its left.
fn state_cell(p: &th_play, c: &[u32; 6], before: Option<&[u32; 6]>) -> Result<Cell> {
    let style = |c: &[u32; 6]| Style { flags: c[3] & 255, underline: (c[3] >> 8 & 7) as u8, fg: color(c[1]), bg: color(c[2]), underline_color: color(c[4]), hyperlink_id: 0 };
    let text = p.recording.text(c[L_GLYPH]).ok_or(Error::Corrupt)?;
    Ok(match (text.is_empty(), before) {
        (false, _) => Cell { role: crate::cell::ROLE_LEADING, width: if c[3] >> 12 & 3 == 2 { 2 } else { 1 }, meaningful: true, style: style(c), text: text.to_vec() },
        // The second half of a wide character carries the first half's style.
        (true, Some(b)) if b[3] >> 12 & 3 == 2 && b[L_GLYPH] != 0 => Cell::continuation(style(b)),
        _ => Cell { style: Style { bg: color(c[2]), ..Style::default() }, ..Cell::empty() },
    })
}

/// Puts the screen of the last seek into `out`, for code that draws a
/// `th_state`. The title is the recording's extra bytes. A second call
/// with the same `out` writes only the cells that changed.
#[no_mangle]
pub unsafe extern "C" fn th_play_fill_state(p: *mut th_play, out: *mut th_state) -> c_int {
    code((|| {
        let (p, key) = (unique(p)?, out as usize);
        let s = &mut unique(out)?.state;
        let f = p.frame.as_ref().ok_or(Error::NotFound)?;
        let shown = p.recording.shown().ok_or(Error::NotFound)?;
        let (rows, cols) = (u32::from(f.rows), u32::from(f.cols));
        let old = p.filled.take().filter(|o| o.0 == key && o.1 == shown && (o.2.rows, o.2.cols, o.2.active) == (f.rows, f.cols, f.active) && s.dims() == (cols, rows));
        if old.is_none() {
            s.resize(cols, rows)?;
            let meta = RowMeta { ending: ROW_SPATIAL, ..RowMeta::default() };
            for row in 0..rows {
                s.set_row_meta(f.active, row, &meta)?;
            }
        }
        s.set_active_buffer(f.active)?;
        let screen = &f.screens[usize::from(f.active)];
        for row in 0..f.rows {
            for col in 0..f.cols {
                let i = f.index(row, col);
                let (c, before) = (screen.cell(i), (col > 0).then(|| screen.cell(i - 1)));
                if let Some((_, _, was)) = &old {
                    let w = &was.screens[usize::from(f.active)];
                    if w.cell(i) == c && (col == 0 || Some(w.cell(i - 1)) == before) {
                        continue;
                    }
                }
                s.set_cell(f.active, u32::from(row), u32::from(col), &state_cell(p, &c, before.as_ref())?)?;
            }
        }
        let cursor = Cursor { row: u32::from(f.cursor.0), column: u32::from(f.cursor.1.min(f.cols - 1)), shape: f.cursor_flags >> 2 & 3, blink: f.cursor_flags & 2 != 0, visible: f.cursor_flags & 1 != 0, wrap_pending: false };
        s.set_cursor(f.active, &cursor)?;
        s.set_title(&f.extra)?;
        p.filled = Some((key, shown, f.clone()));
        Ok(())
    })())
}

/// A progress report: `ctx` as given, and how much is done, 0 to 99
/// percent, each call higher than the last.
pub type th_progress_fn = Option<unsafe extern "C" fn(ctx: *mut std::ffi::c_void, percent: u32)>;

/// As `th_play_export_html`, to an open file. The file stays open.
/// `progress`, when not null, is called with `ctx` as the export goes.
#[no_mangle]
#[allow(clippy::too_many_arguments)] // the C call's arguments
pub unsafe extern "C" fn th_play_export_html_fd(p: *mut th_play, archive: *mut th_reader, fd: c_int, title: *const c_char, theme: *const u8, from_ns: u64, to_ns: u64, level: c_int, crt: bool, cols: u16, progress: th_progress_fn, ctx: *mut std::ffi::c_void) -> c_int {
    use std::os::fd::FromRawFd;
    code((|| {
        let p = unique(p)?;
        if fd < 0 {
            return Err(Error::InvalidArg);
        }
        // The caller owns the descriptor: it must not close here.
        let file = std::mem::ManuallyDrop::new(std::fs::File::from_raw_fd(fd));
        let mut out = std::io::BufWriter::new(&*file);
        let report = |percent: u32| {
            if let Some(f) = progress {
                f(ctx, percent)
            }
        };
        export(p, archive, &mut out, title, theme, from_ns, to_ns, level, crt, cols, progress.is_some().then_some(&report as &dyn Fn(u32)))?;
        std::io::Write::flush(&mut out).map_err(|_| Error::Io)
    })())
}

/// `th_html_export_opts`: extended options for `th_play_export_html_opts_fd`.
#[repr(C)]
pub struct th_html_export_opts {
    pub initial_speed: f64,
    pub initial_font: u16,
    pub cols: u16,
    pub controls: u32,
    pub crt: bool,
    pub autoplay: bool,
    pub loop_playback: bool,
    pub agent_harness: bool,
    pub mouse_reporting: bool,
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn th_play_export_html_opts_fd(
    p: *mut th_play, archive: *mut th_reader, fd: c_int, title: *const c_char, theme: *const u8,
    from_ns: u64, to_ns: u64, level: c_int, opts: *const th_html_export_opts,
    progress: th_progress_fn, ctx: *mut std::ffi::c_void,
) -> c_int {
    use std::os::fd::FromRawFd;
    code((|| {
        let p = unique(p)?;
        let opts = shared(opts)?;
        if fd < 0 {
            return Err(Error::InvalidArg);
        }
        let file = std::mem::ManuallyDrop::new(std::fs::File::from_raw_fd(fd));
        let mut out = std::io::BufWriter::new(&*file);
        let report = |percent: u32| {
            if let Some(f) = progress {
                f(ctx, percent)
            }
        };
        let html_opts = HtmlOptions {
            initial_speed: opts.initial_speed,
            initial_font: Some(opts.initial_font),
            controls: opts.controls,
            autoplay: opts.autoplay,
            loop_playback: opts.loop_playback,
            agent_harness: opts.agent_harness,
            mouse_reporting: opts.mouse_reporting,
        };
        export_opts(
            p, archive, &mut out, title, theme, from_ns, to_ns, level, opts.crt, opts.cols,
            &html_opts, progress.is_some().then_some(&report as &dyn Fn(u32)),
        )?;
        std::io::Write::flush(&mut out).map_err(|_| Error::Io)
    })())
}

#[allow(clippy::too_many_arguments)] // the C call's arguments, passed on
unsafe fn export(p: &mut th_play, archive: *mut th_reader, out: &mut dyn std::io::Write, title: *const c_char, theme: *const u8, from_ns: u64, to_ns: u64, level: c_int, crt: bool, cols: u16, progress: Option<&dyn Fn(u32)>) -> Result<()> {
    export_opts(p, archive, out, title, theme, from_ns, to_ns, level, crt, cols, &HtmlOptions::default(), progress)
}

#[allow(clippy::too_many_arguments)]
unsafe fn export_opts(p: &mut th_play, archive: *mut th_reader, out: &mut dyn std::io::Write, title: *const c_char, theme: *const u8, from_ns: u64, to_ns: u64, level: c_int, crt: bool, cols: u16, opts: &HtmlOptions, progress: Option<&dyn Fn(u32)>) -> Result<()> {
    let title = if title.is_null() { "" } else { CStr::from_ptr(title).to_str().map_err(|_| Error::InvalidArg)? };
    let mut colors = Theme::default();
    if !theme.is_null() {
        let rgb = |i: usize| [0, 1, 2].map(|k| *theme.add(i * 3 + k));
        colors = Theme { foreground: rgb(0), background: rgb(1), palette: std::array::from_fn(|i| rgb(2 + i)) };
    }
    let what = Export { title, theme: &colors, range_ns: (from_ns != 0 || to_ns != 0).then_some((from_ns, to_ns)), level: (level >= 0).then_some(level), page: true, crt, cols: (cols > 0).then_some(cols), progress };
    match archive.as_mut() {
        Some(a) => p.recording.export_html_with_lines_options(&what, opts, &mut a.r, out),
        None => p.recording.export_html_with_options(&what, opts, out),
    }
}

/// Writes the recording as one HTML page. `archive`: the version 4 archive
/// of the same terminal, whose lines the page plays where the archive holds
/// lines of text, or null for screens only. `theme`: 774 bytes (the default
/// foreground, the default background, then 256 palette colors, each red,
/// green, blue), or null for the xterm palette. `from_ns == to_ns == 0`:
/// all of it. `level < 0`: keep the chunks as the file has them.
/// `crt`: true to open the page with the CRT view turned on. `cols`: terminal
/// width in columns when no screen chunks exist, or 0 for none.
#[no_mangle]
#[allow(clippy::too_many_arguments)] // the C call's arguments
pub unsafe extern "C" fn th_play_export_html(p: *mut th_play, archive: *mut th_reader, page: *const c_char, title: *const c_char, theme: *const u8, from_ns: u64, to_ns: u64, level: c_int, crt: bool, cols: u16) -> c_int {
    code((|| {
        let p = unique(p)?;
        let mut out = std::io::BufWriter::new(std::fs::File::create(path(page)?).map_err(|_| Error::Io)?);
        export(p, archive, &mut out, title, theme, from_ns, to_ns, level, crt, cols, None)?;
        std::io::Write::flush(&mut out).map_err(|_| Error::Io)
    })())
}
