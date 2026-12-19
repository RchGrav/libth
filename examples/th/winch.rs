//! Convert terminal size notifications into readiness for the PTY poll loop.
//! These commands have one terminal. A full socket already signals a resize.

use std::io::{Error, ErrorKind, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI32, Ordering};

static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn notify(_: libc::c_int) {
    let fd = WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write is async-signal-safe. Watch owns the nonblocking fd.
        unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
    }
}

pub struct Watch {
    read: UnixStream,
    _write: UnixStream,
    prev: libc::sighandler_t,
}

impl Watch {
    pub fn open() -> Result<Self, String> {
        let (read, write) = UnixStream::pair().map_err(|e| e.to_string())?;
        read.set_nonblocking(true).map_err(|e| e.to_string())?;
        write.set_nonblocking(true).map_err(|e| e.to_string())?;
        WRITE_FD.store(write.as_raw_fd(), Ordering::Relaxed);
        // SAFETY: notify has the signal-handler ABI and static lifetime.
        let prev = unsafe {
            libc::signal(
                libc::SIGWINCH,
                notify as extern "C" fn(libc::c_int) as libc::sighandler_t,
            )
        };
        if prev == libc::SIG_ERR {
            WRITE_FD.store(-1, Ordering::Relaxed);
            return Err(Error::last_os_error().to_string());
        }
        Ok(Self {
            read,
            _write: write,
            prev,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }

    pub fn drain(&mut self) {
        let mut bytes = [0u8; 256];
        while let Ok(1..) = self.read.read(&mut bytes) {}
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        WRITE_FD.store(-1, Ordering::Relaxed);
        // SAFETY: prev is the handler returned by signal for this same signal.
        unsafe { libc::signal(libc::SIGWINCH, self.prev) };
    }
}

pub fn wait(fds: &mut [libc::pollfd], timeout_ms: i32) -> Result<(), String> {
    // SAFETY: fds is initialized and borrowed exclusively during poll.
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout_ms) } < 0 {
        let e = Error::last_os_error();
        if e.kind() != ErrorKind::Interrupted {
            return Err(e.to_string());
        }
    }
    Ok(())
}
