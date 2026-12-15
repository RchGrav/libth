//! Compact Format 6 terminal mouse layer (`OP_MOUSE`) and acquisition filter.
//!
//! Encodes ordered, nonredundant cell-coordinate mouse events per 62.5 ms beat
//! as `varint(N) || ctrl[N] || X_nib[N] || Y_nib[N] || escapes[2E]` (2 bytes
//! per local step uncompressed, zero bytes on idle beats, zero checkpoint
//! bytes when unused).

#[cfg(not(target_arch = "wasm32"))]
pub mod rec;
pub mod spline;

use super::{put_var, Rd};
use crate::{Error, Result};

/// Maximum mouse events permitted in a single 62.5 ms beat.
pub const MAX_MOUSE_PER_BEAT: usize = 4096;

// Control byte flags (bits 0..1 = button 0..3 or wheel dir 0..3).
pub const CTRL_BTN_MASK: u8 = 0x03;
pub const CTRL_RELEASE: u8 = 0x04;
pub const CTRL_MOTION: u8 = 0x08;
pub const CTRL_WHEEL: u8 = 0x10;
pub const CTRL_SHIFT: u8 = 0x20;
pub const CTRL_ALT: u8 = 0x40;
pub const CTRL_CTRL: u8 = 0x80;

// Held-button bitmask bits (Left=1, Middle=2, Right=4) and modifier bits (Shift=1, Alt=2, Ctrl=4).
pub const HELD_LEFT: u8 = 1 << 0;
pub const HELD_MIDDLE: u8 = 1 << 1;
pub const HELD_RIGHT: u8 = 1 << 2;

pub const MOD_SHIFT: u8 = 1 << 0;
pub const MOD_ALT: u8 = 1 << 1;
pub const MOD_CTRL: u8 = 1 << 2;

/// Bitmask of the 14 valid low-5-bit control patterns:
/// `0x00..=0x02` (press), `0x04..=0x06` (release), `0x08..=0x0B` (drag/move), `0x10..=0x13` (wheel).
const VALID_BASE_MASK: u32 = 0x000F_0F77;

#[inline]
pub const fn is_valid_ctrl(ctrl: u8) -> bool {
    ((VALID_BASE_MASK >> (ctrl & 0x1F)) & 1) != 0
}

#[inline]
pub const fn ctrl_is_motion(ctrl: u8) -> bool {
    let base = ctrl & 0x1F;
    base >= 0x08 && base <= 0x0B
}

#[inline]
pub const fn ctrl_is_wheel(ctrl: u8) -> bool {
    (ctrl & CTRL_WHEEL) != 0
}

#[inline]
pub const fn ctrl_is_press(ctrl: u8) -> bool {
    (ctrl & 0x1F) <= 0x02
}

#[inline]
pub const fn ctrl_is_release(ctrl: u8) -> bool {
    let base = ctrl & 0x1F;
    base >= 0x04 && base <= 0x06
}

/// Persistent mouse codec & seek-checkpoint state across beats and slices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseState {
    pub valid: bool,
    /// Bitmask of held buttons (`HELD_LEFT | HELD_MIDDLE | HELD_RIGHT`).
    pub held: u8,
    /// Bitmask of active modifiers (`MOD_SHIFT | MOD_ALT | MOD_CTRL`).
    pub mods: u8,
    pub x: u16,
    pub y: u16,
}

impl MouseState {
    /// True when the mouse layer carries no active state and needs 0 checkpoint bytes.
    #[inline]
    pub const fn is_unused(&self) -> bool {
        !self.valid && self.held == 0 && self.mods == 0
    }

    /// Resets delta coordinate prediction (forcing `(0xF, 0xF)` escape on next event)
    /// while clearing held/modifier state.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Encodes the 5-byte keyframe mouse checkpoint.
    pub fn encode_checkpoint(&self, out: &mut Vec<u8>) {
        let b0 = u8::from(self.valid) | ((self.held & 7) << 1) | ((self.mods & 7) << 4);
        out.push(b0);
        let (x, y) = if self.valid { (self.x, self.y) } else { (0, 0) };
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
    }

    /// Decodes the 5-byte keyframe mouse checkpoint from internal `Rd`.
    pub(crate) fn decode_checkpoint(rd: &mut Rd<'_>) -> Result<Self> {
        let b0 = rd.byte()?;
        if (b0 & 0x80) != 0 {
            return Err(Error::Corrupt);
        }
        let valid = (b0 & 1) != 0;
        let held = (b0 >> 1) & 7;
        let mods = (b0 >> 4) & 7;
        let x = u16::from_le_bytes(rd.take(2)?.try_into().unwrap());
        let y = u16::from_le_bytes(rd.take(2)?.try_into().unwrap());
        if !valid && (x != 0 || y != 0) {
            return Err(Error::Corrupt);
        }
        Ok(Self { valid, held, mods, x, y })
    }

    /// Decodes a 5-byte keyframe mouse checkpoint from `buf`, returning `(state, consumed)`.
    pub fn decode_checkpoint_bytes(buf: &[u8]) -> Result<(Self, usize)> {
        let mut rd = Rd::new(buf);
        let st = Self::decode_checkpoint(&mut rd)?;
        Ok((st, rd.i))
    }

    /// Applies a validated event `(ctrl, x, y)` to this state.
    #[inline]
    pub fn apply_step(&mut self, ctrl: u8, x: u16, y: u16) {
        let base = ctrl & 0x1F;
        if base <= 0x02 {
            self.held |= 1 << base;
        } else if (0x04..=0x06).contains(&base) {
            self.held &= !(1 << (base & 3));
        }
        self.mods = (ctrl >> 5) & 7;
        self.x = x;
        self.y = y;
        self.valid = true;
    }

    /// Canonical drag/move control byte for `mods` (`0..=7`) given current `held` buttons.
    #[inline]
    pub const fn motion_ctrl(&self, mods: u8) -> u8 {
        let btn = if (self.held & HELD_LEFT) != 0 {
            0
        } else if (self.held & HELD_MIDDLE) != 0 {
            1
        } else if (self.held & HELD_RIGHT) != 0 {
            2
        } else {
            3
        };
        CTRL_MOTION | btn | ((mods & 7) << 5)
    }
}

/// One retained cell-coordinate mouse event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseStep {
    pub ctrl: u8,
    pub x: u16,
    pub y: u16,
}

impl MouseStep {
    #[inline]
    pub const fn mods(self) -> u8 {
        (self.ctrl >> 5) & 7
    }
}

/// Acquisition deduplicator: omits only redundant motion reports whose cell,
/// motion classification / held buttons, and modifiers match the current state,
/// while preserving every intermediate cell, return to prior cell, press,
/// release, wheel tick, and modifier transition.
#[derive(Clone, Debug, Default)]
pub struct MouseAcquirer {
    state: MouseState,
}

impl MouseAcquirer {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn state(&self) -> MouseState {
        self.state
    }

    pub fn set_state(&mut self, state: MouseState) {
        self.state = state;
    }

    /// Filters and normalizes an incoming mouse report. Returns `Some(MouseStep)`
    /// if retained, or `None` if redundant.
    pub fn accept(&mut self, ctrl: u8, x: u16, y: u16) -> Result<Option<MouseStep>> {
        if !is_valid_ctrl(ctrl) {
            return Err(Error::InvalidArg);
        }
        let mods = (ctrl >> 5) & 7;
        let step_ctrl = if ctrl_is_motion(ctrl) {
            let c = self.state.motion_ctrl(mods);
            if self.state.valid && self.state.x == x && self.state.y == y && self.state.mods == mods {
                return Ok(None);
            }
            c
        } else {
            ctrl
        };
        self.state.apply_step(step_ctrl, x, y);
        Ok(Some(MouseStep { ctrl: step_ctrl, x, y }))
    }
}

#[inline]
fn zig_nibble(delta: i32) -> Option<u8> {
    if (-7..=7).contains(&delta) {
        Some(((delta << 1) ^ (delta >> 31)) as u8)
    } else {
        None
    }
}

#[inline]
fn unzig_nibble(nib: u8) -> i32 {
    let v = i32::from(nib);
    (v >> 1) ^ -(v & 1)
}

#[inline]
fn add_delta(base: u16, delta: i32) -> Result<u16> {
    let next = i32::from(base) + delta;
    u16::try_from(next).map_err(|_| Error::Corrupt)
}

/// Encodes one active beat (`N >= 1`) into `out`, advancing `state`.
///
/// Layout: `varint(N) || ctrl[N] || X_nib[N] || Y_nib[N] || escapes_le16[E]`.
pub fn encode_beat(state: &mut MouseState, events: &[MouseStep], out: &mut Vec<u8>) -> Result<()> {
    if events.is_empty() || events.len() > MAX_MOUSE_PER_BEAT {
        return Err(Error::InvalidArg);
    }
    let n = events.len();
    put_var(out, n as u64);
    for ev in events {
        if !is_valid_ctrl(ev.ctrl) {
            return Err(Error::InvalidArg);
        }
        out.push(ev.ctrl);
    }

    let mut nibs = vec![0u8; 2 * n];
    let mut escapes: Vec<u16> = Vec::new();

    for (i, ev) in events.iter().enumerate() {
        let (xn, yn) = if !state.valid {
            escapes.push(ev.x);
            escapes.push(ev.y);
            (15u8, 15u8)
        } else {
            let dx = i32::from(ev.x) - i32::from(state.x);
            let dy = i32::from(ev.y) - i32::from(state.y);
            let xn = match zig_nibble(dx) {
                Some(z) => z,
                None => {
                    escapes.push(ev.x);
                    15
                }
            };
            let yn = match zig_nibble(dy) {
                Some(z) => z,
                None => {
                    escapes.push(ev.y);
                    15
                }
            };
            (xn, yn)
        };
        nibs[i] = xn;
        nibs[n + i] = yn;
        state.apply_step(ev.ctrl, ev.x, ev.y);
    }

    // Pack low nibble first continuously across the X/Y boundary (2N nibbles = N bytes).
    for pair in nibs.as_chunks::<2>().0 {
        out.push((pair[0] & 0x0F) | ((pair[1] & 0x0F) << 4));
    }
    for esc in escapes {
        out.extend_from_slice(&esc.to_le_bytes());
    }
    Ok(())
}

/// Decodes one active beat from internal `rd`, advancing `state` and returning the `N` events.
pub(crate) fn decode_beat(rd: &mut Rd<'_>, state: &mut MouseState) -> Result<Vec<MouseStep>> {
    let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
    if n == 0 || n > MAX_MOUSE_PER_BEAT || rd.left() < 2 * n {
        return Err(Error::Corrupt);
    }
    let ctrls = rd.take(n)?;
    for &c in ctrls {
        if !is_valid_ctrl(c) {
            return Err(Error::Corrupt);
        }
    }
    let packed = rd.take(n)?;
    let nib_at = |k: usize| -> u8 { (packed[k >> 1] >> ((k & 1) * 4)) & 0x0F };

    let mut out = Vec::with_capacity(n);
    for (i, &ctrl) in ctrls.iter().enumerate() {
        let xn = nib_at(i);
        let yn = nib_at(n + i);
        if !state.valid && (xn != 15 || yn != 15) {
            return Err(Error::Corrupt);
        }
        let x = if xn == 15 {
            u16::from_le_bytes(rd.take(2)?.try_into().unwrap())
        } else {
            add_delta(state.x, unzig_nibble(xn))?
        };
        let y = if yn == 15 {
            u16::from_le_bytes(rd.take(2)?.try_into().unwrap())
        } else {
            add_delta(state.y, unzig_nibble(yn))?
        };
        state.apply_step(ctrl, x, y);
        out.push(MouseStep { ctrl, x, y });
    }
    Ok(out)
}

/// Skips one active beat in `O(N)` with zero allocation.
pub(crate) fn skip_beat(rd: &mut Rd<'_>) -> Result<()> {
    let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
    if n == 0 || n > MAX_MOUSE_PER_BEAT || rd.left() < 2 * n {
        return Err(Error::Corrupt);
    }
    let ctrls = rd.take(n)?;
    for &c in ctrls {
        if !is_valid_ctrl(c) {
            return Err(Error::Corrupt);
        }
    }
    let packed = rd.take(n)?;
    let mut escapes = 0usize;
    for &b in packed {
        if (b & 0x0F) == 15 {
            escapes += 1;
        }
        if (b >> 4) == 15 {
            escapes += 1;
        }
    }
    let _ = rd.take(2 * escapes)?;
    Ok(())
}

/// Checks if a buffer holds a complete encoded mouse beat without mutating `rd`.
/// Useful for non-blocking live socket receivers handling fragmented batches.
pub fn peek_beat_len(buf: &[u8]) -> Result<Option<usize>> {
    let mut rd = Rd::new(buf);
    let n = match rd.var() {
        Ok(v) => usize::try_from(v).map_err(|_| Error::Corrupt)?,
        Err(_) => return if buf.len() >= 10 { Err(Error::Corrupt) } else { Ok(None) },
    };
    if n == 0 || n > MAX_MOUSE_PER_BEAT {
        return Err(Error::Corrupt);
    }
    if rd.left() < 2 * n {
        return Ok(None);
    }
    let ctrls = rd.take(n)?;
    for &c in ctrls {
        if !is_valid_ctrl(c) {
            return Err(Error::Corrupt);
        }
    }
    let packed = rd.take(n)?;
    let mut escapes = 0usize;
    for &b in packed {
        if (b & 0x0F) == 15 {
            escapes += 1;
        }
        if (b >> 4) == 15 {
            escapes += 1;
        }
    }
    let need = 2 * escapes;
    if rd.left() < need {
        return Ok(None);
    }
    let _ = rd.take(need)?;
    Ok(Some(buf.len() - rd.left()))
}

/// Decodes one active beat from `buf`, advancing `state` and returning `(events, consumed)`.
pub fn decode_beat_bytes(buf: &[u8], state: &mut MouseState) -> Result<(Vec<MouseStep>, usize)> {
    let mut rd = Rd::new(buf);
    let steps = decode_beat(&mut rd, state)?;
    Ok((steps, rd.i))
}

/// Skips one active beat from `buf`, returning `consumed`.
pub fn skip_beat_bytes(buf: &[u8]) -> Result<usize> {
    let mut rd = Rd::new(buf);
    skip_beat(&mut rd)?;
    Ok(rd.i)
}
