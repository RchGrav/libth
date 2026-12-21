//! Section 8.3 & 8.4 mode-accurate live translation for `UP_KEY`, `UP_PASTE`,
//! and 3-way `UP_MOUSE` routing (recording capture, Hybrid-Composer wheel gate,
//! and `?1000`/`?1002`/`?1003`/`?1006` SGR / X10 encoding).

use super::mouse::{MouseButton, MouseEvent, MouseKind};
use super::vt_modes::{mode, VtModes};
use super::wire::{key_code, key_mod, KeyKind};

pub const MOUSE_MOD_SHIFT: u8 = 1;
pub const MOUSE_MOD_ALT: u8 = 2;
pub const MOUSE_MOD_CTRL: u8 = 4;
pub const MOUSE_MOD_BYPASS_LOCAL_SCROLL: u8 = 8;

/// Translate a logical `UP_KEY` event against the child PTY's live modes.
pub fn encode_key(modes: &VtModes, code: u16, mods: u8, kind: KeyKind) -> Vec<u8> {
    let shift = (mods & key_mod::SHIFT) != 0;
    let alt = (mods & key_mod::ALT) != 0;
    let ctrl = (mods & key_mod::CTRL) != 0;
    let super_k = (mods & key_mod::SUPER) != 0;
    let csi_mod = 1 + u8::from(shift) + (u8::from(alt) << 1) + (u8::from(ctrl) << 2) + (u8::from(super_k) << 3);

    // Kitty keyboard protocol when active and modifiers/release are present.
    if modes.has(mode::KITTY_KBD) && (kind != KeyKind::Press || mods != 0 || code == key_code::ESC) {
        let ev_type = match kind {
            KeyKind::Press => 1,
            KeyKind::Repeat => 2,
            KeyKind::Release => 3,
        };
        if (modes.kitty_flags & 2) != 0 || kind != KeyKind::Press {
            return format!("\x1b[{code};{csi_mod}:{ev_type}u").into_bytes();
        }
        if mods != 0 {
            return format!("\x1b[{code};{csi_mod}u").into_bytes();
        }
    }

    // Legacy terminals ignore key releases.
    if kind == KeyKind::Release {
        return Vec::new();
    }

    // Cursor keys follow live DECCKM (?1).
    let cursor = match code {
        key_code::UP => Some('A'),
        key_code::DOWN => Some('B'),
        key_code::RIGHT => Some('C'),
        key_code::LEFT => Some('D'),
        key_code::HOME => Some('H'),
        key_code::END => Some('F'),
        _ => None,
    };
    if let Some(final_ch) = cursor {
        if csi_mod > 1 {
            return format!("\x1b[1;{csi_mod}{final_ch}").into_bytes();
        }
        let intro = if modes.has(mode::DECCKM) { 'O' } else { '[' };
        return vec![0x1b, intro as u8, final_ch as u8];
    }

    // Special navigation / function keys.
    let tilde = match code {
        key_code::INSERT => Some(2),
        key_code::DELETE => Some(3),
        key_code::PAGE_UP => Some(5),
        key_code::PAGE_DOWN => Some(6),
        _ => None,
    };
    if let Some(n) = tilde {
        return if csi_mod > 1 {
            format!("\x1b[{n};{csi_mod}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        };
    }

    if (key_code::F1..=key_code::F12).contains(&code) {
        let idx = code - key_code::F1;
        return if idx < 4 {
            let fch = (b'P' + idx as u8) as char;
            if csi_mod > 1 {
                format!("\x1b[1;{csi_mod}{fch}").into_bytes()
            } else {
                format!("\x1bO{fch}").into_bytes()
            }
        } else {
            const FNUM: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
            let n = FNUM[(idx - 4) as usize];
            if csi_mod > 1 {
                format!("\x1b[{n};{csi_mod}~").into_bytes()
            } else {
                format!("\x1b[{n}~").into_bytes()
            }
        };
    }

    // modifyOtherKeys for Ctrl/Shift Enter or printable modified keys when enabled.
    if modes.modify_other_keys >= 2 && mods != 0 && (0x09..=0x7f).contains(&code) {
        return format!("\x1b[27;{csi_mod};{code}~").into_bytes();
    }

    let mut out = Vec::with_capacity(4);
    if alt {
        out.push(0x1b);
    }
    match code {
        key_code::ENTER => {
            if modes.has(mode::DECKPAM) && csi_mod == 1 {
                out.extend_from_slice(b"\x1bOM");
            } else {
                out.push(b'\r');
            }
        }
        key_code::TAB => {
            if shift {
                out.extend_from_slice(b"\x1b[Z");
            } else {
                out.push(b'\t');
            }
        }
        key_code::BACKSPACE => out.push(0x7f),
        key_code::ESC => out.push(0x1b),
        0x20..=0x7e => {
            let ch = code as u8;
            if ctrl {
                out.push(ch & 0x1f);
            } else {
                out.push(ch);
            }
        }
        _ => {}
    }
    out
}

/// Encode `UP_PASTE`, wrapping in `\x1b[200~ ... \x1b[201~` iff `?2004h` is active
/// and stripping embedded `\x1b[201~` escape breaks to prevent paste injection.
pub fn encode_paste(modes: &VtModes, raw: &[u8]) -> Vec<u8> {
    if !modes.has(mode::BRACKETED_PASTE) {
        return raw.to_vec();
    }
    const END_SEQ: &[u8] = b"\x1b[201~";
    let mut out = Vec::with_capacity(raw.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i..].starts_with(END_SEQ) {
            i += END_SEQ.len();
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    out.extend_from_slice(END_SEQ);
    out
}

/// Outcome of 3-way `UP_MOUSE` routing (Section 8.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MouseRoute {
    /// Scroll local `PRIMARY_HISTORY` by `delta` lines (`> 0` up, `< 0` down).
    LocalScroll(i32),
    /// Forward encoded escape bytes to the PTY master input ring.
    ForwardPty(Vec<u8>),
    /// Captured for recording only (child did not subscribe to this event class).
    RecordOnly,
}

/// Route an incoming 8-byte `UP_MOUSE` packet using the child's live modes and
/// Hybrid-Composer `footer_rows` state.
pub fn route_mouse(
    modes: &VtModes,
    rows: u16,
    footer_rows: u16,
    scroll_up: usize,
    ev: MouseEvent,
) -> MouseRoute {
    let is_wheel = matches!(
        ev.kind,
        MouseKind::WheelUp | MouseKind::WheelDown | MouseKind::WheelLeft | MouseKind::WheelRight
    );
    let bypass = (ev.mods & MOUSE_MOD_BYPASS_LOCAL_SCROLL) != 0;
    let shift = (ev.mods & MOUSE_MOD_SHIFT) != 0;
    let alt_active = modes.has(mode::ALT_SCREEN);

    // Hybrid-Composer wheel gate (Section 4.2 & 8.4).
    if is_wheel && !alt_active && !bypass {
        let h = rows.saturating_sub(footer_rows);
        let in_transcript = footer_rows > 0 && ev.row < h;
        let force_local = shift || scroll_up > 0 || in_transcript || !modes.mouse_reporting();
        if force_local {
            return match ev.kind {
                MouseKind::WheelUp => MouseRoute::LocalScroll(3),
                MouseKind::WheelDown => MouseRoute::LocalScroll(-3),
                _ => MouseRoute::RecordOnly,
            };
        }
    }

    if !modes.mouse_reporting() {
        return MouseRoute::RecordOnly;
    }

    // Filter move events per active tracking mode (?1000 / ?1002 / ?1003).
    if ev.kind == MouseKind::Move {
        let dragging = ev.button != MouseButton::None;
        let allow = modes.has(mode::MOUSE_1003) || (modes.has(mode::MOUSE_1002) && dragging);
        if !allow {
            return MouseRoute::RecordOnly;
        }
    }

    let mut cb: u8 = match ev.kind {
        MouseKind::WheelUp => 64,
        MouseKind::WheelDown => 65,
        MouseKind::WheelLeft => 66,
        MouseKind::WheelRight => 67,
        MouseKind::Move => {
            let base = match ev.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                MouseButton::None => 3,
            };
            32 + base
        }
        MouseKind::Press | MouseKind::Release => match ev.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::None => 3,
        },
    };
    if shift { cb |= 4; }
    if (ev.mods & MOUSE_MOD_ALT) != 0 { cb |= 8; }
    if (ev.mods & MOUSE_MOD_CTRL) != 0 { cb |= 16; }

    let cx = ev.col.saturating_add(1);
    let cy = ev.row.saturating_add(1);
    if modes.has(mode::MOUSE_SGR_1006) {
        let suffix = if ev.kind == MouseKind::Release { 'm' } else { 'M' };
        MouseRoute::ForwardPty(format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes())
    } else {
        // Classic X10 fallback (clamped to 223).
        let x10_cb = if ev.kind == MouseKind::Release { 3 } else { cb };
        let bx = (cx.min(223) as u8).saturating_add(32);
        let by = (cy.min(223) as u8).saturating_add(32);
        MouseRoute::ForwardPty(vec![0x1b, b'[', b'M', x10_cb.saturating_add(32), bx, by])
    }
}

/// Encode `CTRL_FOCUS` (`\x1b[I` / `\x1b[O`) iff `?1004h` is active.
pub fn encode_focus(modes: &VtModes, focused: bool) -> Vec<u8> {
    if !modes.has(mode::FOCUS_1004) {
        return Vec::new();
    }
    if focused {
        b"\x1b[I".to_vec()
    } else {
        b"\x1b[O".to_vec()
    }
}
