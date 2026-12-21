//! Direct stdin/stdout `PNSTRM01` cord state and shared spool/reap helpers
//! for `holder_loop.rs`.

use super::holder::HolderCore;
use super::hooks::HolderHooks;
use super::pty_unix::{set_nonblocking, PtyChild};
use super::spool::{SpoolChunk, SpoolDir};
use super::wire::{caps, WireFrame};
use super::Codec;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// Pre-handshaked `ROLE_CONTROL` cord bound to `STDIN_FILENO` / `STDOUT_FILENO`.
pub struct StdioCord {
    pub in_fd: i32,
    pub out_fd: i32,
    pub rx: Vec<u8>,
    pub tx: Vec<u8>,
    pub scroll_up: usize,
    pub detached: bool,
    pub closed: bool,
}

impl StdioCord {
    pub fn open() -> io::Result<Self> {
        set_nonblocking(libc::STDIN_FILENO)?;
        set_nonblocking(libc::STDOUT_FILENO)?;
        Ok(Self {
            in_fd: libc::STDIN_FILENO,
            out_fd: libc::STDOUT_FILENO,
            rx: Vec::new(),
            tx: Vec::new(),
            scroll_up: 0,
            detached: false,
            closed: false,
        })
    }

    pub const fn caps(&self) -> u8 {
        caps::ROLE_CONTROL | caps::WANT_MOUSE_OVERLAY | caps::WANT_SUBBEAT
    }

    pub fn queue_frame(&mut self, frame: &WireFrame) {
        self.tx.extend_from_slice(&frame.encode());
    }

    pub fn read_ready(&mut self, buf: &mut [u8]) {
        let n = unsafe { libc::read(self.in_fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            self.rx.extend_from_slice(&buf[..n as usize]);
        } else if n == 0 {
            self.closed = true;
        } else {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::WouldBlock && e.kind() != io::ErrorKind::Interrupted {
                self.closed = true;
            }
        }
    }

    pub fn flush_tx(&mut self) {
        while !self.tx.is_empty() && !self.closed {
            let n = unsafe { libc::write(self.out_fd, self.tx.as_ptr().cast(), self.tx.len()) };
            if n > 0 {
                self.tx.drain(..n as usize);
            } else if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                self.closed = true;
                break;
            } else {
                break;
            }
        }
    }
}

/// Manages incremental `PNK1` + `PNSB` spooling alongside `HolderCore`.
pub struct SpoolTracker {
    pub dir: SpoolDir,
    last_sealed: usize,
    last_sb_len: usize,
}

impl SpoolTracker {
    pub fn open(path: &Path, rows: u16, cols: u16, codec: Codec) -> io::Result<Self> {
        let dir = SpoolDir::open_or_create(path, rows, cols, codec)?;
        Ok(Self {
            dir,
            last_sealed: 0,
            last_sb_len: 0,
        })
    }

    pub fn pending_frames(&self) -> Vec<WireFrame> {
        let Ok(chunks) = self.dir.pending_since(self.dir.confirmed_offset()) else {
            return Vec::new();
        };
        chunks.into_iter().map(chunk_to_frame).collect()
    }

    /// Persist any newly sealed blocks (and final snapshot when `include_current`).
    pub fn sync<H: HolderHooks>(&mut self, core: &HolderCore<H>, include_current: bool) -> Vec<WireFrame> {
        let mut out = Vec::new();
        let sealed = core.rec.sealed_block_count();
        while self.last_sealed < sealed {
            if let Some(blk) = core.rec.sealed_block(self.last_sealed) {
                if let Ok(ch) = self.dir.append_block(blk) {
                    out.push(chunk_to_frame(ch));
                }
            }
            self.last_sealed += 1;
        }
        if include_current && !core.rec.current_block().records.is_empty() {
            if let Ok(ch) = self.dir.append_block(core.rec.current_block()) {
                out.push(chunk_to_frame(ch));
            }
        }
        let sb_len = core.rec.scrollback.batches.len();
        if sb_len > self.last_sb_len || (include_current && sb_len > 0) {
            if let Ok(ch) = self.dir.append_scrollback(&core.rec.scrollback) {
                out.push(chunk_to_frame(ch));
            }
            self.last_sb_len = sb_len;
        }
        out
    }
}

pub fn chunk_to_frame(ch: SpoolChunk) -> WireFrame {
    WireFrame::SpoolChunk {
        offset: ch.offset,
        kind: ch.kind as u8,
        data: ch.data,
    }
}

/// Gracefully terminate `child` (`SIGTERM`, wait up to `grace`, then `SIGKILL`).
pub fn reap_child(child: &PtyChild, grace: Duration) -> i32 {
    child.signal(libc::SIGTERM);
    let deadline = Instant::now() + grace;
    loop {
        if let Some(code) = child.try_wait() {
            return code;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.signal(libc::SIGKILL);
    let hard_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(code) = child.try_wait() {
            return code;
        }
        if Instant::now() >= hard_deadline {
            return 137;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Drain non-blocking bytes from `fd`.
pub fn drain_wake_fd(fd: i32) {
    let mut tmp = [0u8; 64];
    loop {
        let n = unsafe { libc::read(fd, tmp.as_mut_ptr().cast(), tmp.len()) };
        if n <= 0 {
            break;
        }
    }
}
