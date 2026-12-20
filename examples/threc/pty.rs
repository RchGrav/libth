//! The program being recorded runs on a pseudo-terminal: it sees a
//! terminal, and the recorder sees every byte it writes.

use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};

pub static RESIZED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_resize(_: libc::c_int) {
    RESIZED.store(true, Ordering::Relaxed);
}

pub struct Child {
    pub master: RawFd,
    pid: libc::pid_t,
}

fn window(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 }
}

/// The size of the terminal this process runs in, if it runs in one.
pub fn size() -> Option<(u16, u16)> {
    let mut w = window(0, 0);
    // SAFETY: TIOCGWINSZ fills the winsize it is given.
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut w) } == 0;
    (ok && w.ws_row > 0 && w.ws_col > 0).then_some((w.ws_row, w.ws_col))
}

impl Child {
    /// Starts `command` on a new pseudo-terminal of the given size.
    pub fn spawn(command: &[String], rows: u16, cols: u16) -> io::Result<Child> {
        let args: Vec<CString> = command.iter().map(|a| CString::new(a.as_str())).collect::<Result<_, _>>().map_err(|_| io::ErrorKind::InvalidInput)?;
        let mut argv: Vec<*const libc::c_char> = args.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        let mut master: RawFd = -1;
        // SAFETY: forkpty gets valid pointers. The child calls only execvp
        // and _exit, which are safe after a fork.
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        let pid = {
            let mut w = window(rows, cols);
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
            let w = window(rows, cols);
            unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null(), &w) }
        };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            // SAFETY: argv is a null-terminated array of C strings that live until exec.
            unsafe {
                libc::execvp(argv[0], argv.as_ptr());
                libc::_exit(127);
            }
        }
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(libc::SIGWINCH, on_resize as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        Ok(Child { master, pid })
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        // SAFETY: TIOCSWINSZ reads the winsize it is given.
        unsafe { libc::ioctl(self.master, libc::TIOCSWINSZ, &window(rows, cols)) };
    }

    /// Waits for the program to end and gives its exit code.
    pub fn wait(self) -> i32 {
        let mut status = 0;
        // SAFETY: waitpid writes the status it is given.
        unsafe {
            libc::close(self.master);
            libc::waitpid(self.pid, &mut status, 0);
        }
        if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 1 }
    }
}

/// Puts the terminal in raw mode until it is dropped, so that each key
/// goes to the program being recorded.
pub struct Raw(Option<libc::termios>);

impl Raw {
    pub fn enter() -> Raw {
        // SAFETY: tcgetattr fills the termios; tcsetattr reads it.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                return Raw(None); // not a terminal: nothing to change
            }
            let was = t;
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &t);
            Raw(Some(was))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(was) = &self.0 {
            // SAFETY: restores the settings read in `enter`.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, was) };
        }
    }
}

/// Waits until one of the two can be read. True for each that can.
pub fn wait_readable(a: RawFd, b: Option<RawFd>) -> (bool, bool) {
    let mut fds = [libc::pollfd { fd: a, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: b.unwrap_or(-1), events: libc::POLLIN, revents: 0 }];
    // SAFETY: poll reads and writes the two entries it is given. A signal
    // ends the wait early with nothing readable, which the caller handles.
    unsafe { libc::poll(fds.as_mut_ptr(), 2, 250) };
    (fds[0].revents != 0, fds[1].revents != 0)
}

pub fn read(fd: RawFd, buf: &mut [u8]) -> isize {
    // SAFETY: read writes at most buf.len() bytes into buf.
    unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }
}

pub fn write_all(fd: RawFd, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        // SAFETY: write reads at most bytes.len() bytes from bytes.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if n <= 0 {
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        bytes = &bytes[n as usize..];
    }
}
