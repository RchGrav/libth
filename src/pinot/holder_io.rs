//! Client framing, outcome routing, and timed/legacy broadcast helpers for `holder_loop`.

use super::holder::{ClientOutcome, HolderConfig, HolderCore};
use super::hooks::HolderHooks;
use super::input_encode::MouseDragState;
use super::live_seek::seek_recorder_tick;
use super::pty_unix::PtyChild;
use super::stdio_cord::{export_with_format, SpoolTracker, StdioCord};
use super::web_server::WebServer;
use super::wire::{caps, DnEvent, TimedFrameKind, WireFrame};
use super::Tick;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

pub(super) struct UnixClient {
    pub stream: UnixStream,
    pub rx: Vec<u8>,
    pub reasm: super::wire_frag::WireReassembler,
    pub tx: Vec<u8>,
    pub client_caps: Option<u8>,
    pub scroll_up: usize,
    pub drag: MouseDragState,
    pub next_frag_id: u32,
    pub detached: bool,
    pub closed: bool,
}

impl UnixClient {
    pub fn queue_frame(&mut self, f: &WireFrame) {
        for pkt in f.encode_packets(&mut self.next_frag_id) {
            self.tx.extend_from_slice(&pkt);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_outcome<H: HolderHooks>(
    core: &mut HolderCore<H>,
    child: &PtyChild,
    cfg: &HolderConfig,
    spool: Option<&mut SpoolTracker>,
    client_caps: u8,
    allow_spool: bool,
    res: ClientOutcome,
    detached: &mut bool,
    out_frames: &mut Vec<WireFrame>,
) -> bool {
    if let Some((r, cols, x, y)) = res.resize {
        child.resize(r, cols, x, y);
    }
    if let Some(sig) = res.signal {
        child.signal(i32::from(sig));
    }
    let mut reap = false;
    if allow_spool {
        if let Some(off) = res.spool_ack {
            if let Some(sp) = spool {
                let _ = sp.dir.ack_durable(off);
            }
        }
        reap = res.tombstone_reap.is_some();
    }
    let timed = (client_caps & caps::WANT_TIMED_FRAMES) != 0;
    if let Some(tick) = res.seek {
        if timed {
            if let Ok(tf) = core.timed_seek_frame(tick) {
                *detached = true;
                out_frames.push(tf);
            }
        } else if let Ok(sf) = seek_recorder_tick(&core.rec, Tick(tick)) {
            *detached = true;
            out_frames.push(WireFrame::Dict(sf.dict_bytes));
            out_frames.push(WireFrame::Frame(sf.frame_bytes));
        }
    }
    if res.live {
        *detached = false;
        if timed {
            out_frames.push(core.timed_resync_frame(TimedFrameKind::LiveResync));
        } else {
            let [_, dict_f, kf_f] = core.bootstrap_frames();
            out_frames.push(dict_f);
            out_frames.push(kf_f);
        }
    }
    if let Some((slot, before, count)) = res.history {
        out_frames.push(core.history_frame(slot, before, count));
    }
    if let Some(fmt) = res.export {
        if let Some(base) = &cfg.out_path {
            if let Ok(path) = export_with_format(core, base, fmt) {
                out_frames.push(WireFrame::Event(DnEvent::ExportReady(path)));
            }
        }
    }
    core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
    reap
}

pub(super) fn attach_history_frames<H: HolderHooks>(core: &HolderCore<H>) -> Vec<WireFrame> {
    let mut out = Vec::new();
    for slot in core.rec.resident_thalt_slots() {
        let lines = if slot == core.rec.active_thalt {
            core.rec.logical.lines.as_slice()
        } else {
            core.rec.thalt_slots.get(slot as usize).map_or(&[][..], Vec::as_slice)
        };
        if !lines.is_empty() {
            let skip = if slot == 0 {
                usize::from(core.rec.logical.inherited_rows).min(lines.len())
            } else {
                0
            };
            out.push(WireFrame::History(super::wire::encode_history_slice(
                slot,
                skip as u64,
                &core.rec.logical.osc8,
                &lines[skip..],
            )));
        }
    }
    out
}

pub(super) fn bootstrap_unix_client<H: HolderHooks>(
    core: &HolderCore<H>,
    client: &mut UnixClient,
    cb: u8,
    spool: Option<&SpoolTracker>,
    writer: Option<&super::chunks::ChunkWriter>,
) {
    if (cb & (caps::WANT_TIMED_FRAMES | caps::WANT_CATCHUP))
        == (caps::WANT_TIMED_FRAMES | caps::WANT_CATCHUP)
    {
        for cf in core.catchup_frames() {
            client.queue_frame(&cf);
        }
    } else if (cb & caps::WANT_TIMED_FRAMES) != 0 {
        client.queue_frame(&WireFrame::Welcome(core.welcome()));
        for hf in attach_history_frames(core) {
            client.queue_frame(&hf);
        }
        client.queue_frame(&core.timed_resync_frame(TimedFrameKind::LiveResync));
    } else {
        for bf in core.bootstrap_frames() {
            client.queue_frame(&bf);
        }
        for hf in attach_history_frames(core) {
            client.queue_frame(&hf);
        }
    }
    if let Some(Ok(Some((hour, data)))) = writer.map(|w| w.active_sidecar()) {
        client.queue_frame(&WireFrame::Sidecar { hour, data });
    }
    if let Some(sp) = spool {
        for sf in sp.pending_frames() {
            client.queue_frame(&sf);
        }
    }
}

pub(super) fn broadcast_beat<H: HolderHooks>(
    core: &HolderCore<H>,
    clients: &mut [UnixClient],
    web: Option<&mut WebServer>,
    stdio: Option<&mut StdioCord>,
    next_frag_id: &mut u32,
    rec_bytes: Vec<u8>,
) {
    let legacy = WireFrame::Frame(rec_bytes.clone());
    let timed = core.timed_live_frame(core.rec.beat, rec_bytes);
    let legacy_pkts = legacy.encode_packets(next_frag_id);
    let timed_pkts = timed.encode_packets(next_frag_id);

    for c in clients {
        let Some(cb) = c.client_caps else { continue };
        if (cb & caps::WANT_TIMED_FRAMES) != 0 {
            for pkt in &timed_pkts {
                c.tx.extend_from_slice(pkt);
            }
        } else if !c.detached {
            for pkt in &legacy_pkts {
                c.tx.extend_from_slice(pkt);
            }
        }
    }
    if let Some(w) = web {
        w.broadcast_timed_packets(&timed_pkts, &legacy_pkts);
    }
    if let Some(s) = stdio {
        if !s.closed {
            if (s.caps() & caps::WANT_TIMED_FRAMES) != 0 {
                for pkt in &timed_pkts {
                    s.tx.extend_from_slice(pkt);
                }
                s.flush_tx();
            } else if !s.detached {
                for pkt in &legacy_pkts {
                    s.tx.extend_from_slice(pkt);
                }
                s.flush_tx();
            }
        }
    }
}

pub(super) fn broadcast_event(
    clients: &mut [UnixClient],
    web: Option<&mut WebServer>,
    stdio: Option<&mut StdioCord>,
    next_frag_id: &mut u32,
    frame: &WireFrame,
) {
    let packets = frame.encode_packets(next_frag_id);
    for c in clients {
        if c.client_caps.is_some() {
            for pkt in &packets {
                c.tx.extend_from_slice(pkt);
            }
        }
    }
    if let Some(w) = web {
        w.broadcast_packets(&packets, false);
    }
    if let Some(s) = stdio {
        if !s.closed {
            for pkt in &packets {
                s.tx.extend_from_slice(pkt);
            }
            s.flush_tx();
        }
    }
}

/// Broadcast spool chunks strictly to Unix/stdio control links, never browser WS clients.
pub(super) fn broadcast_spool(
    clients: &mut [UnixClient],
    stdio: Option<&mut StdioCord>,
    next_frag_id: &mut u32,
    frame: &WireFrame,
) {
    let packets = frame.encode_packets(next_frag_id);
    for c in clients {
        if c.client_caps.is_some() {
            for pkt in &packets {
                c.tx.extend_from_slice(pkt);
            }
        }
    }
    if let Some(s) = stdio {
        if !s.closed {
            for pkt in &packets {
                s.tx.extend_from_slice(pkt);
            }
            s.flush_tx();
        }
    }
}

pub(super) fn flush_all_clients(
    clients: &mut [UnixClient],
    mut web: Option<&mut WebServer>,
    mut stdio: Option<&mut StdioCord>,
    budget: Duration,
) {
    let deadline = Instant::now() + budget;
    loop {
        let mut pending = false;
        for c in clients.iter_mut() {
            if !c.closed && !c.tx.is_empty() {
                match c.stream.write(&c.tx) {
                    Ok(n) => {
                        c.tx.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => c.closed = true,
                }
                if !c.closed && !c.tx.is_empty() {
                    pending = true;
                }
            }
        }
        if let Some(w) = web.as_deref_mut() {
            for c in &mut w.clients {
                if !c.closed && !c.tx.is_empty() {
                    c.flush_tx();
                    if !c.closed && !c.tx.is_empty() {
                        pending = true;
                    }
                }
            }
        }
        if let Some(s) = stdio.as_deref_mut() {
            if !s.closed && !s.tx.is_empty() {
                s.flush_tx();
                if !s.closed && !s.tx.is_empty() {
                    pending = true;
                }
            }
        }
        if !pending || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
