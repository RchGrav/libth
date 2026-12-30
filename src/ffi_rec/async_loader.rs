//! Cancellable single-slot async loader for local Pinot playback/scrollback.
//! Owns one background worker thread and a non-blocking Unix wake pipe so the
//! compositor wait loop wakes immediately on load completion with zero polling.
use super::native::Native;
use super::playback::th_play;
use super::*;
use crate::pinot::{chunks, BEAT_NS};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex, MutexGuard,
};
use std::thread::{self, JoinHandle};

#[path = "load_request.rs"]
mod request;
use request::Request;
pub use request::*;

impl Native {
    /// Directory metadata checks cover the prefix, but only changed chunks
    /// are read and decoded. Return false to reload the active window when
    /// the recording changed incompatibly or the retained tail reached its cap.
    pub(super) fn refresh_incremental(&mut self) -> Result<bool> {
        use chunks::linked::{Change, ChunkList};
        let first = self.player.archive.total_beats;
        let prev_undo = self.player.archive.undo.byte_len();
        let Some(tail) = self.tail.as_mut() else {
            return Ok(self.size == self.path.metadata().map_err(|_| Error::Io)?.len());
        };
        if let Some(calls) = self.link {
            let mut size = 0;
            if unsafe { (calls.size)(calls.ctx, 1, &mut size) } != 0 {
                return Err(Error::Io);
            }
            if size <= self.size {
                return Ok(size == self.size);
            }
            let files = self.chunks.as_mut().ok_or(Error::NotFound)?;
            if files.len() >= self.window.retain_until
                || self.window.end != files.len()
                || tail
                    .refresh(&mut self.player, size, files.append_reader(calls))
                    .is_err()
            {
                return Ok(false);
            }
            self.window.end = files.len();
            self.size = size;
            files.size = size;
        } else if let Some(old) = &self.chunks {
            let files = ChunkList::open_session(&self.path).map_err(|_| Error::Io)?;
            files.inherit_cache(old);
            let read = |at, b: &mut [u8]| files.read(at, b).map_err(|_| Error::Io);
            // An extended window may legitimately need more than six chunks
            // (a distant dependency or an explicit count). Allow it to finish,
            // but bound additional rotations after the initial decode.
            if self.window.end != 0
                && files.len() > old.len()
                && files.len() > self.window.retain_until
            {
                return Ok(false);
            }
            match files.change_since(old) {
                Change::Unchanged => return Ok(true),
                Change::Replaced => return Ok(false),
                _ if self.window.end != 0 && self.window.end != old.len() => return Ok(false),
                Change::SealedTail { len } => {
                    if tail.accept_seal(&mut self.player, len, read).is_err() {
                        return Ok(false);
                    }
                }
                Change::Append => {}
            }
            if tail.refresh(&mut self.player, files.size, read).is_err() {
                return Ok(false);
            }
            if self.window.end != 0 {
                self.window.end = files.len();
            }
            self.size = files.data_bytes();
            self.chunks = Some(files);
        } else {
            return Ok(false);
        }
        self.mouse.extend_from_archive(&self.player.archive, first);
        // Appending undo data may alter the overlay even at a pinned position.
        if let Some((time, spread)) = self.position {
            if self.player.archive.undo.byte_len() != prev_undo
                || time >= self.origin.saturating_add(first.saturating_mul(BEAT_NS))
            {
                self.position = None;
                self.seek(time, spread)?;
            }
        }
        Ok(true)
    }
}

struct LoadJob {
    gen: u64,
    request: Request,
    cancel: Arc<AtomicBool>,
}

/// Wrapper for a locally opened `Native` (`link.is_none()`, holding no borrowed
/// FFI callback pointers), safe to transfer from the loader thread to the caller.
struct LocalNative(Box<Native>);
// SAFETY: `Request::load` always initializes `link: None`; all other
// fields are owned Rust values (`PinotPlayer`, `PathBuf`, `Tail`, etc.).
unsafe impl Send for LocalNative {}

struct LoadResult {
    gen: u64,
    result: Result<LocalNative>,
}

struct LoaderState {
    latest_gen: u64,
    min_valid_gen: u64,
    pending: Option<LoadJob>,
    active_cancel: Option<Arc<AtomicBool>>,
    in_flight: bool,
    done: Option<LoadResult>,
    preview: Option<LoadResult>,
    shutdown: Option<JoinHandle<()>>,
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
    wake_r: Arc<OwnedFd>,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

pub(super) fn make_nonblock_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Both descriptors must close on every fcntl failure. A blocking wake
    // pipe would let a stalled consumer stop the decoder (or vice versa).
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in fds {
        unsafe {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            if fl < 0
                || libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) < 0
                || libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok((read, write))
}

pub(super) fn drain_fd(fd: i32) {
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

fn worker_loop(shared: Arc<Shared>) -> JoinHandle<()> {
    loop {
        let job = {
            let mut st = lock_state(&shared.state);
            loop {
                if let Some(join) = st.shutdown.take() {
                    return join;
                }
                if let Some(job) = st.pending.take() {
                    st.active_cancel = Some(Arc::clone(&job.cancel));
                    st.in_flight = true;
                    break job;
                }
                st = shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let res = run_job_guarded(|| job.request.load(&job.cancel)).map(|n| {
            debug_assert!(n.link.is_none());
            LocalNative(n)
        });
        let mut st = lock_state(&shared.state);
        st.active_cancel = None;
        st.in_flight = false;
        if st.shutdown.is_none() && !job.cancel.load(Ordering::Relaxed) {
            if job.gen == st.latest_gen {
                st.preview = None;
                st.done = Some(LoadResult {
                    gen: job.gen,
                    result: res,
                });
                drop(st);
                shared.signal();
            } else if job.gen >= st.min_valid_gen && res.is_ok() {
                st.preview = Some(LoadResult {
                    gen: job.gen,
                    result: res,
                });
                drop(st);
                shared.signal();
            }
        }
    }
}

impl th_play_loader {
    pub(crate) fn new_inner() -> Option<Self> {
        let (wake_r, wake_w) = make_nonblock_pipe().ok()?;
        let shared = Arc::new(Shared {
            state: Mutex::new(LoaderState {
                latest_gen: 0,
                min_valid_gen: 0,
                pending: None,
                active_cancel: None,
                in_flight: false,
                done: None,
                preview: None,
                shutdown: None,
            }),
            cv: Condvar::new(),
            wake_w,
        });
        let worker_shared = Arc::clone(&shared);
        let monitor = super::scroll_worker::retire::acquire()?;
        let wake_r = Arc::new(wake_r);
        let reader = wake_r.clone();
        let worker = thread::Builder::new()
            .name("pinot-loader".into())
            .spawn(move || {
                let join = worker_loop(worker_shared);
                drop(reader);
                let _ = monitor.send(join);
            })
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
        st.min_valid_gen = st.latest_gen;
        st.pending = None;
        st.done = None;
        st.preview = None;
        if let Some(flag) = &st.active_cancel {
            flag.store(true, Ordering::Relaxed);
        }
        drain_fd(self.wake_r.as_raw_fd());
    }

    fn submit(&self, request: Request) -> u64 {
        let mut st = lock_state(&self.shared.state);
        st.latest_gen = st.latest_gen.wrapping_add(1).max(1);
        let gen = st.latest_gen;
        st.min_valid_gen = gen;
        if let Some(flag) = &st.active_cancel {
            flag.store(true, Ordering::Relaxed);
        }
        st.done = None;
        st.preview = None;
        st.pending = Some(LoadJob {
            gen,
            request,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        self.shared.cv.notify_one();
        gen
    }

    /// Coalesce rapid scrub-drag seeks into `pending` without aborting an
    /// in-flight decode so intermediate frames stream continuously while dragging.
    fn submit_coalesced(&self, request: Request) -> u64 {
        let mut st = lock_state(&self.shared.state);
        st.latest_gen = st.latest_gen.wrapping_add(1).max(1);
        let gen = st.latest_gen;
        if st.min_valid_gen == 0 {
            st.min_valid_gen = 1;
        }
        st.done = None;
        st.pending = Some(LoadJob {
            gen,
            request,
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
        st.preview = None;
        Some((res.gen, res.result.map(|l| l.0)))
    }

    pub(crate) fn take_or_preview(&self) -> Option<(u64, Result<Box<Native>>)> {
        drain_fd(self.wake_r.as_raw_fd());
        let mut st = lock_state(&self.shared.state);
        if let Some(res) = st.done.take() {
            if res.gen == st.latest_gen {
                st.preview = None;
                return Some((res.gen, res.result.map(|l| l.0)));
            }
        }
        let prev = st.preview.take()?;
        if prev.gen < st.min_valid_gen {
            return None;
        }
        Some((prev.gen, prev.result.map(|l| l.0)))
    }
}

impl Drop for th_play_loader {
    fn drop(&mut self) {
        let mut st = lock_state(&self.shared.state);
        st.shutdown = self.worker.take();
        st.pending = None;
        if let Some(flag) = &st.active_cancel {
            flag.store(true, Ordering::Relaxed);
        }
        self.shared.cv.notify_one();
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
    loader.submit(Request::open(p, run_start_ns, run_start_ns, 0))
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
