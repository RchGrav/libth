//! C access to the same occurrence and playback position as the Rust API.
use super::*;
use crate::search::landing::{logical_frame, position, spatial_frame};

#[no_mangle]
pub unsafe extern "C" fn th_search_time(
    r: *mut th_reader,
    p: *mut th_play,
    h: Hit,
    first: u64,
    last: u64,
) -> u64 {
    let Ok(reader) = unique(r) else {
        return h.at.max(first).min(last);
    };
    position(&mut reader.r, p.as_mut(), h)
        .unwrap_or(h.at)
        .max(first)
        .min(last)
}

#[no_mangle]
pub unsafe extern "C" fn th_search_line(r: *mut th_reader, line: u64, out: &mut Hit) -> c_int {
    code((|| {
        let reader = unique(r)?;
        let v = reader.r.line_version(line, None)?;
        if reader.viewport.window.is_some_and(|w| w.id != v.run_id || !w.contains(v.observed_ns)) {
            return Err(crate::Error::NotFound);
        }
        *out = Hit {
            at: v.observed_ns,
            time: v.observed_ns,
            op: v.ordinal,
            line,
            logical: true,
        };
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_search_frame(
    h: Hit,
    r: *mut th_reader,
    p: *mut th_play,
    out: *mut th_state,
    w: u32,
    height: u32,
) -> c_int {
    code((|| {
        let state = &mut unique(out)?.state;
        let reader = unique(r)?;
        if let Some(run) = reader.viewport.window {
            if !run.contains(h.time) || !run.contains(h.at) { return Err(crate::Error::NotFound); }
            h.validate_run(&mut reader.r, run.id)?;
            if h.logical {
                let cut = crate::played::Cut { time_ns: h.time, ordinal: h.op };
                *state = reader.r.layout_run_by(run.id, w, height, cut)?;
                return Ok(());
            }
        }
        if h.logical {
            *state = logical_frame(h, &mut reader.r, w, height)?;
        } else {
            spatial_frame(h, unique(p)?, state)?;
        }
        Ok(())
    })())
}
