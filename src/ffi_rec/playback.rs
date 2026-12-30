use super::native::Native;
use super::*;

/// Pinot-only opaque playback handle.
pub struct th_play(pub(crate) Box<Native>);

impl th_play {
    pub fn pinot(n: Box<Native>) -> Self {
        Self(n)
    }
    fn end(&self) -> u64 {
        self.0.end()
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_play_open(file: *const c_char, out: *mut *mut th_play) -> c_int {
    code((|| {
        let out = unique(out)?;
        let path = path(file)?;
        if !(path.is_dir()
            || crate::pinot::chunks::is_archive(path)
            || path.extension().is_some_and(|e| e == "pinot"))
        {
            return Err(Error::Unsupported);
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let native = Native::open_window(path, None, 1, &cancel)?;
        *out = Box::into_raw(Box::new(th_play::pinot(Box::new(native))));
        Ok(())
    })())
}

/// `th_play_io`: callbacks for reading a recording on another machine.
#[repr(C)]
pub struct th_play_io {
    pub ctx: *mut std::ffi::c_void,
    pub size: Option<unsafe extern "C" fn(*mut std::ffi::c_void, c_int, *mut u64) -> c_int>,
    pub read_at: Option<
        unsafe extern "C" fn(*mut std::ffi::c_void, c_int, u64, *mut std::ffi::c_void, usize) -> c_int,
    >,
}

#[no_mangle]
pub unsafe extern "C" fn th_play_kept_end(p: *const th_play, offset_out: *mut u64) -> c_int {
    code((|| {
        let _ = shared(p)?;
        *unique(offset_out)? = 0;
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
pub unsafe extern "C" fn th_play_range(
    p: *mut th_play,
    origin_ns_out: *mut u64,
    end_ns_out: *mut u64,
) -> c_int {
    code((|| {
        let p = unique(p)?;
        *unique(origin_ns_out)? = p.0.origin;
        *unique(end_ns_out)? = p.end();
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
            p.as_mut().map(|pl| pl.end())
        } else {
            None
        };
        let (window, _) = r.r.run_window(run, last)?;
        if let Some(player) = p.as_mut() {
            player.0.select(window)?;
        }
        *start = window.start_ns;
        *end = window.end_ns;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_set_shift(p: *mut th_play, shift: c_int) -> c_int {
    code((|| {
        let speed = i8::try_from(shift)
            .ok()
            .and_then(crate::pinot::Speed::from_shift)
            .ok_or(Error::InvalidArg)?;
        unique(p)?.0.player.speed = speed;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_seek(p: *mut th_play, time_ns: u64, spread: bool) -> c_int {
    code(unique(p).and_then(|p| p.0.seek(time_ns, spread)))
}

#[no_mangle]
pub unsafe extern "C" fn th_play_refresh(p: *mut th_play) -> c_int {
    code(unique(p).and_then(|p| p.0.refresh()))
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
        *unique(out)? = shared(p)?.0.info()?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_get_cell(
    p: *const th_play,
    row: u16,
    col: u16,
    out: *mut th_rec_cell,
) -> c_int {
    code((|| {
        *unique(out)? = shared(p)?.0.cell(row, col)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_fill_state(p: *mut th_play, out: *mut th_state) -> c_int {
    code(unique(p).and_then(|p| unique(out).and_then(|o| p.0.fill(&mut o.state, None))))
}

#[no_mangle]
pub unsafe extern "C" fn th_play_fill_view(
    p: *mut th_play,
    out: *mut th_state,
    rows: u32,
    cols: u32,
) -> c_int {
    code(unique(p).and_then(|p| unique(out).and_then(|o| p.0.fill(&mut o.state, Some((rows, cols))))))
}

#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_at(p: *mut th_play, at: u64) -> c_int {
    code((|| {
        unique(p)?.0.at = at;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_count(p: *mut th_play, rows_out: *mut u64) -> c_int {
    code((|| {
        *unique(rows_out)? = unique(p)?.0.exact_count(None)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_size(
    p: *mut th_play,
    rows: u32,
    cols: u32,
    count: *mut u64,
) -> c_int {
    code((|| {
        *unique(count)? = unique(p)?.0.exact_count(Some((rows, cols)))?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_scrollback_terminal(p: *const th_play) -> bool {
    shared(p).is_ok_and(|p| !p.0.player.spatial.alt_screen())
}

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
        p.0.scroll(s, scroll_up, rows, cols)
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_wheel(
    p: *mut th_play,
    _row: u16,
    _col: u16,
    delta: i32,
    changed: *mut bool,
) -> c_int {
    code((|| {
        *unique(changed)? = unique(p)?.0.wheel(delta)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_scrollbar(
    p: *const th_play,
    count: *mut u64,
    up: *mut u64,
) -> c_int {
    code((|| {
        let (n, offset) = shared(p)?.0.bar();
        *unique(count)? = n as u64;
        *unique(up)? = offset as u64;
        Ok(())
    })())
}
