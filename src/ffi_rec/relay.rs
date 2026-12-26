//! A remote holder uses the local writer with an append callback. Only a
//! pending change or the VT's hold watchdog arms a deadline in the shim.
use super::*;
use crate::pinot::{
    chunks::relay::{spool, Receiver},
    wire::{encode_history_slice, WireFrame},
};
use crate::pinot::{chunks::ChunkWriter, holder::HolderCore, Codec, BEAT_NS};
use std::{
    ffi::c_void,
    time::{Duration, Instant},
};
use std::{io, path::Path};

#[cfg(test)]
#[path = "relay_tests.rs"]
mod relay_tests;

type Append = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> c_int;

pub struct Capture {
    origin: u64,
    transfer: u32,
    links: usize,
    modes: Option<u16>,
    core: HolderCore,
    writer: ChunkWriter,
    due: Option<Instant>,
    append: Append,
    ctx: *mut c_void,
}

#[no_mangle]
pub extern "C" fn th_capture_new(
    rows: u16,
    cols: u16,
    origin: u64,
    ctx: *mut c_void,
    append: Append,
) -> *mut Capture {
    if rows == 0
        || cols == 0
        || rows > 1024
        || cols > 1024
        || usize::from(rows) * usize::from(cols) > 262144
    {
        return std::ptr::null_mut();
    }
    // The holder's working directory is the transient ACK log. Keep
    // the source archive beside it so ACK cleanup never removes history.
    let Ok(root) = std::env::current_dir() else {
        return std::ptr::null_mut();
    };
    Capture::start(
        &root.with_extension("pinot"),
        rows,
        cols,
        origin,
        ctx,
        append,
    )
    .map_or(std::ptr::null_mut(), |c| Box::into_raw(Box::new(c)))
}
impl Capture {
    fn start(
        root: &Path,
        rows: u16,
        cols: u16,
        origin: u64,
        ctx: *mut c_void,
        append: Append,
    ) -> io::Result<Self> {
        Ok(Self {
            origin,
            transfer: 0,
            links: 0,
            modes: None,
            core: HolderCore::new(rows, cols, Codec::Stored, ()),
            writer: spool(root, origin)?,
            due: None,
            append,
            ctx,
        })
    }
    fn send(&mut self, wire: WireFrame) -> io::Result<()> {
        for mut packet in wire.encode_packets(&mut self.transfer) {
            packet.splice(..0, self.origin.to_le_bytes());
            if unsafe { (self.append)(self.ctx, packet.as_ptr(), packet.len()) } != 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }
    fn publish(&mut self, finish: bool) -> std::io::Result<()> {
        if finish {
            self.core.vt.finish(&mut self.core.rec);
        }
        let frame = self.core.try_commit_beat();
        let w = self.core.welcome();
        if self.modes != Some(w.term_modes) {
            self.modes = Some(w.term_modes);
            self.send(WireFrame::Welcome(w))?;
        }
        if let Some(frame) = frame {
            let links = &self.core.rec.logical.osc8;
            if links.len() != self.links {
                self.links = links.len();
                self.send(WireFrame::History(encode_history_slice(self.core.rec.active_thalt(), 0, links, &[])))?;
            }
            let mut bytes = Vec::new();
            frame.encode(&mut bytes);
            self.send(self.core.timed_live_frame(self.core.rec.beat, bytes))?;
            self.writer.append(&self.core.rec, &frame)?;
        }
        if finish {
            self.writer.seal()?;
        }
        self.due = self
            .core
            .needs_beat_timer()
            .then(|| Instant::now() + Duration::from_nanos(BEAT_NS));
        Ok(())
    }
}
#[no_mangle]
pub unsafe extern "C" fn th_capture_poll(c: &mut Capture) -> c_int {
    if c.due.is_some_and(|t| t <= Instant::now()) && c.publish(false).is_err() {
        return -2;
    }
    c.due.map_or(-1, |t| {
        t.saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000) as c_int
    })
}

#[no_mangle]
pub unsafe extern "C" fn th_capture_output(
    c: &mut Capture,
    p: *const u8,
    n: usize,
    rows: u16,
    cols: u16,
) {
    if (n == 0 && c.core.beat_dirty) || c.due.is_some_and(|t| t <= Instant::now()) {
        let _ = c.publish(false);
    }
    if n != 0 {
        let elapsed_ns = c.core.start_time.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        c.core
            .feed_subbeat_vt_at(unsafe { std::slice::from_raw_parts(p, n) }, elapsed_ns);
    } else {
        c.core.vt.on_resize(&mut c.core.rec, rows, cols);
        c.core.beat_dirty = true;
    }
    if c.core.needs_beat_timer() {
        c.due
            .get_or_insert_with(|| Instant::now() + Duration::from_nanos(BEAT_NS));
    } else {
        c.due = None;
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_capture_finish(c: *mut Capture) -> bool {
    !c.is_null() && unsafe { Box::from_raw(c) }.publish(true).is_ok()
}

#[no_mangle]
pub unsafe extern "C" fn th_capture_replies(c: &mut Capture, cb: Append, ctx: *mut c_void) {
    for bytes in c.core.vt.take_query_replies() {
        unsafe {
            cb(ctx, bytes.as_ptr(), bytes.len());
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_capture_receive(
    slot: &mut *mut Receiver,
    root: *const c_char,
    data: *const u8,
    len: usize,
    ctx: *mut c_void,
    cb: Append,
) -> bool {
    if data.is_null() {
        return false;
    }
    let dir = if root.is_null() {
        None
    } else {
        let Ok(dir) = (unsafe { path(root) }) else {
            return false;
        };
        Some(dir)
    };
    if slot.is_null() {
        *slot = Box::into_raw(Box::<Receiver>::default());
    }
    let rx = unsafe { &mut **slot };
    match rx.receive(dir, unsafe { std::slice::from_raw_parts(data, len) }) {
        Ok(out) => out.is_empty() || unsafe { cb(ctx, out.as_ptr(), out.len()) == 0 },
        Err(_) => false,
    }
}
#[no_mangle]
pub unsafe extern "C" fn th_capture_rx_checkpoint(rx: *mut Receiver) -> bool {
    rx.is_null() || unsafe { &mut *rx }.checkpoint().is_ok()
}

#[no_mangle]
pub unsafe extern "C" fn th_capture_rx_close(slot: &mut *mut Receiver) -> bool {
    if slot.is_null() {
        return true;
    }
    let mut rx = unsafe { Box::from_raw(std::mem::replace(slot, std::ptr::null_mut())) };
    rx.seal().is_ok()
}
