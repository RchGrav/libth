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
    if n != 0 {
        c.core
            .vt
            .feed(&mut c.core.rec, unsafe { std::slice::from_raw_parts(p, n) });
    } else {
        c.core.vt.on_resize(&mut c.core.rec, rows, cols);
    }
    c.core.beat_dirty = true;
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

#[test]
fn shim_transmits_only_timed_transitions_and_spools_on_both_sides() {
    use crate::pinot::{chunks, wire::WireFrame};
    let tmp = std::env::temp_dir().join(format!("pinot-shim-{}", std::process::id()));
    let src = tmp.join("src.pinot");
    let dst = tmp.join("dst.pinot");
    std::fs::create_dir_all(&tmp).unwrap();
    unsafe extern "C" fn collect(ctx: *mut c_void, p: *const u8, n: usize) -> c_int {
        unsafe {
            (*(ctx as *mut Vec<Vec<u8>>)).push(std::slice::from_raw_parts(p, n).to_vec());
        }
        0
    }
    let mut packets: Vec<Vec<u8>> = vec![];
    let ctx = (&mut packets as *mut Vec<Vec<u8>>).cast();
    let mut c = Capture::start(&src, 12, 50, 123, ctx, collect).unwrap();
    for s in [
        "one\r\n",
        "two\r\n",
        "\x1b[?1049hhello",
        "\rX",
        "\x1b[?1049l",
        "three\r\n",
        "\x1b[3J",
        "four\r\n",
    ] {
        unsafe {
            th_capture_output(&mut c, s.as_ptr(), s.len(), 0, 0);
        }
        c.publish(false).unwrap();
    }
    c.publish(true).unwrap();
    drop(c);
    let mut rx = Receiver::default();
    let mut n = 0;
    assert!(Receiver::default()
        .receive(Some(&dst), packets.last().unwrap())
        .is_err());
    for packet in &packets {
        if let Some((WireFrame::TimedFrame { .. }, _)) = WireFrame::decode(&packet[8..]).unwrap() {
            n += 1
        }
        rx.receive(Some(&dst), packet).unwrap();
        if n == 1
            && matches!(
                WireFrame::decode(&packet[8..]),
                Ok(Some((WireFrame::TimedFrame { .. }, _)))
            )
        {
            // A relay dies after applying a picture but before its ACK.
            drop(rx);
            rx = Receiver::default();
            assert!(rx.receive(Some(&dst), packet).unwrap().is_empty());
        }
    }
    assert!(n >= 7);
    rx.seal().unwrap();
    let a = chunks::open(&src).unwrap().0;
    let b = chunks::open(&dst).unwrap().0;
    assert_eq!(a.encode().unwrap(), b.encode().unwrap());
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn shim_preserves_ed3_reflow_and_direct_differential_anchor() {
    use crate::pinot::{block::flags, chunks};
    let tmp = std::env::temp_dir().join(format!("pinot-shim-rf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let (src, dst) = (tmp.join("src.pinot"), tmp.join("dst.pinot"));
    unsafe extern "C" fn collect(ctx: *mut c_void, p: *const u8, n: usize) -> c_int {
        unsafe { (*(ctx as *mut Vec<Vec<u8>>)).push(std::slice::from_raw_parts(p, n).to_vec()); }
        0
    }
    let mut packets: Vec<Vec<u8>> = vec![];
    let ctx = (&mut packets as *mut Vec<Vec<u8>>).cast();
    let mut c = Capture::start(&src, 10, 40, 456, ctx, collect).unwrap();
    let send = |c: &mut Capture, s: &[u8]| {
        unsafe { th_capture_output(c, s.as_ptr(), s.len(), 0, 0); }
        c.publish(false).unwrap();
    };
    send(&mut c, b"prefix line unchanged across resize\r\nwrap part one at forty\r\ncontinuation tail\r\n");
    unsafe { th_capture_output(&mut c, std::ptr::null(), 0, 10, 80); }
    send(&mut c, b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026hprefix line unchanged across resize\r\nwrap part one at forty continuation tail\r\n\x1b[?2026l");
    send(&mut c, b"\x1b[?1049h\x1b[1;1H0000000000");
    for i in 0..8u8 {
        let ch = (b'A' + i) as char;
        send(&mut c, format!("\x1b[1;1H{}{}{}{}{}{}{}{}{}{}", ch, ch, ch, ch, ch, ch, ch, ch, ch, ch).as_bytes());
    }
    c.publish(true).unwrap();
    drop(c);
    let mut rx = Receiver::default();
    for (pi, pkt) in packets.iter().enumerate() {
        if let Err(e) = rx.receive(Some(&dst), pkt) {
            let wf = crate::pinot::wire::WireFrame::decode(&pkt[8..]).ok().flatten().map(|(w, _)| w);
            panic!("pkt {pi}/{}: {e:?} wf_tag={:?}", packets.len(), wf.as_ref().map(std::mem::discriminant));
        }
    }
    rx.seal().unwrap();
    let (a, b) = (chunks::open(&src).unwrap().0, chunks::open(&dst).unwrap().0);
    assert!(a.blocks.iter().flat_map(|x| &x.records).any(|r| !r.is_keyframe() && (r.flags & flags::LIVE_STEP) == 0));
    assert_eq!(a.encode().unwrap(), b.encode().unwrap());
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn shim_relays_thalt_switch_and_canonical_tail_ops() {
    use crate::pinot::{block::BeatOp, chunks, player::PinotPlayer};
    let tmp = std::env::temp_dir().join(format!("pinot-shim-thalt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let (src, dst) = (tmp.join("src.pinot"), tmp.join("dst.pinot"));
    unsafe extern "C" fn collect(ctx: *mut c_void, p: *const u8, n: usize) -> c_int {
        unsafe { (*(ctx as *mut Vec<Vec<u8>>)).push(std::slice::from_raw_parts(p, n).to_vec()); }
        0
    }
    let mut packets: Vec<Vec<u8>> = vec![];
    let ctx = (&mut packets as *mut Vec<Vec<u8>>).cast();
    let mut c = Capture::start(&src, 24, 120, 789, ctx, collect).unwrap();
    let send = |c: &mut Capture, s: &[u8]| {
        unsafe { th_capture_output(c, s.as_ptr(), s.len(), 0, 0); }
        c.publish(false).unwrap();
    };
    let ed3_frame = |cols: usize, lines: &[String]| -> Vec<u8> {
        let rule = "─".repeat(cols);
        let mut b = Vec::from(b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h".as_slice());
        for l in lines { b.extend_from_slice(format!("{l}\r\n").as_bytes()); }
        b.extend_from_slice(format!("Status\r\n{rule}\r\n> \r\n{rule}\r\nesc\x1b[2A\r\x1b[2C\x1b[?2026l").as_bytes());
        b
    };
    let mut wide: Vec<String> = (0..25).map(|i| format!("conv message {i:02} anchors session state")).collect();
    wide.push("The rain in Spain falls mainly on the plain".to_owned());
    let mut narrow = wide.clone();
    *narrow.last_mut().unwrap() = "The rain in Spain ...".to_owned();
    let mut verbose = Vec::new();
    for (i, l) in wide.iter().enumerate() {
        verbose.push(l.clone());
        verbose.push(format!("  VERBOSE_TRACE_{i:02}: inspected Cargo.toml"));
    }
    let init = format!("{}\r\nStatus\r\n{}\r\n> \r\n{}\r\nesc\x1b[2A\r\x1b[2C", wide.join("\r\n"), "─".repeat(120), "─".repeat(120));
    send(&mut c, init.as_bytes());
    unsafe { th_capture_output(&mut c, std::ptr::null(), 0, 24, 40); }
    send(&mut c, &ed3_frame(40, &narrow));
    unsafe { th_capture_output(&mut c, std::ptr::null(), 0, 24, 120); }
    send(&mut c, &ed3_frame(120, &wide));
    send(&mut c, &ed3_frame(120, &verbose));
    send(&mut c, &ed3_frame(120, &wide));
    c.publish(true).unwrap();
    drop(c);

    let mut rx = Receiver::default();
    for pkt in &packets { rx.receive(Some(&dst), pkt).unwrap(); }
    rx.seal().unwrap();
    let (a, b) = (chunks::open(&src).unwrap().0, chunks::open(&dst).unwrap().0);
    let has_thalt = |ar: &crate::pinot::archive::PinotArchive| {
        ar.blocks.iter().flat_map(|x| &x.records).flat_map(|r| &r.ops)
            .any(|op| matches!(op, BeatOp::ThaltSwitch { .. }))
    };
    let has_cut = |ar: &crate::pinot::archive::PinotArchive| {
        ar.blocks.iter().flat_map(|x| &x.records).flat_map(|r| &r.ops)
            .any(|op| matches!(op, BeatOp::LogicalReflow { op, .. } if op.stream.contains(&0xf3)))
    };
    assert!(has_thalt(&a) && has_cut(&a), "expected ThaltSwitch={} and 0xF3={} in source", has_thalt(&a), has_cut(&a));
    assert!(has_thalt(&b) && has_cut(&b), "expected ThaltSwitch={} and 0xF3={} in receiver", has_thalt(&b), has_cut(&b));
    assert_eq!(a.alts.len(), b.alts.len());
    let (mut pa, mut pb) = (PinotPlayer::from_archive(a.clone()), PinotPlayer::from_archive(b));
    let mut beats: Vec<u64> = a.blocks.iter().flat_map(|x| {
        x.records.iter().map(move |r| u64::from(x.block_index) * u64::from(crate::pinot::BLOCK_BEATS) + u64::from(r.beat_in_block))
    }).collect();
    beats.sort_unstable();
    for t in beats {
        pa.seek_beat(t).unwrap();
        pb.seek_beat(t).unwrap();
        assert_eq!(pa.active_thalt, pb.active_thalt, "beat {t} active_thalt");
        assert_eq!(pa.logical_head, pb.logical_head, "beat {t} logical_head");
        for id in 0..pa.logical_head as usize {
            assert_eq!(pa.get_line(id).map(|l| &l.text), pb.get_line(id).map(|l| &l.text), "beat {t} line {id}");
        }
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

// Private trace replay uses the same envelopes as the C shim. Supply
// PINOT_RAW_DIR explicitly so a checkout doesn't need user transcripts.
#[test]
#[ignore = "requires local .pnraw fixtures"]
fn compare_relay_fixtures() {
    use crate::pinot::{
        chunks,
        player::PinotPlayer,
        raw_beat::{RawBeatRecord, RawBeatStream},
        BLOCK_BEATS,
    };
    let dir = std::env::var("PINOT_RAW_DIR").unwrap();
    let tmp = std::env::temp_dir().join(format!("pinot-rx-{}", std::process::id()));
    std::fs::create_dir(&tmp).unwrap();
    for item in std::fs::read_dir(&dir).unwrap() {
        let item = item.unwrap();
        if !item.file_name().to_string_lossy().ends_with(".pnraw") {
            continue;
        }
        let raw = RawBeatStream::decode(&std::fs::read(item.path()).unwrap()).unwrap();
        let dst = tmp.join(item.file_name());
        let mut c = HolderCore::new(raw.rows, raw.cols, Codec::Stored, ());
        let mut t = 0;
        let mut rx = Receiver::default();
        let mut flags = None;
        let mut bytes = 0;
        let mut tid = 0;
        let mut links = 0;
        for msg in raw.records {
            let mut finish = false;
            match msg {
                RawBeatRecord::VtOut { bytes, .. } => {
                    c.on_pty_output(&bytes);
                    continue;
                }
                RawBeatRecord::Resize { rows, cols, .. } => {
                    c.vt.on_resize(&mut c.rec, rows, cols);
                    c.beat_dirty = true;
                    continue;
                }
                RawBeatRecord::Input { .. } => continue,
                RawBeatRecord::End { .. } => {
                    c.vt.finish(&mut c.rec);
                    finish = true
                }
                RawBeatRecord::Beat => {}
            }
            let mut send = |f: WireFrame| {
                for mut pkt in f.encode_packets(&mut tid) {
                    pkt.splice(..0, 1u64.to_le_bytes());
                    bytes += pkt.len();
                    rx.receive(Some(&dst), &pkt)
                        .unwrap_or_else(|e| panic!("{:?} beat {t} {e}", item.file_name()));
                }
            };
            let frame = c.try_commit_beat_at(t * BEAT_NS);
            let w = c.welcome();
            if flags != Some(w.term_modes) {
                flags = Some(w.term_modes);
                send(WireFrame::Welcome(w));
            }
            if let Some(f) = frame {
                let table = &c.rec.logical.osc8;
                if links != table.len() {
                    links = table.len();
                    send(WireFrame::History(encode_history_slice(c.rec.active_thalt(), 0, table, &[])));
                }
                let mut buf = vec![];
                f.encode(&mut buf);
                send(c.timed_live_frame(c.rec.beat, buf));
            }
            if finish {
                break;
            }
            t += 1;
        }
        rx.seal().unwrap();
        let mut reference = PinotPlayer::from_archive(c.rec.finish());
        let mut arrived = PinotPlayer::from_archive(chunks::open(&dst).unwrap().0);
        let mut count = 0;
        let mut bad = 0;
        for b in &c.rec.finish().blocks {
            for r in b.records.iter().rev() {
                let t =
                    u64::from(b.block_index) * u64::from(BLOCK_BEATS) + u64::from(r.beat_in_block);
                reference.seek_beat(t).unwrap();
                arrived.seek_beat(t).unwrap();
                count += 1;
                if reference.compose_native() != arrived.compose_native()
                    || reference.spatial != arrived.spatial
                    || reference.mouse_mode != arrived.mouse_mode
                {
                    bad += 1
                }
            }
        }
        println!(
            "{:?} shim_payload_bytes={bytes} frames={count} mismatches={bad}",
            item.file_name()
        );
        assert_eq!(bad, 0);
    }
    std::fs::remove_dir_all(tmp).unwrap();
}
