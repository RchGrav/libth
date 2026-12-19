//! Transport-agnostic packet framing (`T6` + CRC32C) and input backchannel wire types.

use std::io::{Read, Write};

use super::super::{put_var, Rd, LAYERS};
use crate::crc::crc32c;
use crate::zstd_native::{compress, decompress};
use crate::{Error, Result};

/// Optional 8-byte stream greeting written once at connection start.
pub const STREAM_MAGIC: &[u8; 8] = b"THSTRM06";

const PACKET_MAGIC: [u8; 2] = *b"T6";
const MAX_PACKET_LEN: usize = 16 * 1024 * 1024;
const FLAG_ZSTD: u8 = 1;

pub const CAP_INPUT_KEYS: u32 = 1 << 0;
pub const CAP_INPUT_MOUSE: u32 = 1 << 1;
pub const CAP_RESIZE: u32 = 1 << 2;
pub const CAP_COMPOSITOR: u32 = 1 << 4;
pub const CAP_COMPOSITOR_NO_FX: u32 = 1 << 5;

const TAG_SERVER_HELLO: u8 = 0x01;
const TAG_BOOTSTRAP: u8 = 0x02;
const TAG_TAIL_DELTA: u8 = 0x03;
const TAG_CHUNK_SEALED: u8 = 0x04;
const TAG_PONG: u8 = 0x06;
const TAG_END: u8 = 0x07;

const TAG_CLIENT_HELLO: u8 = 0x81;
const TAG_INPUT: u8 = 0x82;
const TAG_PING: u8 = 0x83;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerHello {
    pub origin_ns: u64,
    pub rows: u16,
    pub cols: u16,
    pub capabilities: u32,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientHello {
    pub want_bootstrap: bool,
    pub readonly: bool,
    pub rows: u16,
    pub cols: u16,
}

/// Instant mid-stream state allowing a late joiner to attach at `tail_offset`
/// inside an open Format 6 chunk without replaying earlier moves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bootstrap {
    pub chunk_start_ns: u64,
    pub slice_count: u8,
    pub beat_in_slice: u32,
    pub tail_offset: u32,
    pub base_glyphs: u32,
    pub inside_change: bool,
    pub pen_set: [u32; LAYERS],
    pub pen_page: u32,
    pub pen_xor: bool,
    pub pen_last: Option<u32>,
    pub defined_glyphs: Vec<Vec<u8>>,
    pub current_frame: Vec<u8>,
    pub full_keyframe: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl KeyModifiers {
    pub fn to_bits(self) -> u8 {
        u8::from(self.shift) | (u8::from(self.alt) << 1) | (u8::from(self.ctrl) << 2)
    }
    pub fn from_bits(b: u8) -> Self {
        Self { shift: b & 1 != 0, alt: b & 2 != 0, ctrl: b & 4 != 0 }
    }
    fn xterm_param(self) -> u8 {
        1 + self.to_bits()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press(MouseButton),
    Release(MouseButton),
    Drag(MouseButton),
    Move,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    /// Zero-based column.
    pub col: u16,
    /// Zero-based row.
    pub row: u16,
    pub mods: KeyModifiers,
}

/// Transport-agnostic upstream control event sent over the backchannel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// Raw terminal bytes (for direct PTY passthrough).
    Raw(Vec<u8>),
    /// Structured keyboard event.
    Key { code: KeyCode, mods: KeyModifiers },
    /// Structured cell-coordinate mouse event.
    Mouse(MouseEvent),
    /// Compact Format 6 delta-encoded mouse batch (decoded statefully via `MouseLink`).
    MouseBatch(Vec<u8>),
    /// Clipboard or text paste payload.
    Paste(Vec<u8>),
    /// Request to resize the remote PTY or viewport.
    Resize { rows: u16, cols: u16 },
}

impl InputEvent {
    /// Translates a transport-agnostic input event into standard xterm / SGR
    /// VT bytes suitable for a PTY master or `mux_handle_input`.
    pub fn to_vt_bytes(&self, bracketed_paste: bool) -> Vec<u8> {
        match self {
            InputEvent::Raw(b) => b.clone(),
            InputEvent::Resize { .. } => Vec::new(),
            InputEvent::Paste(bytes) => {
                if !bracketed_paste {
                    return bytes.clone();
                }
                let mut out = Vec::with_capacity(bytes.len() + 12);
                out.extend_from_slice(b"\x1b[200~");
                for &b in bytes {
                    if b != 0x1b {
                        out.push(b);
                    }
                }
                out.extend_from_slice(b"\x1b[201~");
                out
            }
            InputEvent::Mouse(m) => encode_sgr_mouse(*m),
            InputEvent::MouseBatch(b) => {
                let mut link = super::mouse_link::MouseLink::new();
                link.decode_batch(b)
                    .map(|steps| steps.into_iter().flat_map(|s| s.to_sgr_bytes()).collect())
                    .unwrap_or_default()
            }
            InputEvent::Key { code, mods } => encode_vt_key(*code, *mods),
        }
    }
}

fn encode_sgr_mouse(m: MouseEvent) -> Vec<u8> {
    let (mut cb, release) = match m.kind {
        MouseKind::Press(MouseButton::Left) => (0u8, false),
        MouseKind::Press(MouseButton::Middle) => (1, false),
        MouseKind::Press(MouseButton::Right) => (2, false),
        MouseKind::Release(MouseButton::Left) => (0, true),
        MouseKind::Release(MouseButton::Middle) => (1, true),
        MouseKind::Release(MouseButton::Right) => (2, true),
        MouseKind::Drag(MouseButton::Left) => (32, false),
        MouseKind::Drag(MouseButton::Middle) => (33, false),
        MouseKind::Drag(MouseButton::Right) => (34, false),
        MouseKind::Move => (35, false),
        MouseKind::WheelUp => (64, false),
        MouseKind::WheelDown => (65, false),
        MouseKind::WheelLeft => (66, false),
        MouseKind::WheelRight => (67, false),
    };
    if m.mods.shift { cb |= 4; }
    if m.mods.alt { cb |= 8; }
    if m.mods.ctrl { cb |= 16; }
    let cx = u32::from(m.col) + 1;
    let cy = u32::from(m.row) + 1;
    let suffix = if release { 'm' } else { 'M' };
    format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes()
}

fn encode_vt_key(code: KeyCode, mods: KeyModifiers) -> Vec<u8> {
    let p = mods.xterm_param();
    let csi_letter = |ch: char| -> Vec<u8> {
        if p == 1 { format!("\x1b[{ch}").into_bytes() } else { format!("\x1b[1;{p}{ch}").into_bytes() }
    };
    let csi_tilde = |n: u8| -> Vec<u8> {
        if p == 1 { format!("\x1b[{n}~").into_bytes() } else { format!("\x1b[{n};{p}~").into_bytes() }
    };
    match code {
        KeyCode::Char(ch) => {
            let mut out = Vec::new();
            if mods.alt { out.push(0x1b); }
            if mods.ctrl && ch.is_ascii() {
                let b = ch.to_ascii_lowercase() as u8;
                let ctrl = match b {
                    b' ' | b'@' | b'2' => 0x00,
                    b'a'..=b'z' => b - b'a' + 1,
                    b'[' | b'3' => 0x1b,
                    b'\\' | b'4' => 0x1c,
                    b']' | b'5' => 0x1d,
                    b'^' | b'6' => 0x1e,
                    b'_' | b'/' | b'7' => 0x1f,
                    b'?' | b'8' => 0x7f,
                    other => other,
                };
                out.push(ctrl);
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
            out
        }
        KeyCode::Enter => if mods.alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() },
        KeyCode::Tab => if mods.shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() },
        KeyCode::Backspace => {
            let b = if mods.ctrl { 0x08 } else { 0x7f };
            if mods.alt { vec![0x1b, b] } else { vec![b] }
        }
        KeyCode::Escape => if mods.alt { b"\x1b\x1b".to_vec() } else { b"\x1b".to_vec() },
        KeyCode::Up => csi_letter('A'),
        KeyCode::Down => csi_letter('B'),
        KeyCode::Right => csi_letter('C'),
        KeyCode::Left => csi_letter('D'),
        KeyCode::Home => csi_letter('H'),
        KeyCode::End => csi_letter('F'),
        KeyCode::Insert => csi_tilde(2),
        KeyCode::Delete => csi_tilde(3),
        KeyCode::PageUp => csi_tilde(5),
        KeyCode::PageDown => csi_tilde(6),
        KeyCode::F(n) => match n {
            1..=4 => {
                let ch = (b'P' + (n - 1)) as char;
                if p == 1 { format!("\x1bO{ch}").into_bytes() } else { format!("\x1b[1;{p}{ch}").into_bytes() }
            }
            5 => csi_tilde(15),
            6 => csi_tilde(17),
            7 => csi_tilde(18),
            8 => csi_tilde(19),
            9 => csi_tilde(20),
            10 => csi_tilde(21),
            11 => csi_tilde(23),
            12 => csi_tilde(24),
            _ => Vec::new(),
        },
    }
}

/// Duplex streaming & recording packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamPacket {
    ServerHello(ServerHello),
    ClientHello(ClientHello),
    Bootstrap(Box<Bootstrap>),
    TailDelta {
        chunk_start_ns: u64,
        base: Option<(u64, u8)>,
        offset: u32,
        bytes: Vec<u8>,
    },
    ChunkSealed(Vec<u8>),
    Input(InputEvent),
    Ping(u64),
    Pong(u64),
    End {
        end_ns: u64,
        exit_code: i32,
    },
}

/// Encodes `pkt` into a self-contained, CRC32C-checked frame (`[T6][tag][flags][len:u32][crc:u32][payload]`).
pub fn encode_packet(pkt: &StreamPacket, zstd_level: Option<i32>) -> Result<Vec<u8>> {
    let (tag, raw) = serialize_payload(pkt)?;
    if raw.len() > MAX_PACKET_LEN { return Err(Error::BudgetExceeded); }
    let (flags, body) = match zstd_level {
        Some(lvl) if raw.len() >= 256 => match compress(&raw, lvl)? {
            Some(comp) if comp.len() + 8 < raw.len() => {
                let mut wrapped = Vec::with_capacity(8 + comp.len());
                put_var(&mut wrapped, raw.len() as u64);
                wrapped.extend_from_slice(&comp);
                (FLAG_ZSTD, wrapped)
            }
            _ => (0u8, raw),
        },
        _ => (0u8, raw),
    };
    if body.len() > MAX_PACKET_LEN {
        return Err(Error::BudgetExceeded);
    }
    let len_le = (body.len() as u32).to_le_bytes();
    let mut frame = Vec::with_capacity(12 + body.len());
    frame.extend_from_slice(&PACKET_MAGIC);
    frame.push(tag);
    frame.push(flags);
    frame.extend_from_slice(&len_le);
    let sum = crate::crc::extend(crc32c(&frame), &body);
    frame.extend_from_slice(&sum.to_le_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Decodes a single packet from `frame`, returning `(StreamPacket, consumed_bytes)`.
pub fn decode_packet(frame: &[u8]) -> Result<(StreamPacket, usize)> {
    // The native client prefixes its first packet with the stream signature.
    // WebSocket clients may start directly at a T6 packet.
    if STREAM_MAGIC.starts_with(frame) { return Err(Error::Eof); }
    let prefix = if frame.starts_with(STREAM_MAGIC) { STREAM_MAGIC.len() } else { 0 };
    let frame = &frame[prefix..];
    if frame.len() < 2 {
        return Err(Error::Eof);
    }
    if frame[..2] != PACKET_MAGIC {
        return Err(Error::Corrupt);
    }
    if frame.len() < 12 {
        return Err(Error::Eof);
    }
    let tag = frame[2];
    let flags = frame[3];
    let len = u32::from_le_bytes(frame[4..8].try_into().unwrap()) as usize;
    if len > MAX_PACKET_LEN {
        return Err(Error::BudgetExceeded);
    }
    let total = 12usize.checked_add(len).ok_or(Error::Corrupt)?;
    if frame.len() < total {
        return Err(Error::Eof);
    }
    let expected_crc = u32::from_le_bytes(frame[8..12].try_into().unwrap());
    let body = &frame[12..total];
    if flags & !FLAG_ZSTD != 0 || crate::crc::extend(crc32c(&frame[..8]), body) != expected_crc {
        return Err(Error::Corrupt);
    }
    let expanded;
    let payload = if flags & FLAG_ZSTD != 0 {
        let mut rd = Rd::new(&frame[12..total]);
        let raw_len = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        if raw_len > MAX_PACKET_LEN {
            return Err(Error::BudgetExceeded);
        }
        expanded = decompress(&body[rd.i..], raw_len)?;
        &expanded[..]
    } else {
        body
    };
    Ok((deserialize_payload(tag, payload)?, prefix + total))
}

pub fn write_packet(w: &mut impl Write, pkt: &StreamPacket, zstd_level: Option<i32>) -> Result<()> {
    let bytes = encode_packet(pkt, zstd_level)?;
    w.write_all(&bytes).map_err(|_| Error::Io)?;
    w.flush().map_err(|_| Error::Io)
}

pub fn read_packet(r: &mut impl Read) -> Result<StreamPacket> {
    let mut head = [0u8; 12];
    if let Err(e) = r.read_exact(&mut head) {
        return Err(if e.kind() == std::io::ErrorKind::UnexpectedEof { Error::Eof } else { Error::Io });
    }
    if head.starts_with(STREAM_MAGIC) {
        head.copy_within(8.., 0);
        r.read_exact(&mut head[4..]).map_err(|_| Error::Io)?;
    }
    if head[..2] != PACKET_MAGIC {
        return Err(Error::Corrupt);
    }
    let len = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
    if len > MAX_PACKET_LEN {
        return Err(Error::BudgetExceeded);
    }
    let mut full = vec![0u8; 12 + len];
    full[..12].copy_from_slice(&head);
    r.read_exact(&mut full[12..]).map_err(|_| Error::Io)?;
    Ok(decode_packet(&full)?.0)
}

mod codec;
use codec::{deserialize_payload, serialize_payload};
