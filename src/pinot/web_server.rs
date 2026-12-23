//! Zero-Tokio HTTP/1.1 + RFC 6455 WebSocket server polled inside `run_holder`.
//!
//! Serves the embedded live WebGL player page on `GET /?key=<k>` (or `403` on
//! invalid/missing key) and upgrades `GET /ws?key=<k>` to binary RFC 6455 frames
//! carrying `PNSTRM01` packets (`control_key` => `ROLE_CONTROL`, `watch_key` => `0`).

use super::input_encode::MouseDragState;
use super::pty_unix::set_nonblocking;
use super::web_http::{
    http_ws_response, parse_http_upgrade, query_param, ws_decode_frame, ws_encode_binary, WebKeys,
};
use super::wire::{caps, DnEvent, WireFrame};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;

pub struct WebClient {
    pub id: u64,
    pub stream: TcpStream,
    pub rx: Vec<u8>,
    pub wire_rx: Vec<u8>,
    pub reasm: super::wire_frag::WireReassembler,
    pub tx: Vec<u8>,
    pub upgraded: bool,
    pub client_caps: u8,
    pub scroll_up: usize,
    pub drag: MouseDragState,
    pub next_frag_id: u32,
    pub detached: bool,
    pub closed: bool,
}

impl WebClient {
    pub fn queue_wire(&mut self, frame: &WireFrame) {
        if self.upgraded {
            for pkt in frame.encode_packets(&mut self.next_frag_id) {
                self.tx.extend_from_slice(&ws_encode_binary(&pkt));
            }
        }
    }

    pub fn queue_raw(&mut self, bytes: &[u8]) {
        if self.upgraded {
            self.tx.extend_from_slice(&ws_encode_binary(bytes));
        }
    }

    pub fn flush_tx(&mut self) {
        while !self.tx.is_empty() {
            match self.stream.write(&self.tx) {
                Ok(0) => {
                    self.closed = true;
                    break;
                }
                Ok(n) => {
                    self.tx.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.closed = true;
                    break;
                }
            }
        }
    }
}

pub struct WebServer {
    pub listener: TcpListener,
    pub addr: SocketAddr,
    pub keys: WebKeys,
    pub clients: Vec<WebClient>,
    pub resize_owner_id: Option<u64>,
    next_client_id: u64,
}

/// Normalize `--web` argument (`"8080"` -> `"127.0.0.1:8080"`, `"0.0.0.0:0"` -> `"0.0.0.0:0"`).
pub fn normalize_bind_addr(spec: &str) -> String {
    if spec.contains(':') {
        spec.to_owned()
    } else {
        format!("127.0.0.1:{spec}")
    }
}

impl WebServer {
    pub fn bind(spec: &str) -> io::Result<Self> {
        let addr_str = normalize_bind_addr(spec);
        let listener = TcpListener::bind(&addr_str)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let keys = WebKeys::generate()?;
        Ok(Self {
            listener,
            addr,
            keys,
            clients: Vec::new(),
            resize_owner_id: None,
            next_client_id: 1,
        })
    }

    pub fn accept_ready(&mut self) {
        while let Ok((stream, _)) = self.listener.accept() {
            let _ = stream.set_nodelay(true);
            let _ = set_nonblocking(stream.as_raw_fd());
            let id = self.next_client_id;
            self.next_client_id = self.next_client_id.saturating_add(1);
            self.clients.push(WebClient {
                id,
                stream,
                rx: Vec::new(),
                wire_rx: Vec::new(),
                reasm: super::wire_frag::WireReassembler::new(),
                tx: Vec::new(),
                upgraded: false,
                client_caps: 0,
                scroll_up: 0,
                drag: MouseDragState::default(),
                next_frag_id: 1,
                detached: false,
                closed: false,
            });
        }
    }

    pub fn broadcast(&mut self, frame: &WireFrame, skip_detached: bool) {
        let mut id = 1u32;
        self.broadcast_packets(&frame.encode_packets(&mut id), skip_detached);
    }

    pub fn broadcast_packets(&mut self, packets: &[Vec<u8>], skip_detached: bool) {
        for pkt in packets {
            let ws = ws_encode_binary(pkt);
            for c in &mut self.clients {
                if c.upgraded && !(skip_detached && c.detached) {
                    c.tx.extend_from_slice(&ws);
                }
            }
        }
    }

    /// Send `DN_TIMED_FRAME` packets to all `WANT_TIMED_FRAMES` WS clients even
    /// while detached (so live baseline + timeline keep advancing), and legacy
    /// `DN_FRAME` packets only to non-timed attached clients.
    pub fn broadcast_timed_packets(&mut self, timed_packets: &[Vec<u8>], legacy_packets: &[Vec<u8>]) {
        let timed_ws: Vec<Vec<u8>> = timed_packets.iter().map(|p| ws_encode_binary(p)).collect();
        let legacy_ws: Vec<Vec<u8>> = legacy_packets.iter().map(|p| ws_encode_binary(p)).collect();
        for c in &mut self.clients {
            if !c.upgraded {
                continue;
            }
            if (c.client_caps & caps::WANT_TIMED_FRAMES) != 0 {
                for ws in &timed_ws {
                    c.tx.extend_from_slice(ws);
                }
            } else if !c.detached {
                for ws in &legacy_ws {
                    c.tx.extend_from_slice(ws);
                }
            }
        }
    }

    pub fn has_pending_tx(&self) -> bool {
        self.clients.iter().any(|c| !c.tx.is_empty() && !c.closed)
    }

    /// Process a readable/writable web client and return `(newly_upgraded, decoded_frames)`.
    pub fn service_client(
        &mut self,
        idx: usize,
        revents: i16,
        buf: &mut [u8],
    ) -> (bool, Vec<WireFrame>) {
        let mut upgraded_now = false;
        let mut frames = Vec::new();
        let c = &mut self.clients[idx];
        if (revents & libc::POLLOUT) != 0 && !c.tx.is_empty() {
            c.flush_tx();
        }
        if (revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) == 0 {
            return (false, frames);
        }
        match c.stream.read(buf) {
            Ok(0) => {
                c.closed = true;
                return (false, frames);
            }
            Ok(n) => c.rx.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => {
                c.closed = true;
                return (false, frames);
            }
        }

        if !c.upgraded {
            if !c.rx.windows(4).any(|w| w == b"\r\n\r\n") {
                if c.rx.len() > 16 * 1024 {
                    c.closed = true;
                }
                return (false, frames);
            }
            let Some((target, ws_key)) = parse_http_upgrade(&c.rx) else {
                c.tx.extend_from_slice(&http_response(400, "Bad Request", "text/plain", b"bad request"));
                c.flush_tx();
                c.closed = true;
                return (false, frames);
            };
            let key = query_param(&target, "key").unwrap_or("");
            let Some(is_control) = self.keys.authorize(key) else {
                c.tx.extend_from_slice(&http_response(403, "Forbidden", "text/plain", b"forbidden"));
                c.flush_tx();
                c.closed = true;
                return (false, frames);
            };
            let want_catchup = query_param(&target, "catchup") == Some("1");
            let route = target.split('?').next().unwrap_or("/");
            c.rx.clear();
            if route == "/ws" {
                let Some(wk) = ws_key else {
                    c.tx.extend_from_slice(&http_response(400, "Bad Request", "text/plain", b"missing ws key"));
                    c.flush_tx();
                    c.closed = true;
                    return (false, frames);
                };
                c.tx.extend_from_slice(&http_ws_response(&wk));
                c.upgraded = true;
                let extra = if want_catchup { caps::WANT_CATCHUP } else { 0 };
                c.client_caps = extra | if is_control {
                    if self.resize_owner_id.is_none() {
                        self.resize_owner_id = Some(c.id);
                    }
                    caps::ROLE_CONTROL
                        | caps::WANT_SUBBEAT
                        | caps::WANT_MOUSE_OVERLAY
                        | caps::WANT_TIMED_FRAMES
                } else {
                    caps::WANT_SUBBEAT | caps::WANT_TIMED_FRAMES
                };
                upgraded_now = true;
            } else {
                let page = live_player_html(key, is_control);
                c.tx.extend_from_slice(&http_response(
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    page.as_bytes(),
                ));
                c.flush_tx();
                c.closed = true;
            }
            return (upgraded_now, frames);
        }

        while let Some((opcode, payload, used)) = ws_decode_frame(&c.rx) {
            c.rx.drain(..used);
            match opcode {
                0x2 => {
                    c.wire_rx.extend_from_slice(&payload);
                    loop {
                        match c.reasm.decode_next(&mut c.wire_rx) {
                            Ok(Some(wf)) => {
                                // Browser WS clients must never inject spool replication/reap frames.
                                if matches!(
                                    wf,
                                    WireFrame::SpoolChunk { .. }
                                        | WireFrame::CtrlSpoolAck(_)
                                        | WireFrame::CtrlTombstoneReap(_)
                                ) {
                                    continue;
                                }
                                if matches!(wf, WireFrame::CtrlResize { .. })
                                    && self.resize_owner_id != Some(c.id)
                                {
                                    continue;
                                }
                                frames.push(wf);
                            }
                            Ok(None) => break,
                            Err(_) => {
                                c.wire_rx.clear();
                                c.reasm.reset();
                                break;
                            }
                        }
                    }
                }
                0x8 => {
                    // WS Close
                    c.tx.extend_from_slice(&[0x88, 0x00]);
                    c.flush_tx();
                    c.closed = true;
                    break;
                }
                0x9 => {
                    // WS Ping -> Pong
                    let mut pong = Vec::with_capacity(2 + payload.len());
                    pong.push(0x8a);
                    pong.push(payload.len().min(125) as u8);
                    pong.extend_from_slice(&payload[..payload.len().min(125)]);
                    c.tx.extend_from_slice(&pong);
                }
                _ => {}
            }
        }
        (upgraded_now, frames)
    }

    /// Drop closed clients and promote the first surviving control client to resize owner.
    pub fn prune_closed(&mut self) {
        self.clients.retain(|c| !c.closed);
        let owner_alive = self
            .resize_owner_id
            .is_some_and(|oid| self.clients.iter().any(|c| c.id == oid));
        if !owner_alive {
            self.resize_owner_id = None;
            if let Some(next) = self
                .clients
                .iter_mut()
                .find(|c| c.upgraded && (c.client_caps & caps::ROLE_CONTROL) != 0)
            {
                self.resize_owner_id = Some(next.id);
                next.queue_wire(&WireFrame::Event(DnEvent::ResizeOwner(true)));
                next.flush_tx();
            }
        }
    }
}

fn http_response(code: u16, reason: &str, ctype: &str, body: &[u8]) -> Vec<u8> {
    let s = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    let mut out = s.into_bytes();
    out.extend_from_slice(body);
    out
}

/// Write the shared unified flat-terminal live player `<section>` for both
/// `pinotcord --web` and `backmux web`. Works in both `PLAYER=1` and `PLAYER=0`.
pub fn write_live_player_section(
    out: &mut dyn std::io::Write,
    ws_url: &str,
    is_control: bool,
    is_resize_owner: bool,
    include_crt_views: bool,
) -> crate::Result<()> {
    use crate::rec::html::{
        json_string, write_markup, HtmlOptions, Theme, HTML_CTRL_ALL, HTML_CTRL_CRT,
        HTML_NO_POINTER, HTML_STREAM, VIEW_CLASSIC, VIEW_LCD, VIEW_STUDIO, VIEW_TERMINAL,
        VIEW_WIDE,
    };
    use crate::rec::player_write_live_scripts;
    use crate::Error;

    let use_crt = include_crt_views && cfg!(feature = "player");
    let visible_controls = if use_crt {
        HTML_CTRL_ALL
    } else {
        HTML_CTRL_ALL & !HTML_CTRL_CRT
    };
    let opts = HtmlOptions {
        views: if use_crt {
            VIEW_TERMINAL | VIEW_CLASSIC | VIEW_STUDIO | VIEW_WIDE | VIEW_LCD
        } else {
            VIEW_TERMINAL
        },
        controls: visible_controls | HTML_STREAM | HTML_NO_POINTER,
        initial_font: Some(0),
        control_visibility: Some("button".to_owned()),
        aspect_ratio: Some("fit-browser".to_owned()),
        embed_filter: true,
        ..HtmlOptions::default()
    };
    write_markup(out, false, &opts)?;
    let theme_b64 = super::web_http::base64_encode(&Theme::default().pack_bytes());
    writeln!(
        out,
        "<script type=\"application/json\" data-th-head>{{\"theme\":{},\"from\":0,\"to\":0,\"format\":\"pinot002\",\"live\":true,\"wsUrl\":{},\"control\":{},\"resizeOwner\":{},\"controlVisibility\":\"button\",\"controls\":{visible_controls},\"font\":\"fit\",\"aspect\":\"fit-browser\"}}</script>",
        json_string(&theme_b64),
        json_string(ws_url),
        if is_control { "true" } else { "false" },
        if is_resize_owner { "true" } else { "false" },
    )
    .map_err(|_| Error::Io)?;
    player_write_live_scripts(out, use_crt)
}

/// Render the embedded unified live player HTML page (exposed for wire-framing tests).
pub fn render_live_player_html(key: &str, is_control: bool) -> String {
    live_player_html(key, is_control)
}

fn live_player_html(key: &str, is_control: bool) -> String {
    let mode_label = if is_control { "CONTROL" } else { "WATCH" };
    let ws_url = format!("/ws?key={key}");
    let mut out = Vec::new();
    let _ = writeln!(
        out,
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>pinotcord · {mode_label}</title>\
<style>html,body{{margin:0;padding:0;width:100vw;height:100dvh;overflow:hidden;background:#080a0c}}\
body>[data-th-recording]{{width:100vw;height:100dvh;max-height:none}}</style></head>\
<body data-th-standalone>"
    );
    let _ = write_live_player_section(
        &mut out,
        &ws_url,
        is_control,
        is_control,
        cfg!(feature = "player"),
    );
    let _ = writeln!(out, "</body></html>");
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_live_player_section_emits_unified_markup_and_head() {
        for include_crt in [false, true] {
            let mut buf = Vec::new();
            write_live_player_section(&mut buf, "/ws?key=abc", true, false, include_crt).unwrap();
            let html = String::from_utf8(buf).unwrap();
            assert!(html.contains("<section data-th-recording"));
            assert!(html.contains("\"format\":\"pinot002\""));
            assert!(html.contains("\"live\":true"));
            assert!(html.contains("\"wsUrl\":\"/ws?key=abc\""));
            assert!(html.contains("\"control\":true"));
            assert!(html.contains("\"resizeOwner\":false"));
            assert!(html.contains("const packed='"));
            assert!(html.contains("</section>"));
        }
    }

    #[cfg(not(feature = "player"))]
    #[test]
    fn player_disabled_keeps_export_html_unsupported_while_live_works() {
        let arch = super::super::archive::PinotArchive::new(4, 16, super::super::Codec::Stored);
        assert_eq!(
            super::super::export::export_html(&arch, "t").unwrap_err(),
            crate::Error::Unsupported
        );
    }
}
