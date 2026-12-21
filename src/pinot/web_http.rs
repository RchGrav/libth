//! Section 9 zero-Tokio HTTP/1.1 + RFC 6455 WebSocket server helpers.
//!
//! Pure `std` Rust — zero Tokio, zero axum, zero hyper, zero TLS crates.
//! Includes pure-Rust SHA-1 + Base64 for RFC 6455 `Sec-WebSocket-Accept`,
//! `/dev/urandom` capability keys (`control_key` / `watch_key`), and binary
//! WebSocket framing carrying `PNSTRM01` packets unmodified.

use std::io::{self, Read};

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Capability key pair granting interactive control vs read-only watch access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebKeys {
    pub control_key: String,
    pub watch_key: String,
}

impl WebKeys {
    pub fn generate() -> io::Result<Self> {
        Ok(Self {
            control_key: random_hex(16)?,
            watch_key: random_hex(16)?,
        })
    }

    /// Resolve a query key to `Some(is_control)` or `None` if unauthorized.
    pub fn authorize(&self, supplied: &str) -> Option<bool> {
        if ct_eq(supplied.as_bytes(), self.control_key.as_bytes()) {
            Some(true)
        } else if ct_eq(supplied.as_bytes(), self.watch_key.as_bytes()) {
            Some(false)
        } else {
            None
        }
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random_hex(bytes: usize) -> io::Result<String> {
    let mut raw = vec![0u8; bytes];
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(&mut raw)?;
    let mut out = String::with_capacity(bytes * 2);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in raw {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

/// Compute RFC 6455 `Sec-WebSocket-Accept` from `Sec-WebSocket-Key`.
pub fn ws_accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID);
    base64_encode(&sha1(&input))
}

/// Parse an HTTP/1.1 GET request target and optional `Sec-WebSocket-Key`.
pub fn parse_http_upgrade(req: &[u8]) -> Option<(String, Option<String>)> {
    let text = std::str::from_utf8(req).ok()?;
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let path = parts.next()?.to_owned();
    let mut ws_key = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = Some(v.trim().to_owned());
            }
        }
    }
    Some((path, ws_key))
}

/// Build an RFC 6455 `101 Switching Protocols` response.
pub fn http_ws_response(client_key: &str) -> Vec<u8> {
    let accept = ws_accept_key(client_key);
    format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    )
    .into_bytes()
}

/// Build a server->client unmasked RFC 6455 binary frame (`opcode = 0x2`).
pub fn ws_encode_binary(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    out.push(0x82); // FIN | binary
    if payload.len() <= 125 {
        out.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        out.push(126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// Decode one RFC 6455 frame returning `(opcode, payload, bytes_consumed)`.
pub fn ws_decode_frame(src: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    if src.len() < 2 {
        return None;
    }
    let opcode = src[0] & 0x0f;
    let masked = (src[1] & 0x80) != 0;
    let mut off = 2usize;
    let len = match src[1] & 0x7f {
        126 => {
            if src.len() < off + 2 { return None; }
            let n = u16::from_be_bytes([src[off], src[off + 1]]) as usize;
            off += 2;
            n
        }
        127 => {
            if src.len() < off + 8 { return None; }
            let n = u64::from_be_bytes(src[off..off + 8].try_into().ok()?) as usize;
            off += 8;
            n
        }
        n => n as usize,
    };
    let mask = if masked {
        if src.len() < off + 4 { return None; }
        let m = [src[off], src[off + 1], src[off + 2], src[off + 3]];
        off += 4;
        Some(m)
    } else {
        None
    };
    if src.len() < off + len {
        return None;
    }
    let mut payload = src[off..off + len].to_vec();
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Some((opcode, payload, off + len))
}

/// Extract query parameter `key` value from a URL path like `/ws?key=abc&x=1`.
pub fn query_param<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    let (_, query) = path.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == name {
                return Some(v);
            }
        }
    }
    None
}

/// Compact pure-Rust FIPS 180-4 SHA-1 (used only for RFC 6455 handshake).
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            *slot = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc_u32),
                _ => (b ^ c ^ d, 0xca62_c1d6u32),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

pub fn base64_encode(src: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(src.len().div_ceil(3) * 4);
    for chunk in src.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}
