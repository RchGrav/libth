//! Single-slot mailboxes. Publishing supersedes an unconsumed request.
//! No compositor operation waits for an archive read or a worker lock.
use super::{
    async_loader::{drain_fd, make_nonblock_pipe},
    metrics::Stats,
    *,
};
use std::ffi::c_void;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicPtr, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[path = "scroll_pages.rs"]
mod pages;
#[path = "scroll_retire.rs"]
pub(super) mod retire;
use pages::{Engine, Pages};
pub use retire::th_scroll_drain;

struct Slot<T: Send>(AtomicPtr<T>);
impl<T: Send> Default for Slot<T> {
    fn default() -> Self {
        Self(AtomicPtr::new(std::ptr::null_mut()))
    }
}
impl<T: Send> Slot<T> {
    fn replace(&self, value: Option<Box<T>>) -> Option<Box<T>> {
        let ptr = value.map_or(std::ptr::null_mut(), Box::into_raw);
        let old = self.0.swap(ptr, Ordering::AcqRel);
        // Only the thread removing this pointer owns its allocation.
        (!old.is_null()).then(|| unsafe { Box::from_raw(old) })
    }
}
impl<T: Send> Drop for Slot<T> {
    fn drop(&mut self) {
        self.replace(None);
    }
}

type Render = unsafe extern "C" fn(*const th_state, bool, u32, u32, *mut c_void) -> bool;
type Probe = unsafe extern "C" fn(*mut c_void, *mut th_play, u64, u32, u32) -> u64;
type Release = unsafe extern "C" fn(*mut c_void);
struct Stream {
    ctx: *mut c_void,
    cancel: Option<Release>,
    release: Release,
}
// SAFETY: the cancel hook only signals the owner. The worker releases the
// transferred stream after all calls and the last cancel hook have returned.
unsafe impl Send for Stream {}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { (self.release)(self.ctx) }
    }
}

struct Exit {
    join: JoinHandle<()>,
    stream: Option<Stream>,
}

struct Snapshot {
    ctx: *mut c_void,
    probe: Probe,
    release: Release,
}
// SAFETY: the caller transfers a thread-safe snapshot, never a pane pointer.
unsafe impl Send for Snapshot {}
impl Drop for Snapshot {
    fn drop(&mut self) {
        unsafe { (self.release)(self.ctx) }
    }
}

enum Source {
    File(PathBuf),
    Linked(Calls),
}
// SAFETY: the host lends the linked stream exclusively until join.
unsafe impl Send for Source {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct th_scroll_info {
    pub count: u64,
    pub overlap: u64,
    pub head_rows: u64,
    pub rows: u32,
    pub cols: u32,
    pub terminal: bool,
}

struct Layout {
    warm_step: u64,
    rows: u32,
    cols: u32,
    live: u64,
    snapshot: Option<Snapshot>,
    refresh: bool,
}
struct Command {
    published: th_scroll_info,
    layout: Option<Layout>,
    up: u64,
    cancel: Arc<AtomicBool>,
    delay: Duration,
}
struct Done {
    token: Arc<AtomicBool>,
    result: Result<(th_scroll_info, Pages)>,
    stats: Stats,
}
#[derive(Default)]
struct Mail {
    pending: Slot<Command>,
    ready: Slot<Done>,
    exit: Slot<Exit>,
}

fn run(mail: Arc<Mail>, wake: OwnedFd, mut engine: Engine) -> Exit {
    loop {
        if let Some(exit) = mail.exit.replace(None) {
            mail.pending.replace(None);
            return *exit;
        }
        let Some(job) = mail.pending.replace(None) else {
            thread::park();
            continue;
        };
        let start = Instant::now();
        while !job.cancel.load(Ordering::Acquire) && start.elapsed() < job.delay {
            thread::park_timeout(job.delay.saturating_sub(start.elapsed()));
        }
        if job.cancel.load(Ordering::Acquire) {
            continue;
        }
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.execute(&job)))
                .unwrap_or(Err(Error::Corrupt));
        if job.cancel.load(Ordering::Acquire) {
            continue;
        }
        mail.ready.replace(Some(Box::new(Done {
            token: job.cancel,
            result,
            stats: metrics::snapshot(),
        })));
        let byte = 1u8;
        while unsafe { libc::write(wake.as_raw_fd(), (&byte as *const u8).cast(), 1) } < 0
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {}
    }
}

pub struct th_scroll_worker {
    mail: Arc<Mail>,
    wake: Arc<OwnedFd>,
    stream: Option<Stream>,
    worker: Option<JoinHandle<()>>,
    in_flight_token: Arc<AtomicBool>,
    in_flight_up: Option<u64>,
    queued: Option<(u64, bool)>,
    failed: Option<u64>,
    delay: Duration,
    pages: Pages,
    info: th_scroll_info,
    stats: Stats,
    copied: u64,
}
impl th_scroll_worker {
    fn cancel(&mut self) {
        self.in_flight_token.store(true, Ordering::Release);
        self.in_flight_up = None;
        self.queued = None;
        if let Some(stream) = &mut self.stream {
            if let Some(signal) = stream.cancel.take() {
                unsafe { signal(stream.ctx) }
            }
        }
    }

    fn submit(&mut self, layout: Option<Layout>, up: u64, miss: bool) {
        // A nearby wheel tick can use the tiles already being rendered.
        // Keep only its latest target until the completed batch is taken.
        // A layout or distant jump invalidates the batch immediately.
        self.queued = None;
        if let Some(active) = self.in_flight_up {
            if layout.is_none() && active.abs_diff(up) <= 8 * u64::from(self.info.rows) {
                self.queued = (up != active).then_some((up, miss));
                return;
            }
            self.in_flight_token.store(true, Ordering::Release);
        }
        self.in_flight_token = Arc::new(AtomicBool::new(false));
        self.failed = None;
        self.in_flight_up = Some(up);
        self.mail.pending.replace(Some(Box::new(Command {
            published: self.info,
            layout,
            up,
            cancel: self.in_flight_token.clone(),
            delay: if miss { self.delay } else { Duration::ZERO },
        })));
        self.worker.as_ref().unwrap().thread().unpark();
    }
}
impl Drop for th_scroll_worker {
    fn drop(&mut self) {
        self.cancel();
        if let Some(join) = self.worker.take() {
            let thread = join.thread().clone();
            self.mail.exit.replace(Some(Box::new(Exit {
                join,
                stream: self.stream.take(),
            })));
            thread.unpark();
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_new(
    file: *const c_char,
    io: *const th_play_io,
    cell_bytes: usize,
    render: Render,
    delay_ms: u32,
) -> *mut th_scroll_worker {
    let make = || -> Option<th_scroll_worker> {
        let source = if let Some(io) = io.as_ref() {
            Source::Linked(Calls {
                ctx: io.ctx,
                size: io.size?,
                read_at: io.read_at?,
            })
        } else {
            Source::File(path(file).ok()?.to_owned())
        };
        let (wake, out) = make_nonblock_pipe().ok()?;
        let wake = Arc::new(wake);
        // Keep the reader alive through the last possible wake write.
        let reader = wake.clone();
        let monitor = retire::acquire()?;
        let mail = Arc::new(Mail::default());
        let inbox = mail.clone();
        let worker = thread::Builder::new()
            .name("pinot-scroll".into())
            .spawn(move || {
                let exit = run(inbox, out, Engine::new(source, cell_bytes, render));
                drop(reader);
                drop(exit.stream);
                let _ = monitor.send(exit.join);
            })
            .ok()?;
        Some(th_scroll_worker {
            mail,
            wake,
            worker: Some(worker),
            stream: None,
            in_flight_token: Arc::default(),
            in_flight_up: None,
            queued: None,
            failed: None,
            delay: Duration::from_millis(delay_ms.into()),
            pages: Pages::default(),
            info: Default::default(),
            stats: Stats::default(),
            copied: 0,
        })
    };
    make().map_or(std::ptr::null_mut(), |w| Box::into_raw(Box::new(w)))
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_new_owned(
    io: &th_play_io,
    cancel: Release,
    release: Release,
    cell_bytes: usize,
    render: Render,
    delay_ms: u32,
) -> *mut th_scroll_worker {
    let worker = th_scroll_new(std::ptr::null(), io, cell_bytes, render, delay_ms);
    if let Some(w) = worker.as_mut() {
        w.stream = Some(Stream {
            ctx: io.ctx,
            cancel: Some(cancel),
            release,
        });
    }
    worker
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_layout(
    w: &mut th_scroll_worker,
    rows: u32,
    cols: u32,
    up: u64,
    live: u64,
    ctx: *mut c_void,
    probe: Probe,
    release: Release,
    refresh: bool,
) {
    let snapshot = (!ctx.is_null()).then(|| Snapshot {
        ctx,
        probe,
        release,
    });
    w.submit(
        Some(Layout {
            warm_step: 0,
            rows,
            cols,
            live,
            snapshot,
            refresh,
        }),
        up,
        true,
    );
}

/// Prepare the first gesture only. A page hit initiates normal prefetch.
#[no_mangle]
pub unsafe extern "C" fn th_scroll_prewarm(
    w: &mut th_scroll_worker,
    rows: u32,
    cols: u32,
    step: u32,
    live: u64,
    ctx: *mut c_void,
    probe: Probe,
    release: Release,
) {
    let warm_step = u64::from(step.max(1));
    w.submit(
        Some(Layout {
            warm_step,
            rows,
            cols,
            live,
            snapshot: (!ctx.is_null()).then(|| Snapshot { ctx, probe, release }),
            refresh: true,
        }),
        warm_step,
        true,
    );
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_fd(w: &th_scroll_worker) -> c_int {
    if w.in_flight_up.is_some() {
        w.wake.as_raw_fd()
    } else {
        -1
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_cancel(w: &mut th_scroll_worker) {
    w.cancel();
    w.worker.as_ref().unwrap().thread().unpark();
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_take(
    w: &mut th_scroll_worker,
    info: &mut th_scroll_info,
) -> c_int {
    drain_fd(w.wake.as_raw_fd());
    let Some(done) = w.mail.ready.replace(None) else {
        return 0;
    };
    if done.token.load(Ordering::Acquire) || !Arc::ptr_eq(&w.in_flight_token, &done.token) {
        return 0;
    }
    w.stats = done.stats;
    let requested = w.in_flight_up.take();
    // The queued target was relative to the previously published row
    // count. Submit before replacing info so a wrapped head can rebase it.
    if let Some((up, miss)) = w.queued.take() {
        w.submit(None, up, miss);
    }
    match done.result {
        Ok((status, pages)) => {
            w.pages = pages;
            w.info = status;
            *info = status;
            1
        }
        Err(e) => {
            // A damaged range gets one failure per request. A redraw of
            // the same retained frame must never start a retry loop.
            w.failed = requested;
            e.code()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_page(
    w: &mut th_scroll_worker,
    up: u64,
    out: *mut c_void,
) -> bool {
    if up > w.info.count || w.info.count == 0 {
        return false;
    }
    let hit = w.pages.copy(up, out, &mut w.copied);
    if w.failed == Some(up) {
        return hit;
    }
    if !hit || w.pages.needs_prefetch(up, w.info.count) {
        w.submit(None, up, !hit);
    } else {
        w.queued = None;
    }
    hit
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_stats(w: &th_scroll_worker, stats: &mut Stats) {
    *stats = w.stats;
    stats.bytes_copied += w.copied;
}

#[no_mangle]
pub unsafe extern "C" fn th_scroll_free(w: *mut th_scroll_worker) {
    if !w.is_null() {
        drop(Box::from_raw(w));
    }
}
