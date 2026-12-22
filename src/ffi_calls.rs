//! The C interface for a writer that records its calls (A22, `th.h`), and
//! the dispatch that lets every writer call take either kind of writer.

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)] // th.h: pointers are null or valid

use std::ffi::c_int;

use crate::calls::{CallLog, Calls, Replay};
use crate::ffi::{code, shared, th_io, th_writer, unique, HostIo};
use crate::Result;

/// What a `th_writer` writes to: an archive, or a log of its calls.
#[allow(clippy::large_enum_variant)] // the th_writer that holds it is on the heap already
pub(crate) enum Sink {
    Calls(CallLog<HostIo>),
    Runs(crate::lifetimes::Runs<HostIo>),
}

macro_rules! both {
    ($sink:expr, $w:ident => $call:expr) => {
        match $sink {
            Sink::Calls($w) => $call,
            Sink::Runs($w) => $call,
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
    fn advance_time(&mut self, at: u64) -> Result<()> {
        both!(self, w => w.advance_time(at))
    }
    fn commit(&mut self) -> Result<()> {
        both!(self, w => w.commit())
    }
}

pub struct th_calls(Replay);

#[no_mangle]
pub unsafe extern "C" fn th_writer_open_calls(out: *mut *mut th_writer, io: *const th_io) -> c_int {
    code((|| {
        let (out, io) = (unique(out)?, *shared(io)?);
        *out = Box::into_raw(Box::new(th_writer {
            w: Sink::Calls(CallLog::new(HostIo::for_calls(io)?)),
        }));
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
pub unsafe extern "C" fn th_calls_apply(
    c: *mut th_calls,
    w: *mut th_writer,
    bytes: *const u8,
    len: usize,
    used_out: *mut usize,
) -> c_int {
    code((|| {
        let (c, w, used) = (unique(c)?, unique(w)?, unique(used_out)?);
        let given = if len == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(shared(bytes)? as *const u8, len)
        };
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

#[no_mangle]
pub unsafe extern "C" fn th_runs_open(out: *mut *mut th_writer, io: *const th_io) -> c_int {
    code((|| {
        let (out, io) = (unique(out)?, *shared(io)?);
        let runs = crate::lifetimes::Runs::open(HostIo::new(io)?)?;
        *out = Box::into_raw(Box::new(th_writer {
            w: Sink::Runs(runs),
        }));
        Ok(())
    })())
}

#[no_mangle]
pub extern "C" fn th_rec_palette(r: u8, g: u8, b: u8) -> u32 {
    crate::rec::color_rgb(r, g, b)
}

#[no_mangle]
pub unsafe extern "C" fn th_runs_resume(w:*mut th_writer)->c_int {
    code((||match &mut unique(w)?.w {
        Sink::Runs(r)=>r.resume(),
        _=>Err(crate::Error::InvalidArg),
    })())
}
