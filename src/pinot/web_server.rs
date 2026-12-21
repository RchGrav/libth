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
use super::wire::{caps, WireFrame};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;

pub struct WebClient {
    pub stream: TcpStream,
    pub rx: Vec<u8>,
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
        })
    }

    pub fn accept_ready(&mut self) {
        while let Ok((stream, _)) = self.listener.accept() {
            let _ = stream.set_nodelay(true);
            let _ = set_nonblocking(stream.as_raw_fd());
            self.clients.push(WebClient {
                stream,
                rx: Vec::new(),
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
                c.client_caps = if is_control {
                    caps::ROLE_CONTROL | caps::WANT_SUBBEAT | caps::WANT_MOUSE_OVERLAY
                } else {
                    caps::WANT_SUBBEAT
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
                    let mut p = payload.as_slice();
                    while let Ok(Some((wf, n))) = WireFrame::decode(p) {
                        frames.push(wf);
                        p = &p[n..];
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

/// Render the embedded live WebGL player HTML page (exposed for wire-framing tests).
pub fn render_live_player_html(key: &str, is_control: bool) -> String {
    live_player_html(key, is_control)
}

fn live_player_html(key: &str, is_control: bool) -> String {
    let mode_label = if is_control { "CONTROL" } else { "WATCH" };
    let esc_key = key.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>pinotcord · {mode_label}</title>\
<style>body{{margin:0;background:#080a0c;color:#e5e7eb;font:13px monospace}}\
header{{display:flex;gap:12px;align-items:center;padding:6px 12px;background:#11151d;border-bottom:1px solid #263042}}\
#live{{background:#1b2434;color:#6ee7b7;border:1px solid #334155;padding:2px 8px;cursor:pointer}}\
#ime{{position:fixed;left:-9999px;top:0;width:1px;height:1px;opacity:0}}\
#stage{{padding:12px;white-space:pre}}</style></head>\
<body><header><strong>pinotcord</strong><span>{mode_label}</span><button id=\"live\">● LIVE</button><span id=\"st\">connecting…</span></header>\
<div id=\"stage\"></div><textarea id=\"ime\" aria-label=\"Terminal input\"></textarea>\
<script>const ws=new WebSocket((location.protocol==='https:'?'wss://':'ws://')+location.host+'/ws?key={esc_key}');\
ws.binaryType='arraybuffer';const st=document.getElementById('st'),ime=document.getElementById('ime');\
ws.onopen=()=>{{st.textContent='connected ({mode_label})';}};\
ws.onclose=()=>{{st.textContent='closed';}};\
function upText(s){{const b=new TextEncoder().encode(s);const h=[0x20];let n=b.length;while(n>=128){{h.push((n&0x7f)|0x80);n>>>=7;}}h.push(n);const p=new Uint8Array(h.length+b.length);p.set(h,0);p.set(b,h.length);return p;}}\
document.getElementById('live').onclick=()=>{{if(ws.readyState===1)ws.send(new Uint8Array([0x45,0x00]));}};\
if({}){{document.addEventListener('keydown',e=>{{if(e.key.length===1&&!e.ctrlKey&&!e.metaKey&&ws.readyState===1){{ws.send(upText(e.key));}}}});\
ime.addEventListener('compositionend',e=>{{if(e.data&&ws.readyState===1){{ws.send(upText(e.data));ime.value='';}}}});}}</script></body></html>\n",
        if is_control { "true" } else { "false" }
    )
}
