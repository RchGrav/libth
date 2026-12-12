//! C interface for opening an archive and reconstructing a recorded screen.
#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)]

use std::ffi::c_int;

use crate::ffi::{code, shared, th_io, th_state, unique, HostIo};
use crate::reader::{Reader, SeekTier};
use crate::state::State;
use crate::Error;

#[repr(C)]
pub struct th_seek_result {
    pub selected_time_ns: u64,
    pub run_id: u64,
    pub span_id: u64,
    pub representation: c_int,
    pub gop_index: u64,
    pub beat_index: u8,
    pub event_index: u32,
    pub is_live_uncommitted: bool,
}

pub struct th_reader {
    pub(crate) r: Reader<HostIo>,
    pub(crate) viewport: crate::played::LineViewport,
    /// Whether the last seek landed on a screen, which `th_get_state`
    /// lends: the reader's own working screen, not a copy (A16).
    at: bool,
    position: Option<u64>,
    fraction_ns: f64,
    /// The text of the glyphs last read, lent by `th_read_line_glyphs`.
    pub(crate) lent: Vec<u8>,
}

// ---- the reader ------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn th_reader_open(out: *mut *mut th_reader, io: *const th_io) -> c_int {
    code((|| {
        let (out, io) = (unique(out)?, *shared(io)?);
        *out = Box::into_raw(Box::new(th_reader {
            r: Reader::open(HostIo::new(io)?)?, at: false, position: None, fraction_ns: 0.0,
            lent: Vec::new(), viewport: Default::default(),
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
pub unsafe extern "C" fn th_reader_committed_end(r: *const th_reader, offset_out: *mut u64) -> c_int {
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

/// The moments the archive covers: when its first run began, and the moment
/// everything before which is in it. `TH_ERR_NOT_FOUND` for an archive with
/// no run. (Filled in: §17 has no call that says how long a recording is,
/// and a player cannot draw a position without it.)
#[no_mangle]
pub unsafe extern "C" fn th_reader_time_range(r: *const th_reader, first_ns_out: *mut u64, through_ns_out: *mut u64) -> c_int {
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
pub unsafe extern "C" fn th_reader_run_range(r: *const th_reader, run: u64, first_ns_out: *mut u64, through_ns_out: *mut u64) -> c_int {
    code((|| {
        let r = shared(r)?;
        let run = r.r.run(run)?;
        *unique(first_ns_out)? = run.start_ns;
        *unique(through_ns_out)? = run.end_ns.min(r.r.committed_through_ns());
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_seek_time(r: *mut th_reader, target_ns: u64, out: *mut th_seek_result) -> c_int {
    th_seek_time_tier(r, target_ns, 0, out)
}

#[no_mangle]
pub unsafe extern "C" fn th_seek_time_tier(r: *mut th_reader, target_ns: u64, tier: c_int, out: *mut th_seek_result) -> c_int {
    code((|| {
        let r = unique(r)?;
        let tier = match tier {
            0 => SeekTier::Journal,
            1 => SeekTier::Beat,
            2 => SeekTier::Anchor,
            _ => return Err(Error::InvalidArg),
        };
        let result = r.seek(target_ns, tier)?;
        r.fraction_ns = 0.0;
        if let Some(out) = out.as_mut() {
            *out = result;
        }
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_advance_playhead(r: *mut th_reader, wall_delta_ns: u64, rate: f64,
                                             hold: *mut bool, out: *mut th_seek_result) -> c_int {
    code((|| {
        if !rate.is_finite() {
            return Err(Error::InvalidArg);
        }
        let r = unique(r)?;
        let magnitude = rate.abs();
        let tier = if magnitude > 16.0 { SeekTier::Anchor }
                   else if magnitude > 2.0 { SeekTier::Beat } else { SeekTier::Journal };
        let start = r.r.run(1)?.start_ns;
        let end = r.r.committed_through_ns();
        if end < start {
            return Err(Error::Corrupt);
        }
        let position = r.position.unwrap_or(start).clamp(start, end);
        let delta = wall_delta_ns as f64 * rate + r.fraction_ns;
        let whole = delta.abs() as u64;
        let target = if delta < 0.0 { position.saturating_sub(whole).max(start) }
                     else { position.saturating_add(whole).min(end) };
        let result = r.seek(target, tier)?;
        r.fraction_ns = if (target == start && delta < 0.0) || (target == end && delta > 0.0) {
            0.0
        } else {
            delta.fract()
        };
        if let Some(hold) = hold.as_mut() {
            // The broker publishes synchronized updates as a single frame.
            *hold = false;
        }
        if let Some(out) = out.as_mut() {
            *out = result;
        }
        Ok(())
    })())
}

impl th_reader {
    fn seek(&mut self, target_ns: u64, tier: SeekTier) -> crate::Result<th_seek_result> {
        let (result, landed) = self.r.seek_with_recovery(target_ns, |reader, at| {
            let span = reader.span_at_or_before(at)?;
            let mut result = th_seek_result { selected_time_ns: at, run_id: span.run_id, span_id: span.span_id,
                                              representation: span.representation as c_int, gop_index: 0,
                                              beat_index: 0, event_index: 0, is_live_uncommitted: false };
            // Logical spans are laid out by the caller through th_layout_viewport.
            if span.representation == crate::gop::REPR_LOGICAL {
                return Ok((result, false));
            }
            let landing = reader.place(at.min(span.end_ns), tier)?;
            result.span_id = landing.span_id;
            result.gop_index = landing.gop_index.unwrap_or(0);
            result.beat_index = landing.beat as u8;
            result.event_index = landing.events_applied;
            Ok((result, true))
        })?;
        self.at = landed;
        self.position = Some(result.selected_time_ns);
        Ok(result)
    }
}

/// The screen the last seek landed on: the reader's own working screen,
/// lent, not copied (A16). It is good until the next call that changes `r`
/// (a seek, a refresh, a layout or an export), or until `r` is closed.
#[no_mangle]
pub unsafe extern "C" fn th_get_state(r: *const th_reader, state_out: *mut *const th_state) -> c_int {
    code((|| {
        let r = shared(r)?;
        let state = r.r.landed_screen().filter(|_| r.at).ok_or(Error::NotFound)?.0;
        // `th_state` is laid out as a `State` (`repr(transparent)`).
        *unique(state_out)? = (state as *const State).cast::<th_state>();
        Ok(())
    })())
}

/// Takes ownership of the output descriptor and writes a standalone archive
/// for a selected range into the empty, seekable file it refers to.
#[no_mangle]
pub unsafe extern "C" fn th_reader_export_range(
    r: *mut th_reader, fd: c_int, start: u64, end: u64,
    progress: Option<extern "C" fn(*mut std::ffi::c_void, u64)>, context: *mut std::ffi::c_void,
) -> c_int {
    use std::os::fd::FromRawFd;
    code((|| {
        if fd < 0 { return Err(Error::InvalidArg); }
        let file = std::fs::File::from_raw_fd(fd);
        crate::clip::export(&mut unique(r)?.r, file, start, end, |at| {
            if let Some(call) = progress { call(context, at); }
        })
    })())
}
