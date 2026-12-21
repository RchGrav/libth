//! Unix `forkpty` helper with non-blocking master fd, `TIOCSWINSZ`, and `killpg`.

use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;

pub struct PtyChild {
    pub master: RawFd,
    pub pid: libc::pid_t,
}

fn winsize(rows: u16, cols: u16, xpx: u16, ypx: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: xpx,
        ws_ypixel: ypx,
    }
}

pub fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl F_GETFL / F_SETFL on an open fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn terminal_size() -> (u16, u16) {
    let mut w = winsize(0, 0, 0, 0);
    // SAFETY: TIOCGWINSZ fills `w`.
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut w) } == 0;
    if ok && w.ws_row > 0 && w.ws_col > 0 {
        (w.ws_row, w.ws_col)
    } else {
        (24, 80)
    }
}

impl PtyChild {
    pub fn spawn(command: &[String], rows: u16, cols: u16) -> io::Result<Self> {
        let args: Vec<CString> = command
            .iter()
            .map(|a| CString::new(a.as_str()))
            .collect::<Result<_, _>>()
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        if args.is_empty() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut argv: Vec<*const libc::c_char> = args.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        let mut master: RawFd = -1;

        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        let pid = {
            let mut w = winsize(rows, cols, 0, 0);
            unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null_mut(), &mut w) }
        };
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        )))]
        let pid = {
            let w = winsize(rows, cols, 0, 0);
            unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null(), &w) }
        };

        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            // SAFETY: child executes execvp or _exit immediately after fork.
            unsafe {
                libc::execvp(argv[0], argv.as_ptr());
                libc::_exit(127);
            }
        }
        set_nonblocking(master)?;
        Ok(Self { master, pid })
    }

    pub fn resize(&self, rows: u16, cols: u16, xpx: u16, ypx: u16) {
        let w = winsize(rows, cols, xpx, ypx);
        // SAFETY: TIOCSWINSZ reads `w`.
        unsafe {
            libc::ioctl(self.master, libc::TIOCSWINSZ, &w);
        }
    }

    /// Out-of-band signal delivery to the child process group (`killpg`).
    pub fn signal(&self, sig: i32) {
        // SAFETY: forkpty puts the child in its own session/process group.
        unsafe {
            if libc::killpg(self.pid, sig) != 0 {
                libc::kill(self.pid, sig);
            }
        }
    }

    /// Non-blocking exit poll returning `Some(exit_code)` once exited.
    pub fn try_wait(&self) -> Option<i32> {
        let mut status: libc::c_int = 0;
        // SAFETY: WNOHANG waitpid does not block.
        let r = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
        if r == self.pid {
            Some(decode_status(status))
        } else {
            None
        }
    }

    /// Block until the child exits (retrying on `EINTR`) and return its exit code
    /// (`128 + sig` when terminated by a signal).
    pub fn wait_exit(&self) -> i32 {
        let mut status: libc::c_int = 0;
        loop {
            // SAFETY: waitpid on owned child pid.
            let r = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if r == self.pid {
                return decode_status(status);
            }
            if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return 0;
            }
        }
    }

    pub fn write_nonblocking(&self, data: &[u8]) -> isize {
        // SAFETY: master is open and O_NONBLOCK.
        let n = unsafe { libc::write(self.master, data.as_ptr().cast(), data.len()) };
        if n < 0 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                0
            } else {
                -1
            }
        } else {
            n
        }
    }

    pub fn read_nonblocking(&self, dst: &mut [u8]) -> io::Result<Option<usize>> {
        // SAFETY: master is open and O_NONBLOCK.
        let n = unsafe { libc::read(self.master, dst.as_mut_ptr().cast(), dst.len()) };
        if n > 0 {
            Ok(Some(n as usize))
        } else if n == 0 {
            Ok(None)
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                Ok(Some(0))
            } else if err.raw_os_error() == Some(libc::EIO) {
                // On Linux PTY master returns EIO on slave EOF.
                Ok(None)
            } else {
                Err(err)
            }
        }
    }
}

fn decode_status(status: libc::c_int) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        1
    }
}

impl Drop for PtyChild {
    fn drop(&mut self) {
        if self.master >= 0 {
            // SAFETY: close once on drop.
            unsafe {
                libc::close(self.master);
            }
            self.master = -1;
        }
    }
}
