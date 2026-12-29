//! Cancellable single-slot async loader for local Pinot playback/scrollback.
//! Owns one background worker thread and a non-blocking Unix wake pipe so the
//! compositor wait loop wakes immediately on load completion with zero polling.
use super::native::Native;
use super::playback::th_play;
use super::*;
use crate::pinot::{chunks, BEAT_NS};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex, MutexGuard,
};
use std::thread::{self, JoinHandle};

impl Native {
    pub(super) fn open_cancellable(
        root_path: &Path,
        run_start_ns: u64,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let root = root_path.to_owned();
        let target = if run_start_ns != 0 && root_path.is_dir() {
            chunks::session(root_path, Some(run_start_ns)).map_err(|_| Error::NotFound)?
        } else {
            chunks::session(root_path, None).map_err(|_| Error::Io)?
        };
        let mut n = if target.is_dir() {
            let list = chunks::linked::ChunkList::open(&target).map_err(|_| Error::Io)?;
            let (archive, origin, tail) = chunks::linked::receive_with_cancel(
                |at, b| list.read(at, b).map_err(|_| Error::Io),
                list.size,
                Some(&target),
                cancel,
            )?;
            let mut n = Self::from_archive(archive, list.data_bytes(), origin)?;
            n.generation = list.generation;
            n.tail = Some(Box::new(tail));
            n
        } else {
            let (archive, size, origin) =
                chunks::open_timed_with_cancel(&target, cancel).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::Interrupted {
                        Error::Cancelled
                    } else if e.kind() == std::io::ErrorKind::Unsupported {
                        Error::Unsupported
                    } else {
                        Error::Corrupt
                    }
                })?;
            Self::from_archive(archive, size, origin)?
        };
        n.root = root;
        n.path = target;
        Ok(n)
    }

    /// Fast O(delta) incremental tail refresh only. Returns `Ok(true)` when
    /// unchanged or incrementally updated, or `Ok(false)` when a full reload
    /// is required (which callers offload to `th_play_loader`).
    pub(super) fn refresh_incremental(&mut self) -> Result<bool> {
        let list = if self.link.is_none() && self.path.is_dir() {
            Some(chunks::linked::ChunkList::open(&self.path).map_err(|_| Error::Io)?)
        } else {
            None
        };
        let generation = list.as_ref().map_or(0, |l| l.generation);
        let size = if let Some(calls) = self.link {
            let mut n = 0;
            if unsafe { (calls.size)(calls.ctx, 1, &mut n) } != 0 {
                return Err(Error::Io);
            }
            n
        } else if let Some(files) = &list {
            files.data_bytes()
        } else {
            self.path.metadata().map_err(|_| Error::Io)?.len()
        };
        if size > self.size {
            if let Some(t) = self.tail.as_mut() {
                let first = self.player.archive.total_beats;
                let prev_undo = self.player.archive.undo.byte_len();
                let end = list.as_ref().map_or(size, |l| l.size);
                let result = if let Some(c) = self.link {
                    t.refresh(&mut self.player, end, chunks::linked::reader(c))
                } else if let Some(files) = list {
                    t.refresh(&mut self.player, end, |at, b| {
                        files.read(at, b).map_err(|_| Error::Io)
                    })
                } else {
                    Err(Error::Corrupt)
                };
                if result.is_ok() {
                    self.size = size;
                    self.generation = generation;
                    let undo_grew = self.player.archive.undo.byte_len() != prev_undo;
                    self.mouse.extend_from_archive(&self.player.archive, first);
                    if let Some((time, spread)) = self.position {
                        if undo_grew
                            || time >= self.origin.saturating_add(first.saturating_mul(BEAT_NS))
                        {
                            self.position = None;
                            self.seek(time, spread)?;
                        }
                    }
                    return Ok(true);
                }
                // Keep `self.tail` intact on failure so a cancelled/failed reload
                // does not permanently disable O(delta) incremental refreshes.
            }
        }
        Ok(self.size == size && self.generation == generation)
    }
}

struct LoadJob {
    gen: u64,
    path: PathBuf,
    run_start_ns: u64,
    cancel: Arc<AtomicBool>,
}

/// Wrapper for a locally opened `Native` (`link.is_none()`, holding no borrowed
/// FFI callback pointers), safe to transfer from the loader thread to the caller.
struct LocalNative(Box<Native>);
// SAFETY: `Native::open_cancellable` always initializes `link: None`; all other
// fields are owned Rust values (`PinotPlayer`, `PathBuf`, `Tail`, etc.).
unsafe impl Send for LocalNative {}

struct LoadResult {
    gen: u64,
    result: Result<LocalNative>,
}

struct LoaderState {
    latest_gen: u64,
    pending: Option<LoadJob>,
    active_cancel: Option<Arc<AtomicBool>>,
    in_flight: bool,
    done: Option<LoadResult>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<LoaderState>,
    cv: Condvar,
    wake_w: OwnedFd,
}

impl Shared {
    fn signal(&self) {
        let b = [1u8; 1];
        loop {
            let n = unsafe { libc::write(self.wake_w.as_raw_fd(), b.as_ptr().cast(), 1) };
            if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
    }
}

fn lock_state(m: &Mutex<LoaderState>) -> MutexGuard<'_, LoaderState> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opaque single-slot cancellable async Pinot loader.
pub struct th_play_loader {
    wake_r: OwnedFd,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

fn make_nonblock_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        unsafe {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            if fl >= 0 {
                let _ = libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
            }
            let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn drain_fd(fd: i32) {
    let mut buf = [0u8; 64];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            continue;
        }
        if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break;
    }
}

pub(crate) fn run_job_guarded<F>(f: F) -> Result<Box<Native>>
where
    F: FnOnce() -> Result<Native>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(n)) => Ok(Box::new(n)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(Error::Corrupt),
    }
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut st = lock_state(&shared.state);
            loop {
                if st.shutdown {
                    return;
                }
                if let Some(job) = st.pending.take() {
                    st.active_cancel = Some(Arc::clone(&job.cancel));
                    st.in_flight = true;
                    break job;
                }
                st = shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let res = run_job_guarded(|| {
            Native::open_cancellable(&job.path, job.run_start_ns, &job.cancel)
        })
        .map(|n| {
            debug_assert!(n.link.is_none());
            LocalNative(n)
        });
        let mut st = lock_state(&shared.state);
        st.active_cancel = None;
        st.in_flight = false;
        if !st.shutdown && job.gen == st.latest_gen && !job.cancel.load(Ordering::Relaxed) {
            st.done = Some(LoadResult {
                gen: job.gen,
                result: res,
            });
            drop(st);
            shared.signal();
        }
    }
}

impl th_play_loader {
    pub(crate) fn new_inner() -> Option<Self> {
        let (wake_r, wake_w) = make_nonblock_pipe().ok()?;
        let shared = Arc::new(Shared {
            state: Mutex::new(LoaderState {
                latest_gen: 0,
                pending: None,
                active_cancel: None,
                in_flight: false,
                done: None,
                shutdown: false,
            }),
            cv: Condvar::new(),
            wake_w,
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("pinot-loader".into())
            .spawn(move || worker_loop(worker_shared))
            .ok()?;
        Some(Self {
            wake_r,
            shared,
            worker: Some(worker),
        })
    }

    pub(crate) fn cancel(&self) {
        let mut st = lock_state(&self.shared.state);
        st.latest_gen = st.latest_gen.wrapping_add(1);
        st.pending = None;
        st.done = None;
        if let Some(flag) = &st.active_cancel {
            flag.store(true, Ordering::Relaxed);
        }
        drain_fd(self.wake_r.as_raw_fd());
    }

    pub(crate) fn submit(&self, path: PathBuf, run_start_ns: u64) -> u64 {
        let mut st = lock_state(&self.shared.state);
        st.latest_gen = st.latest_gen.wrapping_add(1).max(1);
        let gen = st.latest_gen;
        if let Some(flag) = &st.active_cancel {
            flag.store(true, Ordering::Relaxed);
        }
        st.done = None;
        st.pending = Some(LoadJob {
            gen,
            path,
            run_start_ns,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        self.shared.cv.notify_one();
        gen
    }

    pub(crate) fn busy(&self) -> bool {
        let st = lock_state(&self.shared.state);
        st.pending.is_some() || st.in_flight || st.done.is_some()
    }

    pub(crate) fn take(&self) -> Option<(u64, Result<Box<Native>>)> {
        drain_fd(self.wake_r.as_raw_fd());
        let mut st = lock_state(&self.shared.state);
        let res = st.done.take()?;
        if res.gen != st.latest_gen {
            return None;
        }
        Some((res.gen, res.result.map(|l| l.0)))
    }
}

impl Drop for th_play_loader {
    fn drop(&mut self) {
        {
            let mut st = lock_state(&self.shared.state);
            st.shutdown = true;
            st.pending = None;
            st.done = None;
            if let Some(flag) = &st.active_cancel {
                flag.store(true, Ordering::Relaxed);
            }
            self.shared.cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_play_refresh_incremental(
    p: *mut th_play,
    needs_reload: *mut bool,
) -> c_int {
    code((|| {
        let p = unique(p)?;
        let out = unique(needs_reload)?;
        let ok = p.0.refresh_incremental()?;
        *out = !ok;
        Ok(())
    })())
}

#[no_mangle]
pub extern "C" fn th_play_loader_new() -> *mut th_play_loader {
    match th_play_loader::new_inner() {
        Some(l) => Box::into_raw(Box::new(l)),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_fd(l: *const th_play_loader) -> c_int {
    l.as_ref().map_or(-1, |loader| loader.wake_r.as_raw_fd())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_cancel(l: *mut th_play_loader) {
    if let Some(loader) = l.as_ref() {
        loader.cancel();
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_open(
    l: *mut th_play_loader,
    file: *const c_char,
    run_start_ns: u64,
) -> u64 {
    let Some(loader) = l.as_ref() else {
        return 0;
    };
    let Ok(p) = path(file) else {
        return 0;
    };
    loader.submit(p.to_owned(), run_start_ns)
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_busy(l: *const th_play_loader) -> bool {
    l.as_ref().is_some_and(th_play_loader::busy)
}

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_take(
    l: *mut th_play_loader,
    out: *mut *mut th_play,
    status_out: *mut c_int,
    gen_out: *mut u64,
) -> c_int {
    let Some(loader) = l.as_ref() else {
        return 0;
    };
    let Some((gen, res)) = loader.take() else {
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

#[no_mangle]
pub unsafe extern "C" fn th_play_loader_free(l: *mut th_play_loader) {
    if !l.is_null() {
        drop(Box::from_raw(l));
    }
}
