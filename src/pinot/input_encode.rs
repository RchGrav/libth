//! Section 6 mode-accurate live translation for `UP_KEY`, `UP_PASTE`, and
//! split-plane 3-way `UP_MOUSE` routing (terminal-owned default when `!?1000h..1006h`).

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

    if kind == KeyKind::Release {
        return Vec::new();
    }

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
            if csi_mod > 1 { format!("\x1b[1;{csi_mod}{fch}").into_bytes() } else { format!("\x1bO{fch}").into_bytes() }
        } else {
            const FNUM: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
            let n = FNUM[(idx - 4) as usize];
            if csi_mod > 1 { format!("\x1b[{n};{csi_mod}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
        };
    }

    if modes.modify_other_keys >= 2 && mods != 0 && (0x09..=0x7f).contains(&code) {
        return format!("\x1b[27;{csi_mod};{code}~").into_bytes();
    }

    let mut out = Vec::with_capacity(4);
    if alt { out.push(0x1b); }
    match code {
        key_code::ENTER => {
            if modes.has(mode::DECKPAM) && csi_mod == 1 { out.extend_from_slice(b"\x1bOM"); } else { out.push(b'\r'); }
        }
        key_code::TAB => {
            if shift { out.extend_from_slice(b"\x1b[Z"); } else { out.push(b'\t'); }
        }
        key_code::BACKSPACE => out.push(0x7f),
        key_code::ESC => out.push(0x1b),
        0x20..=0x7e => {
            let ch = code as u8;
            if ctrl { out.push(ch & 0x1f); } else { out.push(ch); }
        }
        _ => {}
    }
    out
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MouseRoute {
    LocalScroll(i32),
    ForwardPty(Vec<u8>),
    RecordOnly,
}

/// Owner of an active mouse press/drag gesture, preserved through release.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DragOwner {
    #[default]
    None = 0,
    Child = 1,
    Local = 2,
}

/// Per-client active drag state so press, motion, wheel, and release stay paired
/// with the original owner even if child mouse modes change mid-drag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseDragState {
    owner: DragOwner,
    button: u8,
    child_sgr: bool,
}

impl MouseDragState {
    #[inline]
    pub const fn is_active(&self) -> bool {
        !matches!(self.owner, DragOwner::None)
    }

    #[inline]
    pub const fn owner(&self) -> DragOwner {
        self.owner
    }

    #[inline]
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Stateless convenience wrapper around [`route_mouse_stateful`].
pub fn route_mouse(
    modes: &VtModes,
    h_spatial: u16,
    y_spatial: u16,
    scroll_up: usize,
    ev: MouseEvent,
) -> MouseRoute {
    let mut drag = MouseDragState::default();
    route_mouse_stateful(&mut drag, modes, h_spatial, y_spatial, scroll_up, ev)
}

/// Route an incoming 8-byte `UP_MOUSE` packet using the child's live modes,
/// split-plane `(h_spatial, y_spatial)`, and active `drag` ownership.
/// Setting `?1006h` alone (without `?1000h`/`?1002h`/`?1003h`) never enables
/// reporting or steals wheel/selection. Active drags keep their owner through release.
pub fn route_mouse_stateful(
    drag: &mut MouseDragState,
    modes: &VtModes,
    h_spatial: u16,
    y_spatial: u16,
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
    let reporting = modes.mouse_reporting();

    if is_wheel {
        if drag.owner == DragOwner::Local {
            if !alt_active && !bypass {
                return match ev.kind {
                    MouseKind::WheelUp => MouseRoute::LocalScroll(3),
                    MouseKind::WheelDown => MouseRoute::LocalScroll(-3),
                    _ => MouseRoute::RecordOnly,
                };
            }
            return MouseRoute::RecordOnly;
        }
        if !alt_active && !bypass {
            let in_logical = h_spatial == 0 || ev.row < y_spatial;
            let force_local = shift || scroll_up > 0 || in_logical || !reporting;
            if force_local {
                return match ev.kind {
                    MouseKind::WheelUp => MouseRoute::LocalScroll(3),
                    MouseKind::WheelDown => MouseRoute::LocalScroll(-3),
                    _ => MouseRoute::RecordOnly,
                };
            }
        }
        if !reporting {
            return MouseRoute::RecordOnly;
        }
        return encode_mouse_report(ev, shift, modes.has(mode::MOUSE_SGR_1006));
    }

    match ev.kind {
        MouseKind::Press => {
            if !reporting {
                *drag = MouseDragState {
                    owner: DragOwner::Local,
                    button: ev.button as u8,
                    child_sgr: false,
                };
                return MouseRoute::RecordOnly;
            }
            let use_sgr = modes.has(mode::MOUSE_SGR_1006);
            *drag = MouseDragState {
                owner: DragOwner::Child,
                button: ev.button as u8,
                child_sgr: use_sgr,
            };
            encode_mouse_report(ev, shift, use_sgr)
        }
        MouseKind::Move => match drag.owner {
            DragOwner::Local => MouseRoute::RecordOnly,
            DragOwner::Child => {
                if modes.has(mode::MOUSE_1003) || modes.has(mode::MOUSE_1002) {
                    encode_mouse_report(ev, shift, modes.has(mode::MOUSE_SGR_1006))
                } else {
                    MouseRoute::RecordOnly
                }
            }
            DragOwner::None => {
                let dragging = ev.button != MouseButton::None;
                let allow = reporting
                    && (modes.has(mode::MOUSE_1003) || (modes.has(mode::MOUSE_1002) && dragging));
                if allow {
                    encode_mouse_report(ev, shift, modes.has(mode::MOUSE_SGR_1006))
                } else {
                    MouseRoute::RecordOnly
                }
            }
        },
        MouseKind::Release => match drag.owner {
            DragOwner::Local => {
                if ev.button as u8 == drag.button || ev.button == MouseButton::None {
                    drag.reset();
                }
                MouseRoute::RecordOnly
            }
            DragOwner::Child => {
                let use_sgr = if reporting {
                    modes.has(mode::MOUSE_SGR_1006)
                } else {
                    drag.child_sgr
                };
                if ev.button as u8 == drag.button || ev.button == MouseButton::None {
                    drag.reset();
                }
                encode_mouse_report(ev, shift, use_sgr)
            }
            DragOwner::None => {
                if reporting {
                    encode_mouse_report(ev, shift, modes.has(mode::MOUSE_SGR_1006))
                } else {
                    MouseRoute::RecordOnly
                }
            }
        },
        MouseKind::WheelUp | MouseKind::WheelDown | MouseKind::WheelLeft | MouseKind::WheelRight => {
            unreachable!()
        }
    }
}

fn encode_mouse_report(ev: MouseEvent, shift: bool, use_sgr: bool) -> MouseRoute {
    let mut cb: u8 = match ev.kind {
        MouseKind::WheelUp => 64,
        MouseKind::WheelDown => 65,
        MouseKind::WheelLeft => 66,
        MouseKind::WheelRight => 67,
        MouseKind::Move => 32 + match ev.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::None => 3,
        },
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
    if use_sgr {
        let suffix = if ev.kind == MouseKind::Release { 'm' } else { 'M' };
        MouseRoute::ForwardPty(format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes())
    } else {
        let x10_cb = if ev.kind == MouseKind::Release { 3 } else { cb };
        let bx = (cx.min(223) as u8).saturating_add(32);
        let by = (cy.min(223) as u8).saturating_add(32);
        MouseRoute::ForwardPty(vec![0x1b, b'[', b'M', x10_cb.saturating_add(32), bx, by])
    }
}

pub fn encode_focus(modes: &VtModes, focused: bool) -> Vec<u8> {
    if !modes.has(mode::FOCUS_1004) {
        return Vec::new();
    }
    if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() }
}
