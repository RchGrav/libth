//! Enter displays the exact cut. Resume uses its location on the spread
//! playback clock, including beats divided between two representations.
use super::*;
use crate::BEAT_NS;

unsafe fn position(r: *mut th_reader, p: *mut th_play, h: Hit) -> Result<u64> {
    let reader = &mut unique(r)?.r;
    let beat = reader.beat_start(h.time)?;
    let fraction = if h.logical {
        reader.search_fraction(Cut {
            time_ns: h.time,
            ordinal: h.op,
        })?
    } else if h.op >= u64::MAX - 1 {
        return Ok(h.at);
    } else {
        let p = unique(p)?;
        p.playhead.seek_move(&mut p.recording, h.time, h.op as usize)?;
        p.playhead.search_fraction(&p.recording)?
    };
    let span = reader.span_at_or_before(h.at)?;
    let from = span.start_ns.max(beat);
    let to = span.end_ns.min(beat + BEAT_NS);
    if from >= to {
        return Ok(h.at);
    }
    Ok((from + ((to - from) as f64 * fraction).ceil() as u64).min(to - 1))
}

#[no_mangle]
pub unsafe extern "C" fn th_search_time(r: *mut th_reader, p: *mut th_play, h: Hit, first: u64, last: u64) -> u64 {
    position(r, p, h).unwrap_or(h.at).max(first).min(last)
}

#[no_mangle]
pub unsafe extern "C" fn th_search_line(r: *mut th_reader, line: u64, out: &mut Hit) -> c_int {
    code((|| {
        let v = unique(r)?.r.line_version(line, None)?;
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
    if h.logical {
        return code((|| {
            unique(out)?.state = unique(r)?.r.layout_by(
                0,
                0,
                w,
                height,
                Cut {
                    time_ns: h.time,
                    ordinal: h.op,
                },
            )?;
            Ok(())
        })());
    }
    let Ok(p) = unique(p) else { return -1 };
    let result = if h.op >= u64::MAX - 1 {
        p.playhead.seek(&mut p.recording, h.time, h.op == u64::MAX)
    } else {
        p.playhead.seek_move(&mut p.recording, h.time, h.op as usize)
    };
    if result.is_err() {
        return -1;
    }
    let saved = std::mem::take(&mut p.regions);
    p.filled = None;
    let status = th_play_fill_state(p, out);
    p.regions = saved;
    p.filled = None;
    status
}
