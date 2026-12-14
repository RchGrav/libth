//! §17: the C interface, `include/th.h`. This is what the C backmux links.
//!
//! It holds the part of §17 that is built: the state and its setters, the
//! writer for a screen recording, and the reader that seeks to a moment. The
//! header lists what §17 names and is not here yet. Nothing is declared that
//! does nothing.
//!
//! Every call returns a `th_status`. A null pointer where one is needed is
//! `TH_ERR_INVALID_ARG`, never a crash: the caller is C.

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)] // one rule for all of them: pointers are null or valid, as th.h says

use std::ffi::{c_char, c_int, c_void};

use crate::cell::{Cell, Cursor, RowMeta};
use crate::change::{diff_after_scroll, diff_with_scrolls};
use crate::io::Storage;
use crate::key::Key;
use crate::state::State;
use crate::style::{Color, Style};
use crate::txn::{Transaction, EVENT_VIEWPORT_RECONSTRUCT};
use crate::calls::Calls;
use crate::ffi_calls::Sink;
use crate::writer::{Writer, WriterConfig};
pub use crate::ffi_reader::*;
use crate::{Error, Result};

pub(crate) fn code(r: Result<()>) -> c_int {
    match r {
        Ok(()) => 0,
        Err(e) => e.code(),
    }
}

pub(crate) unsafe fn shared<'a, T>(p: *const T) -> Result<&'a T> {
    p.as_ref().ok_or(Error::InvalidArg)
}

pub(crate) unsafe fn unique<'a, T>(p: *mut T) -> Result<&'a mut T> {
    p.as_mut().ok_or(Error::InvalidArg)
}

/// `th_io`: where the host keeps the archive.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct th_io {
    pub ctx: *mut c_void,
    pub append: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut u64) -> c_int>,
    pub read_at: Option<unsafe extern "C" fn(*mut c_void, u64, *mut c_void, usize) -> c_int>,
    /// Optional: used once, when a writer reopens an archive after a crash.
    pub truncate: Option<unsafe extern "C" fn(*mut c_void, u64) -> c_int>,
    pub size: Option<unsafe extern "C" fn(*mut c_void, *mut u64) -> c_int>,
    pub flush: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub sync: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
}

/// The host's callbacks as the storage the library reads and writes.
pub(crate) struct HostIo(th_io);

impl HostIo {
    /// For a call log (A22): only `append` and `flush` are used.
    pub(crate) fn for_calls(io: th_io) -> Result<HostIo> {
        if io.append.is_some() && io.flush.is_some() {
            Ok(HostIo(io))
        } else {
            Err(Error::InvalidArg)
        }
    }

    pub(crate) fn new(io: th_io) -> Result<HostIo> {
        // truncate may be missing; the rest are needed by every archive.
        let whole = io.append.is_some() && io.read_at.is_some() && io.size.is_some() && io.flush.is_some() && io.sync.is_some();
        if whole {
            Ok(HostIo(io))
        } else {
            Err(Error::InvalidArg)
        }
    }
}

fn io_done(rc: c_int) -> Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(Error::Io)
    }
}

impl Storage for HostIo {
    fn append(&mut self, data: &[u8]) -> Result<u64> {
        let mut at = 0u64;
        io_done(unsafe { (self.0.append.unwrap())(self.0.ctx, data.as_ptr().cast(), data.len(), &mut at) })?;
        Ok(at)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        io_done(unsafe { (self.0.read_at.unwrap())(self.0.ctx, offset, buf.as_mut_ptr().cast(), buf.len()) })
    }

    fn truncate(&mut self, new_size: u64) -> Result<()> {
        let f = self.0.truncate.ok_or(Error::Unsupported)?;
        io_done(unsafe { f(self.0.ctx, new_size) })
    }

    fn size(&self) -> Result<u64> {
        let mut n = 0u64;
        io_done(unsafe { (self.0.size.unwrap())(self.0.ctx, &mut n) })?;
        Ok(n)
    }

    fn flush(&mut self) -> Result<()> {
        io_done(unsafe { (self.0.flush.unwrap())(self.0.ctx) })
    }

    fn sync(&mut self) -> Result<()> {
        io_done(unsafe { (self.0.sync.unwrap())(self.0.ctx) })
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct th_color {
    pub kind: u8,
    pub value: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct th_style {
    pub flags: u32,
    pub underline: u8,
    pub fg: th_color,
    pub bg: th_color,
    pub underline_color: th_color,
    pub hyperlink_id: u32,
}

#[repr(C)]
pub struct th_cell {
    pub role: u8,
    pub width: u8,
    pub meaningful: u8,
    pub style: th_style,
    pub utf8: *const c_char,
    pub utf8_len: u16,
}

#[repr(C)]
pub struct th_cursor {
    pub row: u32,
    pub column: u32,
    pub shape: u8,
    pub blink: u8,
    pub visible: u8,
    pub wrap_pending: u8,
}

#[repr(C)]
pub struct th_row_meta {
    pub logical_line_id: u64,
    pub start_glyph: u64,
    pub used_columns: u32,
    pub ending: u8,
}

#[repr(C)]
pub struct th_writer_cfg {
    pub session_id: [u8; 16],
    /// 0 is the library's default (3); otherwise 1 to 22.
    pub zstd_level: c_int,
}

/// The screen state owns the bytes lent by `th_state_get_cell`. Laid out as
/// a `State`, so a reader can lend its own screen as one (`th_get_state`).
#[repr(transparent)]
pub struct th_state {
    pub(crate) state: State,
}

impl th_state {
    /// Lend this state to a C reader for the duration of the borrow.
    pub fn borrow_state(state: &State) -> &Self {
        // th_state is a transparent wrapper around exactly one State.
        unsafe { &*std::ptr::from_ref(state).cast::<Self>() }
    }

    pub(crate) fn boxed(state: State) -> *mut th_state {
        Box::into_raw(Box::new(th_state { state }))
    }
}

pub struct th_writer {
    pub(crate) w: Sink,
}

pub(crate) unsafe fn bytes_of<'a>(p: *const c_char, len: usize) -> Result<&'a [u8]> {
    if len == 0 {
        return Ok(&[]);
    }
    Ok(std::slice::from_raw_parts(shared(p.cast::<u8>())? as *const u8, len))
}

pub(crate) fn style_in(st: &th_style) -> Style {
    Style { flags: st.flags, underline: st.underline, fg: color_in(st.fg), bg: color_in(st.bg), underline_color: color_in(st.underline_color), hyperlink_id: st.hyperlink_id }
}

pub(crate) fn style_out(st: &Style) -> th_style {
    th_style { flags: st.flags, underline: st.underline, fg: color_out(st.fg), bg: color_out(st.bg), underline_color: color_out(st.underline_color), hyperlink_id: st.hyperlink_id }
}

fn color_in(c: th_color) -> Color {
    Color { kind: c.kind, value: c.value }
}

fn color_out(c: Color) -> th_color {
    th_color { kind: c.kind, value: c.value }
}

// ---- the state -------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn th_state_create(out: *mut *mut th_state, cols: u32, rows: u32) -> c_int {
    code((|| {
        *unique(out)? = th_state::boxed(State::new(cols, rows)?);
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_destroy(s: *mut th_state) {
    if !s.is_null() {
        drop(Box::from_raw(s));
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_state_clone(src: *const th_state, out: *mut *mut th_state) -> c_int {
    code((|| {
        *unique(out)? = th_state::boxed(shared(src)?.state.clone());
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_get_dims(s: *const th_state, cols_out: *mut u32, rows_out: *mut u32) -> c_int {
    code((|| {
        (*unique(cols_out)?, *unique(rows_out)?) = shared(s)?.state.dims();
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_get_active_buffer(s: *const th_state, buf_out: *mut u8) -> c_int {
    code((|| {
        *unique(buf_out)? = shared(s)?.state.active_buffer();
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_get_cursor(s: *const th_state, buf: u8, out: *mut th_cursor) -> c_int {
    code((|| {
        let c = shared(s)?.state.cursor(buf)?;
        *unique(out)? = th_cursor { row: c.row, column: c.column, shape: c.shape, blink: c.blink as u8, visible: c.visible as u8, wrap_pending: c.wrap_pending as u8 };
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_get_cell(s: *const th_state, buf: u8, row: u32, col: u32, out: *mut th_cell) -> c_int {
    code((|| {
        let (s, out) = (shared(s)?, unique(out)?);
        let cell = s.state.cell(buf, row, col)?;
        let utf8 = if cell.text.is_empty() {
            std::ptr::null()
        } else {
            let bytes = s.state.get(&Key::cell(buf, row, col)).ok_or(Error::Corrupt)?;
            bytes[Cell::LEN - 4..].as_ptr().cast()
        };
        *out = th_cell { role: cell.role, width: cell.width, meaningful: cell.meaningful as u8,
                         style: style_out(&cell.style), utf8, utf8_len: cell.text.len() as u16 };
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_get_row_meta(s: *const th_state, buf: u8, row: u32, out: *mut th_row_meta) -> c_int {
    code((|| {
        let m = shared(s)?.state.row_meta(buf, row)?;
        *unique(out)? = th_row_meta { logical_line_id: m.logical_line_id, start_glyph: m.start_glyph, used_columns: m.used_columns, ending: m.ending };
        Ok(())
    })())
}

// The setters. §17 as written has none (amendment A5.1): a C host could not
// build the states it compares.

#[no_mangle]
pub unsafe extern "C" fn th_state_set_cell(s: *mut th_state, buf: u8, row: u32, col: u32, cell: *const th_cell) -> c_int {
    code((|| {
        let c = shared(cell)?;
        let text = bytes_of(c.utf8, c.utf8_len as usize)?.to_vec();
        let st = c.style;
        let style = Style { flags: st.flags, underline: st.underline, fg: color_in(st.fg), bg: color_in(st.bg), underline_color: color_in(st.underline_color), hyperlink_id: st.hyperlink_id };
        if c.meaningful > 1 {
            return Err(Error::InvalidArg);
        }
        let cell = Cell { role: c.role, width: c.width, meaningful: c.meaningful == 1, style, text };
        unique(s)?.state.set_cell(buf, row, col, &cell)
    })())
}

/// What kind of row this is. A host recording a screen marks every row
/// `TH_ROW_SPATIAL`: on such a row an erased cell and a plain space are one
/// value (§5.7), so a program that clears a line and one that writes spaces
/// over it record the same thing.
#[no_mangle]
pub unsafe extern "C" fn th_state_set_row_meta(s: *mut th_state, buf: u8, row: u32, meta: *const th_row_meta) -> c_int {
    code((|| {
        let (s, m) = (unique(s)?, shared(meta)?);
        s.state.set_row_meta(buf, row, &RowMeta { logical_line_id: m.logical_line_id, start_glyph: m.start_glyph, used_columns: m.used_columns, ending: m.ending })
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_set_cursor(s: *mut th_state, buf: u8, cursor: *const th_cursor) -> c_int {
    code((|| {
        let (s, c) = (unique(s)?, shared(cursor)?);
        if c.blink > 1 || c.visible > 1 || c.wrap_pending > 1 {
            return Err(Error::InvalidArg);
        }
        s.state.set_cursor(buf, &Cursor { row: c.row, column: c.column, shape: c.shape, blink: c.blink == 1, visible: c.visible == 1, wrap_pending: c.wrap_pending == 1 })
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_set_active_buffer(s: *mut th_state, buf: u8) -> c_int {
    code((|| unique(s)?.state.set_active_buffer(buf))())
}

#[no_mangle]
pub unsafe extern "C" fn th_state_set_title(s: *mut th_state, title: *const c_char, len: usize) -> c_int {
    code((|| {
        let s = unique(s)?;
        let bytes = if len == 0 { &[][..] } else { std::slice::from_raw_parts(shared(title.cast::<u8>())? as *const u8, len) };
        s.state.set_title(bytes)
    })())
}

/// Both buffers take the new size: what falls outside is dropped, what is
/// new is empty.
#[no_mangle]
pub unsafe extern "C" fn th_state_resize(s: *mut th_state, cols: u32, rows: u32) -> c_int {
    code((|| unique(s)?.state.resize(cols, rows))())
}

// ---- the writer ------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn th_writer_open(out: *mut *mut th_writer, io: *const th_io, cfg: *const th_writer_cfg) -> c_int {
    code((|| {
        let (out, io) = (unique(out)?, *shared(io)?);
        let mut config = WriterConfig::default();
        if let Some(c) = cfg.as_ref() {
            config.session_id = c.session_id;
            match c.zstd_level {
                0 => {}
                1..=22 => config.zstd_level = c.zstd_level,
                _ => return Err(Error::InvalidArg),
            }
        }
        *out = Box::into_raw(Box::new(th_writer { w: Sink::Archive(Writer::open(HostIo::new(io)?, config)?) }));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_set_keyframe_seconds(w: *mut th_writer, seconds: u32) -> c_int {
    code(unique(w).and_then(|w| w.w.archive()?.set_keyframe_seconds(seconds)))
}

#[no_mangle]
pub unsafe extern "C" fn th_begin_run(w: *mut th_writer, time_ns: u64, transport: c_int, term_model: *const c_char, term_model_len: usize, run_id_out: *mut u64) -> c_int {
    code((|| {
        let w = unique(w)?;
        let model = if term_model_len == 0 { &[][..] } else { std::slice::from_raw_parts(shared(term_model.cast::<u8>())? as *const u8, term_model_len) };
        let transport = u8::try_from(transport).map_err(|_| Error::InvalidArg)?;
        let id = w.w.begin_run(time_ns, transport, model)?;
        if let Some(out) = run_id_out.as_mut() {
            *out = id;
        }
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_begin_spatial_span(w: *mut th_writer, time_ns: u64, initial: *const th_state, span_id_out: *mut u64) -> c_int {
    code((|| {
        let (w, initial) = (unique(w)?, shared(initial)?);
        let id = w.w.begin_spatial_span(time_ns, initial.state.clone())?;
        if let Some(out) = span_id_out.as_mut() {
            *out = id;
        }
        Ok(())
    })())
}

/// Records what differs between `before` and `after` as one transaction.
/// When nothing differs, nothing is recorded.
///
/// `before` may be null, and then it is the screen the writer has: what the
/// open span holds after everything recorded so far. Why (filled in; §17
/// takes two states): a host that hands over both must copy the whole screen
/// for every recording. With the writer's own state as the
/// before, the host keeps one state and changes only the cells that changed.
#[no_mangle]
pub unsafe extern "C" fn th_diff_states(before: *const th_state, after: *const th_state, event_kind: u8, w: *mut th_writer, time_ns: u64) -> c_int {
    code((|| {
        let (after, w) = (shared(after)?, unique(w)?);
        if event_kind > EVENT_VIEWPORT_RECONSTRUCT {
            return Err(Error::InvalidArg);
        }
        let changes = match before.as_ref() {
            Some(b) => diff_with_scrolls(&b.state, &after.state),
            None => diff_with_scrolls(w.w.archive_ref()?.state().ok_or(Error::InvalidArg)?, &after.state),
        };
        if changes.is_empty() {
            return Ok(());
        }
        w.w.archive()?.record_transaction(time_ns, &Transaction { event_kind, changes, effects: Vec::new() })
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_record_scroll(w: *mut th_writer, after: *const th_state, time_ns: u64,
                                            source: u32, dest: u32, count: u32) -> c_int {
    code((|| {
        let (w, after) = (unique(w)?, shared(after)?);
        let prior = w.w.archive_ref()?.state().ok_or(Error::InvalidArg)?;
        let changes = diff_after_scroll(prior, &after.state, source, dest, count);
        if changes.is_empty() {
            return Ok(());
        }
        w.w.archive()?.record_transaction(time_ns, &Transaction { changes, ..Transaction::default() })
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_advance_time(w: *mut th_writer, time_ns: u64) -> c_int {
    code((|| unique(w)?.w.advance_time(time_ns))())
}

#[no_mangle]
pub unsafe extern "C" fn th_publish_idle_time(w: *mut th_writer, time_ns: u64) -> c_int {
    code((|| unique(w)?.w.publish_idle_time(time_ns))())
}

#[no_mangle]
pub unsafe extern "C" fn th_end_span(w: *mut th_writer, time_ns: u64) -> c_int {
    code((|| unique(w)?.w.end_span(time_ns))())
}

#[no_mangle]
pub unsafe extern "C" fn th_end_run(w: *mut th_writer, time_ns: u64, exit_kind: c_int, exit_value: i32) -> c_int {
    code((|| {
        let kind = u8::try_from(exit_kind).map_err(|_| Error::InvalidArg)?;
        unique(w)?.w.end_run(time_ns, kind, exit_value)
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_commit(w: *mut th_writer) -> c_int {
    code((|| unique(w)?.w.commit())())
}

#[no_mangle]
pub unsafe extern "C" fn th_sync(w: *mut th_writer) -> c_int {
    code((|| unique(w)?.w.archive()?.sync())())
}

/// Commits and lets the writer go. The host ends the span and the run
/// first; what is still open is left open in the archive, as after a crash.
#[no_mangle]
pub unsafe extern "C" fn th_writer_close(w: *mut th_writer) -> c_int {
    if w.is_null() {
        return Error::InvalidArg.code();
    }
    let mut w = Box::from_raw(w);
    code(w.w.commit())
}
