//! The C interface for a writer that records its calls (A22, `th.h`), and
//! the dispatch that lets every writer call take either kind of writer.

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)] // th.h: pointers are null or valid

use std::ffi::c_int;

use crate::calls::{CallLog, Calls, Replay};
use crate::ffi::{code, shared, th_io, th_writer, unique, HostIo};
use crate::lines::THEME_LEN;
use crate::state::State;
use crate::text::GlyphRef;
use crate::writer::Writer;
use crate::{Error, Result};

/// What a `th_writer` writes to: an archive, or a log of its calls.
#[allow(clippy::large_enum_variant)] // the th_writer that holds it is on the heap already
pub(crate) enum Sink {
    Archive(Writer<HostIo>),
    Calls(CallLog<HostIo>),
}

impl Sink {
    /// The archive's writer, for a call that a call log does not take.
    pub(crate) fn archive(&mut self) -> Result<&mut Writer<HostIo>> {
        match self {
            Sink::Archive(w) => Ok(w),
            Sink::Calls(_) => Err(Error::Unsupported),
        }
    }

    pub(crate) fn archive_ref(&self) -> Result<&Writer<HostIo>> {
        match self {
            Sink::Archive(w) => Ok(w),
            Sink::Calls(_) => Err(Error::Unsupported),
        }
    }
}

macro_rules! both {
    ($sink:expr, $w:ident => $call:expr) => {
        match $sink {
            Sink::Archive($w) => $call,
            Sink::Calls($w) => $call,
        }
    };
}

impl Calls for Sink {
    fn begin_run(&mut self, time_ns: u64, transport: u8, terminal_model: &[u8]) -> Result<u64> {
        both!(self, w => w.begin_run(time_ns, transport, terminal_model))
    }
    fn end_run(&mut self, time_ns: u64, exit_kind: u8, exit_value: i32) -> Result<()> {
        both!(self, w => w.end_run(time_ns, exit_kind, exit_value))
    }
    fn begin_spatial_span(&mut self, time_ns: u64, initial: State) -> Result<u64> {
        both!(self, w => w.begin_spatial_span(time_ns, initial))
    }
    fn begin_logical_span(&mut self, time_ns: u64) -> Result<u64> {
        both!(self, w => w.begin_logical_span(time_ns))
    }
    fn end_span(&mut self, time_ns: u64) -> Result<()> {
        both!(self, w => w.end_span(time_ns))
    }
    fn advance_time(&mut self, time_ns: u64) -> Result<()> {
        both!(self, w => w.advance_time(time_ns))
    }
    fn publish_idle_time(&mut self, time_ns: u64) -> Result<()> {
        both!(self, w => w.publish_idle_time(time_ns))
    }
    fn commit(&mut self) -> Result<()> {
        both!(self, w => w.commit())
    }
    fn register_theme(&mut self, theme: &[u8; THEME_LEN]) -> Result<u32> {
        both!(self, w => w.register_theme(theme))
    }
    fn register_hyperlink(&mut self, id_param: &[u8], uri: &[u8]) -> Result<u32> {
        both!(self, w => w.register_hyperlink(id_param, uri))
    }
    fn begin_line(&mut self, time_ns: u64, source: u8) -> Result<u64> {
        both!(self, w => w.begin_line(time_ns, source))
    }
    fn edit_line(&mut self, time_ns: u64, line_id: u64, start: u64, removed: u64, inserted: &[GlyphRef], theme_id: u32, cursor_glyph: u64) -> Result<()> {
        both!(self, w => w.edit_line(time_ns, line_id, start, removed, inserted, theme_id, cursor_glyph))
    }
    fn keep_line(&mut self, line_id: u64) -> Result<()> {
        both!(self, w => w.keep_line(line_id))
    }
    fn end_line(&mut self, time_ns: u64, line_id: u64, ending: u8) -> Result<()> {
        both!(self, w => w.end_line(time_ns, line_id, ending))
    }
}

/// Replays a call log on a writer.
pub struct th_calls(Replay);

#[no_mangle]
pub unsafe extern "C" fn th_writer_open_calls(out: *mut *mut th_writer, io: *const th_io) -> c_int {
    code((|| {
        let (out, io) = (unique(out)?, *shared(io)?);
        *out = Box::into_raw(Box::new(th_writer { w: Sink::Calls(CallLog::new(HostIo::for_calls(io)?)) }));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_calls_open(out: *mut *mut th_calls) -> c_int {
    code((|| {
        *unique(out)? = Box::into_raw(Box::new(th_calls(Replay::new())));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_calls_apply(c: *mut th_calls, w: *mut th_writer, bytes: *const u8, len: usize, used_out: *mut usize) -> c_int {
    code((|| {
        let (c, w, used) = (unique(c)?, unique(w)?, unique(used_out)?);
        let given = if len == 0 { &[][..] } else { std::slice::from_raw_parts(shared(bytes)? as *const u8, len) };
        *used = 0;
        *used = c.0.apply(&mut w.w, given)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_calls_close(c: *mut th_calls) {
    if !c.is_null() {
        drop(Box::from_raw(c));
    }
}
