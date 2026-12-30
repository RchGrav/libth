//! The displayed player stays usable while the worker prepares a new window.
use super::*;
use chunks::linked::ChunkList;
use std::path::PathBuf;

pub(super) enum Request {
    Open {
        root: PathBuf,
        run: u64,
        at: u64,
        rows: u16,
    },
    Seek(Box<Seek>),
}

pub(super) struct Seek {
    index: ChunkList,
    refresh: bool,
    root: PathBuf,
    path: PathBuf,
    through: u64,
    selected_end: Option<u64>,
    at: u64,
    rows: u16,
    cols: u16,
    up: u64,
}

// SAFETY: construction requires local_fork, which rejects callback-backed
// directories. All remaining fields are owned, including cached chunk Arcs.
unsafe impl Send for Seek {}

impl Request {
    pub(super) fn open(root: &Path, run: u64, at: u64, rows: u16) -> Self {
        Self::Open {
            root: root.into(),
            run,
            at,
            rows,
        }
    }

    pub(super) fn load(self, cancel: &AtomicBool) -> Result<Native> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        match self {
            Self::Open {
                root,
                run,
                at,
                rows,
            } => {
                let path = chunks::session(&root, (run != 0).then_some(run)).map_err(|_| {
                    if run == 0 {
                        Error::Io
                    } else {
                        Error::NotFound
                    }
                })?;
                let mut n =
                    Native::open_selected_view(&path, (at != 0).then_some(at), 1, rows, cancel)?;
                n.root = root;
                n.path = path;
                Ok(n)
            }
            Self::Seek(mut s) => {
                if s.refresh {
                    let files = ChunkList::open_session(&s.path).map_err(|_| Error::Io)?;
                    files.inherit_cache(&s.index);
                    s.index = files;
                }
                let end = s.index.at_time(s.at);
                let min = if s.up == 0 { 2 } else { 1 };
                let mut n = Native::decode_view(&s.index, end, min, s.rows, cancel)?;
                n.at = s.at;
                n.chunks = Some(s.index);
                n.window.through = s.through;
                n.root = s.root;
                n.path = s.path;
                n.selected_end = s.selected_end;
                if s.up != 0 {
                    let dims = Some((u32::from(s.rows), u32::from(s.cols)));
                    n.dims = dims;
                    let limit = n.older_to_row(s.up, dims, cancel)?;
                    n.player.scroll_up = s.up.min(limit) as usize;
                }
                Ok(n)
            }
        }
    }
}

#[cfg(test)]
impl Native {
    pub(crate) fn open_cancellable(root: &Path, run: u64, cancel: &AtomicBool) -> Result<Self> {
        Request::open(root, run, run, 0).load(cancel)
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_open_at(
    l: *mut th_play_loader,
    file: *const c_char,
    run: u64,
    at: u64,
    rows: u16,
) -> u64 {
    let (Some(loader), Ok(root)) = (l.as_ref(), path(file)) else {
        return 0;
    };
    loader.submit(Request::open(root, run, at, rows))
}

#[no_mangle]
pub unsafe extern "C" fn th_play_window_ready(
    p: *const th_play,
    at: u64,
    rows: u16,
    up: u64,
) -> bool {
    p.as_ref().is_some_and(|p| {
        p.0.resident(at, rows)
            && (up <= p.0.limit as u64 || p.0.window.first == 0 || p.0.player.spatial.alt_screen())
    })
}

#[no_mangle]
pub unsafe extern "C" fn th_play_target_time(p: *const th_play) -> u64 {
    p.as_ref().map_or(0, |p| p.0.at)
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_seek(
    l: *mut th_play_loader,
    p: *const th_play,
    at: u64,
    rows: u16,
    cols: u16,
    up: u64,
    refresh: bool,
) -> u64 {
    let (Some(loader), Some(p)) = (l.as_ref(), p.as_ref()) else {
        return 0;
    };
    let n = &p.0;
    let Some(list) = n.chunks.as_ref() else {
        return 0;
    };
    if refresh && !list.tail_changed(&n.path).unwrap_or(true) {
        return 0;
    }
    let Some(index) = list.local_fork() else {
        return 0;
    };
    let req = Request::Seek(Box::new(Seek {
        index,
        refresh,
        root: n.root.clone(),
        path: n.path.clone(),
        through: n.end(),
        selected_end: n.selected_end,
        at,
        rows,
        cols,
        up,
    }));
    if refresh {
        loader.submit(req)
    } else {
        loader.submit_coalesced(req)
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_take_any(
    l: *mut th_play_loader,
    out: *mut *mut th_play,
    status_out: *mut c_int,
    gen_out: *mut u64,
) -> c_int {
    let Some(loader) = l.as_ref() else {
        return 0;
    };
    let Some((gen, res)) = loader.take_or_preview() else {
        return 0;
    };
    if !gen_out.is_null() {
        *gen_out = gen;
    }
    match res {
        Ok(native) => {
            if !out.is_null() {
                *out = Box::into_raw(Box::new(th_play::pinot(native)));
            }
            if !status_out.is_null() {
                *status_out = 0;
            }
        }
        Err(e) => {
            if !out.is_null() {
                *out = std::ptr::null_mut();
            }
            if !status_out.is_null() {
                *status_out = e.code();
            }
        }
    }
    1
}
