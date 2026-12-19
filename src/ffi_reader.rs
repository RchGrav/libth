//! C interface for opening an archive and reconstructing a recorded screen.
#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)]

use std::ffi::c_int;

use crate::ffi::{code, shared, th_io, unique, HostIo};
use crate::reader::Reader;

pub struct th_reader {
    pub(crate) r: Reader<HostIo>,
}

// ---- the reader ------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn th_reader_open(out: *mut *mut th_reader, io: *const th_io) -> c_int {
    code((|| {
        let (out, io) = (unique(out)?, *shared(io)?);
        *out = Box::into_raw(Box::new(th_reader {
            r: Reader::open(HostIo::new(io)?)?,
        }));
        Ok(())
    })())
}

/// Looks again for the last commit: how a reader sees what a writer in
/// another process has added since.
#[no_mangle]
pub unsafe extern "C" fn th_reader_refresh(r: *mut th_reader) -> c_int {
    code((|| unique(r)?.r.refresh())())
}

#[no_mangle]
pub unsafe extern "C" fn th_reader_committed_end(
    r: *const th_reader,
    offset_out: *mut u64,
) -> c_int {
    code((|| {
        *unique(offset_out)? = shared(r)?.r.end;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_reader_close(r: *mut th_reader) {
    if !r.is_null() {
        drop(Box::from_raw(r));
    }
}

/// Start of the first run and latest run event. An empty file returns TH_ERR_NOT_FOUND.
#[no_mangle]
pub unsafe extern "C" fn th_reader_time_range(
    r: *const th_reader,
    first_ns_out: *mut u64,
    through_ns_out: *mut u64,
) -> c_int {
    code((|| {
        let r = shared(r)?;
        *unique(first_ns_out)? = r.r.run(1)?.start_ns;
        *unique(through_ns_out)? = r.r.committed_through_ns();
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_reader_run_count(r: *const th_reader, count_out: *mut u64) -> c_int {
    code((|| {
        *unique(count_out)? = shared(r)?.r.committed_run_count()?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_reader_run_range(
    r: *const th_reader,
    run: u64,
    first_ns_out: *mut u64,
    through_ns_out: *mut u64,
) -> c_int {
    code((|| {
        let r = shared(r)?;
        let run = r.r.run(run)?;
        *unique(first_ns_out)? = run.start_ns;
        *unique(through_ns_out)? = run.end_ns.min(r.r.committed_through_ns());
        Ok(())
    })())
}

/// The last launch has no matching exit event yet.
#[no_mangle]
pub unsafe extern "C" fn th_reader_running(r: *const th_reader) -> bool {
    shared(r).is_ok_and(|reader| {
        reader.r.committed_run_count().and_then(|id| reader.r.run(id))
            .is_ok_and(|run| run.end_ns == crate::gop::STILL_OPEN)
    })
}
