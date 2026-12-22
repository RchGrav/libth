use super::native::Native;
use super::*;
use crate::rec::viewport::Viewport;

/// The ABI exposes an opaque handle. Opening a Pinot recording never
/// constructs a legacy playhead or reconstructs a second history.
pub enum th_play {
    Pinot(Box<Native>),
    Stored(Box<Viewport>),
}

impl th_play {
    pub fn new(rec: Recording) -> Self {
        Self::Stored(Box::new(Viewport::new(rec)))
    }
    fn end(&mut self) -> Result<u64> {
        match self {
            Self::Pinot(n) => Ok(n.end()),
            Self::Stored(v) => v.recording.end_ns(),
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn th_play_open(file: *const c_char, out: *mut *mut th_play) -> c_int {
    code((|| {
        let out = unique(out)?;
        *out = Box::into_raw(Box::new({
            let path = path(file)?;
            if path.is_dir() || crate::pinot::chunks::is_archive(path) || path.extension().is_some_and(|e| e == "pinot") {
                th_play::Pinot(Box::new(Native::open(path)?))
            } else {
                th_play::new(Recording::open(path)?)
            }
        }));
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
        let calls = Calls {
            ctx: io.ctx,
            size: io.size.ok_or(Error::InvalidArg)?,
            read_at: io.read_at.ok_or(Error::InvalidArg)?,
        };
        let out = unique(out)?;
        *out = Box::into_raw(Box::new(th_play::new(Recording::from_calls(calls)?)));
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_kept_end(p: *const th_play, offset_out: *mut u64) -> c_int {
    code((|| {
        *unique(offset_out)? = match shared(p)? {
            th_play::Pinot(_) => 0,
            th_play::Stored(v) => v.recording.kept_end(),
        };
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
        *unique(origin_ns_out)? = match &*p {
            th_play::Pinot(n) => n.origin,
            th_play::Stored(v) => v.recording.origin_ns(),
        };
        *unique(end_ns_out)? = p.end()?;
        Ok(())
    })())
}

/// Select a single run for both halves of the native player.
#[no_mangle]
pub unsafe extern "C" fn th_play_select_run(
    r: *mut crate::ffi_reader::th_reader,
    p: *mut th_play,
    id: u64,
    start: *mut u64,
    end: *mut u64,
) -> c_int {
    code((|| {
        let (r, start, end) = (unique(r)?, unique(start)?, unique(end)?);
        let count = r.r.committed_run_count()?;
        let run = if id == 0 { count } else { id };
        if run == 0 || run > count {
            return Err(Error::NotFound);
        }
        let last = if run == count {
            p.as_mut().map(th_play::end).transpose()?
        } else {
            None
        };
        let (window, _) = r.r.run_window(run, last)?;
        if let Some(player) = p.as_mut() {
            match player {
                th_play::Stored(v) => v.select_run(window),
                th_play::Pinot(n) => n.select(window)?,
            }
        }
        *start = window.start_ns;
        *end = window.end_ns;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_set_shift(p: *mut th_play, shift: c_int) -> c_int {
    code((|| {
        let speed = i8::try_from(shift).ok().and_then(crate::pinot::Speed::from_shift).ok_or(Error::InvalidArg)?;
        if let th_play::Pinot(n) = unique(p)? {
            n.player.speed = speed;
        }
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_seek(p: *mut th_play, time_ns: u64, spread: bool) -> c_int {
    code((|| {
        let p = unique(p)?;
        let p = match p {
            th_play::Pinot(n) => return n.seek(time_ns, spread),
            th_play::Stored(v) => v,
        };
        p.playhead.seek_beat(&mut p.recording, time_ns, spread)?;
        Ok(())
    })())
}

/// Reads the file again when it has grown.
#[no_mangle]
pub unsafe extern "C" fn th_play_refresh(p: *mut th_play) -> c_int {
    code((|| {
        let p = unique(p)?;
        let p = match p {
            th_play::Pinot(n) => return n.refresh(),
            th_play::Stored(v) => v,
        };
        match p.recording.refresh_state()? {
            crate::rec::file::RefreshState::Unchanged => {}
            crate::rec::file::RefreshState::TailOnly { sealed_chunks } => {
                let stale_from = if sealed_chunks == 0 {
                    Some(0)
                } else {
                    p.recording
                        .chunks()
                        .get(sealed_chunks)
                        .map(|e| e.start_ns)
                        .or_else(|| p.recording.chunks().last().map(|e| e.start_ns.saturating_add(1)))
                };
                if p.playhead
                    .chunk_start()
                    .is_none_or(|s| stale_from.is_none_or(|lim| s >= lim))
                {
                    p.playhead.reset();
                }
                p.scrollback.refresh_tail(sealed_chunks, stale_from);
                p.history.refresh_tail(stale_from);
                p.filled = None;
            }
            crate::rec::file::RefreshState::Reloaded => {
                p.playhead.reset();
                p.scrollback.reset();
                p.history.refresh();
                p.filled = None;
            }
        }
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
        let p = match shared(p)? {
            th_play::Pinot(n) => {
                *unique(out)? = n.info()?;
                return Ok(());
            }
            th_play::Stored(v) => v,
        };
        let f = p.playhead.frame().ok_or(Error::NotFound)?;
        *unique(out)? = th_play_screen {
            rows: f.rows,
            cols: f.cols,
            cursor_row: f.cursor.0,
            cursor_col: f.cursor.1,
            cursor_flags: f.cursor_flags,
            alternate: f.active,
        };
        Ok(())
    })())
}

/// One cell of the screen in view. Its text is borrowed: good until the
/// next seek on `p`.
#[no_mangle]
pub unsafe extern "C" fn th_play_get_cell(p: *const th_play, row: u16, col: u16, out: *mut th_rec_cell) -> c_int {
    code((|| {
        let p = match shared(p)? {
            th_play::Pinot(n) => {
                *unique(out)? = n.cell(row, col)?;
                return Ok(());
            }
            th_play::Stored(v) => v,
        };
        let f = p.playhead.frame().ok_or(Error::NotFound)?;
        if row >= f.rows || col >= f.cols {
            return Err(Error::InvalidArg);
        }
        let c = f.screens[usize::from(f.active)].cell(f.index(row, col));
        let text = p.recording.text(c[L_GLYPH]).ok_or(Error::Corrupt)?;
        *unique(out)? = th_rec_cell {
            text: text.as_ptr(),
            text_len: text.len(),
            fg: c[1],
            bg: c[2],
            attr: c[3],
            underline_color: c[4],
            link: c[5],
        };
        Ok(())
    })())
}

/// Puts the screen of the last seek into `out`, for code that draws a
/// `th_state`. The title is the recording's extra bytes. A second call
/// with the same `out` writes only the cells that changed.
#[no_mangle]
pub unsafe extern "C" fn th_play_fill_state(p: *mut th_play, out: *mut th_state) -> c_int {
    code((|| match unique(p)? {
        th_play::Pinot(n) => n.fill(&mut unique(out)?.state, None),
        th_play::Stored(v) => v.fill(&mut unique(out)?.state, Some(out as usize)),
    })())
}

/// Project soft text to the viewer's width. Fixed screens retain their recorded geometry.
#[no_mangle]
pub unsafe extern "C" fn th_play_fill_view(p: *mut th_play, out: *mut th_state, rows: u32, cols: u32) -> c_int {
    code((|| match unique(p)? {
        th_play::Pinot(n) => n.fill(&mut unique(out)?.state, Some((rows, cols))),
        th_play::Stored(v) => v.fill_view(&mut unique(out)?.state, out as usize, rows, cols),
    })())
}

/// Select the last beat visible to scrollback. Zero selects the live tail.
#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_at(p: *mut th_play, at: u64) -> c_int {
    code((|| {
        match unique(p)? {
            th_play::Pinot(n) => n.at = at,
            th_play::Stored(v) => v.scrollback.select((at != 0).then_some(at)),
        }
        Ok(())
    })())
}

/// Number of spatially derived scrollback rows available to scroll upward
/// within the active application's launch boundary.
#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_count(p: *mut th_play, rows_out: *mut u64) -> c_int {
    code((|| {
        let p = unique(p)?;
        let p = match p {
            th_play::Pinot(n) => {
                *unique(rows_out)? = n.count(None)?;
                return Ok(());
            }
            th_play::Stored(v) => v,
        };
        p.scrollback.ensure_built(&mut p.recording, &mut p.playhead)?;
        *unique(rows_out)? = p.scrollback.evicted_count();
        Ok(())
    })())
}

/// Number of visual rows after reflow at the supplied pane size.
#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_size(p: *mut th_play, rows: u32, cols: u32, count: *mut u64) -> c_int {
    code((|| {
        let p = unique(p)?;
        let p = match p {
            th_play::Pinot(n) => {
                *unique(count)? = n.count(Some((rows, cols)))?;
                return Ok(());
            }
            th_play::Stored(v) => v,
        };
        *unique(count)? = p
            .scrollback
            .count_for_size(&mut p.recording, &mut p.playhead, rows, cols)?;
        Ok(())
    })())
}

/// Whether the last scrollback count or view selected terminal history.
#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_terminal(p: *const th_play) -> bool {
    shared(p).is_ok_and(|p| match p {th_play::Stored(v)=>v.scrollback.terminal(),th_play::Pinot(n)=>!n.player.spatial.alt_screen()})
}

/// Renders the active application screen scrolled upward by `scroll_up` rows
/// into `out`, preserving fixed headers and footers/input areas from the live screen.
#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_view(
    p: *mut th_play,
    scroll_up: u64,
    rows: u32,
    cols: u32,
    out: *mut th_state,
) -> c_int {
    code((|| {
        let p = unique(p)?;
        let s = &mut unique(out)?.state;
        let p = match p {
            th_play::Pinot(n) => return n.scroll(s, scroll_up, rows, cols),
            th_play::Stored(v) => v,
        };
        p.scrollback
            .fill_viewport(&mut p.recording, &mut p.playhead, scroll_up, rows, cols, s)
    })())
}

/// Scroll the region under a zero-based terminal cell in the last seek.
#[no_mangle]
pub unsafe extern "C" fn th_play_wheel(p: *mut th_play, row: u16, col: u16, delta: i32, changed: *mut bool) -> c_int {
    code((|| {
        let p = unique(p)?;
        let p = match p {
            th_play::Pinot(n) => {
                *unique(changed)? = n.wheel(delta)?;
                return Ok(());
            }
            th_play::Stored(v) => v,
        };
        *unique(changed)? = p.history.wheel(&mut p.recording, &p.playhead, row, col, delta)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_scrollbar(p: *const th_play, count: *mut u64, up: *mut u64) -> c_int {
    code((|| {
        let (n, offset) = match shared(p)? {
            th_play::Pinot(n) => n.bar(),
            th_play::Stored(v) => v.history.scrollbar(),
        };
        *unique(count)? = n as u64;
        *unique(up)? = offset as u64;
        Ok(())
    })())
}
