//! Direct stdin/stdout `PNSTRM01` cord state and shared spool/reap helpers.

use super::export::export_html;
use super::holder::HolderCore;
use super::hooks::HolderHooks;
use super::input_encode::MouseDragState;
use super::pty_unix::{set_nonblocking, PtyChild};
use super::search_pinot::dump_screen_text;
use super::spool::{SpoolChunk, SpoolDir};
use super::wire::{caps, ExportFormat, WireFrame};
use super::Codec;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

pub struct StdioCord {
    pub in_fd: i32,
    pub out_fd: i32,
    pub rx: Vec<u8>,
    pub reasm: super::wire_frag::WireReassembler,
    pub tx: Vec<u8>,
    pub scroll_up: usize,
    pub drag: MouseDragState,
    pub next_frag_id: u32,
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
            reasm: super::wire_frag::WireReassembler::new(),
            tx: Vec::new(),
            scroll_up: 0,
            drag: MouseDragState::default(),
            next_frag_id: 1,
            detached: false,
            closed: false,
        })
    }

    pub const fn caps(&self) -> u8 {
        caps::ROLE_CONTROL | caps::WANT_MOUSE_OVERLAY | caps::WANT_SUBBEAT
    }

    pub fn queue_frame(&mut self, frame: &WireFrame) {
        for pkt in frame.encode_packets(&mut self.next_frag_id) {
            self.tx.extend_from_slice(&pkt);
        }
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
                if e.kind() == io::ErrorKind::WouldBlock { break; }
                if e.kind() == io::ErrorKind::Interrupted { continue; }
                self.closed = true;
                break;
            } else {
                break;
            }
        }
    }
}

/// Manages incremental dirty-generation `SealGroup` spooling alongside `HolderCore`.
pub struct SpoolTracker {
    pub dir: SpoolDir,
    last_sealed: usize,
    last_logical_gen: u64,
    last_undo_gen: u64,
    last_cur_records: usize,
    last_cur_block_idx: u32,
}

impl SpoolTracker {
    pub fn open(path: &Path, rows: u16, cols: u16, codec: Codec) -> io::Result<Self> {
        let dir = SpoolDir::open_or_create(path, rows, cols, codec)?;
        Ok(Self {
            dir,
            last_sealed: 0,
            last_logical_gen: 0,
            last_undo_gen: 0,
            last_cur_records: 0,
            last_cur_block_idx: 0,
        })
    }

    pub fn pending_frames(&self) -> Vec<WireFrame> {
        self.dir
            .pending_since(self.dir.confirmed_offset())
            .unwrap_or_default()
            .into_iter()
            .map(chunk_to_frame)
            .collect()
    }

    pub fn sync<H: HolderHooks>(&mut self, core: &HolderCore<H>, include_current: bool) -> Vec<WireFrame> {
        let mut out = Vec::new();
        let sealed = core.rec.sealed_block_count();
        let cur_lg = core.rec.logical_generation();
        let cur_un = core.rec.undo_generation();
        let cur_blk = core.rec.current_block();
        let cur_recs = cur_blk.records.len();

        while self.last_sealed < sealed {
            if let Some(blk) = core.rec.sealed_block(self.last_sealed) {
                match self.dir.append_seal(Some(blk), &core.rec.logical, &core.rec.undo) {
                    Ok(ch) => {
                        out.push(chunk_to_frame(ch));
                        self.last_logical_gen = cur_lg;
                        self.last_undo_gen = cur_un;
                        self.last_sealed += 1;
                    }
                    Err(_) => return out,
                }
            } else {
                self.last_sealed += 1;
            }
        }

        let arenas_dirty = cur_lg != self.last_logical_gen || cur_un != self.last_undo_gen;
        let cur_changed = cur_blk.block_index != self.last_cur_block_idx || cur_recs > self.last_cur_records;
        let has_cur = include_current && cur_recs > 0 && (cur_changed || arenas_dirty);
        if has_cur || arenas_dirty {
            let blk = (include_current && cur_recs > 0).then_some(cur_blk);
            if let Ok(ch) = self.dir.append_seal(blk, &core.rec.logical, &core.rec.undo) {
                out.push(chunk_to_frame(ch));
                self.last_logical_gen = cur_lg;
                self.last_undo_gen = cur_un;
                if blk.is_some() {
                    self.last_cur_block_idx = cur_blk.block_index;
                    self.last_cur_records = cur_recs;
                }
            }
        }
        out
    }
}

/// Drain any remaining buffered bytes from the child PTY master after child exit.
pub fn drain_pty_final<H: HolderHooks>(child: &PtyChild, core: &mut HolderCore<H>) {
    let mut tmp = [0u8; 8192];
    for _ in 0..256 {
        match child.read_nonblocking(&mut tmp) {
            Ok(Some(n)) if n > 0 => {
                core.on_pty_output(&tmp[..n]);
            }
            _ => break,
        }
    }
}

pub fn export_with_format<H: HolderHooks>(
    core: &mut HolderCore<H>,
    base: &Path,
    fmt: ExportFormat,
) -> io::Result<String> {
    let arch = core.rec.finish();
    let path = match fmt {
        ExportFormat::Html => base.with_extension("html"),
        ExportFormat::Raw => base.with_extension("pinot"),
        ExportFormat::Log => base.with_extension("log"),
    };
    match fmt {
        ExportFormat::Html => {
            let html = export_html(&arch, &base.display().to_string())
                .map_err(|e| io::Error::other(format!("export html: {e:?}")))?;
            std::fs::write(&path, html)?;
        }
        ExportFormat::Raw => {
            let bytes = arch
                .encode()
                .map_err(|e| io::Error::other(format!("export pinot: {e:?}")))?;
            std::fs::write(&path, bytes)?;
        }
        ExportFormat::Log => {
            let view = core.compose_current();
            let text = dump_screen_text(&view.screen, &core.rec.glyphs);
            std::fs::write(&path, text)?;
        }
    }
    Ok(path.display().to_string())
}

pub fn chunk_to_frame(ch: SpoolChunk) -> WireFrame {
    WireFrame::SpoolChunk { offset: ch.offset, kind: ch.kind as u8, data: ch.data }
}

pub fn reap_child(child: &PtyChild, grace: Duration) -> i32 {
    child.signal(libc::SIGTERM);
    let deadline = Instant::now() + grace;
    loop {
        if let Some(code) = child.try_wait() { return code; }
        if Instant::now() >= deadline { break; }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.signal(libc::SIGKILL);
    let hard_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(code) = child.try_wait() { return code; }
        if Instant::now() >= hard_deadline { return 137; }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn drain_wake_fd(fd: i32) {
    let mut tmp = [0u8; 64];
    loop {
        let n = unsafe { libc::read(fd, tmp.as_mut_ptr().cast(), tmp.len()) };
        if n <= 0 { break; }
    }
}
