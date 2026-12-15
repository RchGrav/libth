//! Payload serialization and deserialization for `StreamPacket` and `InputEvent`.

use super::{
    Bootstrap, ClientHello, InputEvent, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseKind,
    ServerHello, StreamPacket, TAG_BOOTSTRAP, TAG_CHUNK_SEALED, TAG_CLIENT_HELLO, TAG_END,
    TAG_INPUT, TAG_LOGICAL_THST, TAG_PING, TAG_PONG, TAG_SERVER_HELLO, TAG_TAIL_DELTA,
};
use crate::rec::{put_var, Rd, LAYERS};
use crate::{Error, Result};

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_var(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn take_bytes<'a>(rd: &mut Rd<'a>) -> Result<&'a [u8]> {
    let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
    rd.take(n)
}

fn put_u16(out: &mut Vec<u8>, v: u16) { out.extend_from_slice(&v.to_le_bytes()); }
fn put_u32(out: &mut Vec<u8>, v: u32) { out.extend_from_slice(&v.to_le_bytes()); }
fn put_u64(out: &mut Vec<u8>, v: u64) { out.extend_from_slice(&v.to_le_bytes()); }

fn get_u16(rd: &mut Rd<'_>) -> Result<u16> { Ok(u16::from_le_bytes(rd.take(2)?.try_into().unwrap())) }
fn get_u32(rd: &mut Rd<'_>) -> Result<u32> { Ok(u32::from_le_bytes(rd.take(4)?.try_into().unwrap())) }
fn get_u64(rd: &mut Rd<'_>) -> Result<u64> { Ok(u64::from_le_bytes(rd.take(8)?.try_into().unwrap())) }

pub(super) fn serialize_payload(pkt: &StreamPacket) -> Result<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let tag = match pkt {
        StreamPacket::ServerHello(h) => {
            put_u64(&mut out, h.origin_ns);
            put_u16(&mut out, h.rows);
            put_u16(&mut out, h.cols);
            put_u32(&mut out, h.capabilities);
            put_bytes(&mut out, h.title.as_bytes());
            TAG_SERVER_HELLO
        }
        StreamPacket::ClientHello(c) => {
            out.push(u8::from(c.want_bootstrap) | (u8::from(c.readonly) << 1));
            put_u16(&mut out, c.rows);
            put_u16(&mut out, c.cols);
            TAG_CLIENT_HELLO
        }
        StreamPacket::Bootstrap(b) => {
            put_u64(&mut out, b.chunk_start_ns);
            out.push(b.slice_count);
            put_u32(&mut out, b.beat_in_slice);
            put_u32(&mut out, b.tail_offset);
            put_u32(&mut out, b.base_glyphs);
            let mut flags = u8::from(b.inside_change);
            if b.pen_last.is_some() { flags |= 2; }
            if b.full_keyframe.is_some() { flags |= 4; }
            out.push(flags);
            for &v in &b.pen_set {
                put_u32(&mut out, v);
            }
            put_u32(&mut out, b.pen_page);
            if let Some(last) = b.pen_last {
                put_u32(&mut out, last);
            }
            put_var(&mut out, b.defined_glyphs.len() as u64);
            for g in &b.defined_glyphs {
                put_bytes(&mut out, g);
            }
            put_bytes(&mut out, &b.current_frame);
            if let Some(ref kf) = b.full_keyframe {
                put_bytes(&mut out, kf);
            }
            TAG_BOOTSTRAP
        }
        StreamPacket::TailDelta { chunk_start_ns, base, offset, bytes } => {
            put_u64(&mut out, *chunk_start_ns);
            match base {
                Some((bns, bslice)) => {
                    out.push(1);
                    put_u64(&mut out, *bns);
                    out.push(*bslice);
                }
                None => out.push(0),
            }
            put_u32(&mut out, *offset);
            put_bytes(&mut out, bytes);
            TAG_TAIL_DELTA
        }
        StreamPacket::ChunkSealed(rec) => {
            out.extend_from_slice(rec);
            TAG_CHUNK_SEALED
        }
        StreamPacket::LogicalThst(rec) => {
            out.extend_from_slice(rec);
            TAG_LOGICAL_THST
        }
        StreamPacket::Input(ev) => {
            encode_input(&mut out, ev);
            TAG_INPUT
        }
        StreamPacket::Ping(ts) => {
            put_u64(&mut out, *ts);
            TAG_PING
        }
        StreamPacket::Pong(ts) => {
            put_u64(&mut out, *ts);
            TAG_PONG
        }
        StreamPacket::End { end_ns, exit_code } => {
            put_u64(&mut out, *end_ns);
            out.extend_from_slice(&exit_code.to_le_bytes());
            TAG_END
        }
    };
    Ok((tag, out))
}

pub(super) fn deserialize_payload(tag: u8, payload: &[u8]) -> Result<StreamPacket> {
    let mut rd = Rd::new(payload);
    let pkt = match tag {
        TAG_SERVER_HELLO => {
            let origin_ns = get_u64(&mut rd)?;
            let rows = get_u16(&mut rd)?;
            let cols = get_u16(&mut rd)?;
            let capabilities = get_u32(&mut rd)?;
            let title = std::str::from_utf8(take_bytes(&mut rd)?).map_err(|_| Error::Corrupt)?.to_owned();
            StreamPacket::ServerHello(ServerHello { origin_ns, rows, cols, capabilities, title })
        }
        TAG_CLIENT_HELLO => {
            let flags = rd.byte()?;
            let rows = get_u16(&mut rd)?;
            let cols = get_u16(&mut rd)?;
            StreamPacket::ClientHello(ClientHello {
                want_bootstrap: flags & 1 != 0,
                readonly: flags & 2 != 0,
                rows,
                cols,
            })
        }
        TAG_BOOTSTRAP => {
            let chunk_start_ns = get_u64(&mut rd)?;
            let slice_count = rd.byte()?;
            let beat_in_slice = get_u32(&mut rd)?;
            let tail_offset = get_u32(&mut rd)?;
            let base_glyphs = get_u32(&mut rd)?;
            let flags = rd.byte()?;
            let mut pen_set = [0u32; LAYERS];
            for v in &mut pen_set {
                *v = get_u32(&mut rd)?;
            }
            let pen_page = get_u32(&mut rd)?;
            let pen_last = if flags & 2 != 0 { Some(get_u32(&mut rd)?) } else { None };
            let gcount = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
            if gcount > (1 << 20) {
                return Err(Error::BudgetExceeded);
            }
            let mut defined_glyphs = Vec::with_capacity(gcount.min(4096));
            for _ in 0..gcount {
                defined_glyphs.push(take_bytes(&mut rd)?.to_vec());
            }
            let current_frame = take_bytes(&mut rd)?.to_vec();
            let full_keyframe = if flags & 4 != 0 { Some(take_bytes(&mut rd)?.to_vec()) } else { None };
            StreamPacket::Bootstrap(Box::new(Bootstrap {
                chunk_start_ns,
                slice_count,
                beat_in_slice,
                tail_offset,
                base_glyphs,
                inside_change: flags & 1 != 0,
                pen_set,
                pen_page,
                pen_last,
                defined_glyphs,
                current_frame,
                full_keyframe,
            }))
        }
        TAG_TAIL_DELTA => {
            let chunk_start_ns = get_u64(&mut rd)?;
            let has_base = rd.byte()?;
            let base = match has_base {
                0 => None,
                1 => Some((get_u64(&mut rd)?, rd.byte()?)),
                _ => return Err(Error::Corrupt),
            };
            let offset = get_u32(&mut rd)?;
            let bytes = take_bytes(&mut rd)?.to_vec();
            StreamPacket::TailDelta { chunk_start_ns, base, offset, bytes }
        }
        TAG_CHUNK_SEALED => {
            let rest = rd.take(payload.len())?.to_vec();
            StreamPacket::ChunkSealed(rest)
        }
        TAG_LOGICAL_THST => {
            let rest = rd.take(payload.len())?.to_vec();
            StreamPacket::LogicalThst(rest)
        }
        TAG_INPUT => StreamPacket::Input(decode_input(&mut rd)?),
        TAG_PING => StreamPacket::Ping(get_u64(&mut rd)?),
        TAG_PONG => StreamPacket::Pong(get_u64(&mut rd)?),
        TAG_END => {
            let end_ns = get_u64(&mut rd)?;
            let exit_code = i32::from_le_bytes(rd.take(4)?.try_into().unwrap());
            StreamPacket::End { end_ns, exit_code }
        }
        _ => return Err(Error::Unsupported),
    };
    if !rd.end() {
        return Err(Error::Corrupt);
    }
    Ok(pkt)
}

fn encode_input(out: &mut Vec<u8>, ev: &InputEvent) {
    match ev {
        InputEvent::Raw(b) => {
            out.push(0);
            put_bytes(out, b);
        }
        InputEvent::Key { code, mods } => {
            out.push(1);
            out.push(mods.to_bits());
            match *code {
                KeyCode::Char(c) => { out.push(0); put_u32(out, c as u32); }
                KeyCode::Enter => out.push(1),
                KeyCode::Tab => out.push(2),
                KeyCode::Backspace => out.push(3),
                KeyCode::Escape => out.push(4),
                KeyCode::Up => out.push(5),
                KeyCode::Down => out.push(6),
                KeyCode::Right => out.push(7),
                KeyCode::Left => out.push(8),
                KeyCode::Home => out.push(9),
                KeyCode::End => out.push(10),
                KeyCode::PageUp => out.push(11),
                KeyCode::PageDown => out.push(12),
                KeyCode::Insert => out.push(13),
                KeyCode::Delete => out.push(14),
                KeyCode::F(n) => { out.push(15); out.push(n); }
            }
        }
        InputEvent::Mouse(m) => {
            out.push(2);
            out.push(m.mods.to_bits());
            let (k, btn) = match m.kind {
                MouseKind::Press(b) => (0u8, btn_id(b)),
                MouseKind::Release(b) => (1, btn_id(b)),
                MouseKind::Drag(b) => (2, btn_id(b)),
                MouseKind::Move => (3, 0),
                MouseKind::WheelUp => (4, 0),
                MouseKind::WheelDown => (5, 0),
                MouseKind::WheelLeft => (6, 0),
                MouseKind::WheelRight => (7, 0),
            };
            out.push(k);
            out.push(btn);
            put_u16(out, m.col);
            put_u16(out, m.row);
        }
        InputEvent::Paste(b) => {
            out.push(3);
            put_bytes(out, b);
        }
        InputEvent::Resize { rows, cols } => {
            out.push(4);
            put_u16(out, *rows);
            put_u16(out, *cols);
        }
        InputEvent::MouseBatch(b) => {
            out.push(5);
            put_bytes(out, b);
        }
    }
}

fn btn_id(b: MouseButton) -> u8 {
    match b { MouseButton::Left => 0, MouseButton::Middle => 1, MouseButton::Right => 2 }
}

fn btn_from(b: u8) -> Result<MouseButton> {
    match b { 0 => Ok(MouseButton::Left), 1 => Ok(MouseButton::Middle), 2 => Ok(MouseButton::Right), _ => Err(Error::Corrupt) }
}

fn decode_input(rd: &mut Rd<'_>) -> Result<InputEvent> {
    match rd.byte()? {
        0 => Ok(InputEvent::Raw(take_bytes(rd)?.to_vec())),
        1 => {
            let mods = KeyModifiers::from_bits(rd.byte()?);
            let code = match rd.byte()? {
                0 => KeyCode::Char(char::from_u32(get_u32(rd)?).ok_or(Error::Corrupt)?),
                1 => KeyCode::Enter,
                2 => KeyCode::Tab,
                3 => KeyCode::Backspace,
                4 => KeyCode::Escape,
                5 => KeyCode::Up,
                6 => KeyCode::Down,
                7 => KeyCode::Right,
                8 => KeyCode::Left,
                9 => KeyCode::Home,
                10 => KeyCode::End,
                11 => KeyCode::PageUp,
                12 => KeyCode::PageDown,
                13 => KeyCode::Insert,
                14 => KeyCode::Delete,
                15 => KeyCode::F(rd.byte()?),
                _ => return Err(Error::Corrupt),
            };
            Ok(InputEvent::Key { code, mods })
        }
        2 => {
            let mods = KeyModifiers::from_bits(rd.byte()?);
            let k = rd.byte()?;
            let b = rd.byte()?;
            let kind = match k {
                0 => MouseKind::Press(btn_from(b)?),
                1 => MouseKind::Release(btn_from(b)?),
                2 => MouseKind::Drag(btn_from(b)?),
                3 => MouseKind::Move,
                4 => MouseKind::WheelUp,
                5 => MouseKind::WheelDown,
                6 => MouseKind::WheelLeft,
                7 => MouseKind::WheelRight,
                _ => return Err(Error::Corrupt),
            };
            let col = get_u16(rd)?;
            let row = get_u16(rd)?;
            Ok(InputEvent::Mouse(MouseEvent { kind, col, row, mods }))
        }
        3 => Ok(InputEvent::Paste(take_bytes(rd)?.to_vec())),
        4 => Ok(InputEvent::Resize { rows: get_u16(rd)?, cols: get_u16(rd)? }),
        5 => {
            let b = take_bytes(rd)?;
            if crate::rec::mouse::peek_beat_len(b)? != Some(b.len()) {
                return Err(Error::Corrupt);
            }
            Ok(InputEvent::MouseBatch(b.to_vec()))
        }
        _ => Err(Error::Corrupt),
    }
}
