//! Stateful per-source live mouse batcher, fragmented stream reassembler, and SGR converter.

use super::super::mouse::{
    decode_beat, encode_beat, is_valid_ctrl, peek_beat_len, MouseAcquirer, MouseState, MouseStep,
    CTRL_ALT, CTRL_BTN_MASK, CTRL_CTRL, CTRL_MOTION, CTRL_RELEASE, CTRL_SHIFT, CTRL_WHEEL,
    MAX_MOUSE_PER_BEAT,
};
use super::super::Rd;
use super::wire::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseKind};
use crate::{Error, Result};

impl MouseStep {
    /// Converts a structured `MouseEvent` into a compact `MouseStep`.
    pub fn from_mouse_event(m: MouseEvent) -> Self {
        let mut ctrl = match m.kind {
            MouseKind::Press(b) => btn_bits(b),
            MouseKind::Release(b) => CTRL_RELEASE | btn_bits(b),
            MouseKind::Drag(b) => CTRL_MOTION | btn_bits(b),
            MouseKind::Move => CTRL_MOTION | 3,
            MouseKind::WheelUp => CTRL_WHEEL,
            MouseKind::WheelDown => CTRL_WHEEL | 1,
            MouseKind::WheelLeft => CTRL_WHEEL | 2,
            MouseKind::WheelRight => CTRL_WHEEL | 3,
        };
        if m.mods.shift {
            ctrl |= CTRL_SHIFT;
        }
        if m.mods.alt {
            ctrl |= CTRL_ALT;
        }
        if m.mods.ctrl {
            ctrl |= CTRL_CTRL;
        }
        Self { ctrl, x: m.col, y: m.row }
    }

    /// Converts a compact `MouseStep` back into a structured `MouseEvent`.
    pub fn to_mouse_event(self) -> Result<MouseEvent> {
        if !is_valid_ctrl(self.ctrl) {
            return Err(Error::Corrupt);
        }
        let mods = KeyModifiers {
            shift: self.ctrl & CTRL_SHIFT != 0,
            alt: self.ctrl & CTRL_ALT != 0,
            ctrl: self.ctrl & CTRL_CTRL != 0,
        };
        let low = self.ctrl & CTRL_BTN_MASK;
        let kind = if self.ctrl & CTRL_WHEEL != 0 {
            match low {
                0 => MouseKind::WheelUp,
                1 => MouseKind::WheelDown,
                2 => MouseKind::WheelLeft,
                3 => MouseKind::WheelRight,
                _ => return Err(Error::Corrupt),
            }
        } else if self.ctrl & CTRL_MOTION != 0 {
            match low {
                0 => MouseKind::Drag(MouseButton::Left),
                1 => MouseKind::Drag(MouseButton::Middle),
                2 => MouseKind::Drag(MouseButton::Right),
                3 => MouseKind::Move,
                _ => return Err(Error::Corrupt),
            }
        } else if self.ctrl & CTRL_RELEASE != 0 {
            MouseKind::Release(btn_from_bits(low)?)
        } else {
            MouseKind::Press(btn_from_bits(low)?)
        };
        Ok(MouseEvent { kind, col: self.x, row: self.y, mods })
    }

    /// Formats this step as an xterm SGR (`\x1b[<cb;cx;cyM/m`) sequence.
    pub fn to_sgr_bytes(self) -> Vec<u8> {
        let low = self.ctrl & CTRL_BTN_MASK;
        let release = (self.ctrl & (CTRL_WHEEL | CTRL_MOTION | CTRL_RELEASE)) == CTRL_RELEASE;
        let mut cb = if self.ctrl & CTRL_WHEEL != 0 {
            64 + low
        } else if self.ctrl & CTRL_MOTION != 0 {
            32 + low
        } else {
            low
        };
        if self.ctrl & CTRL_SHIFT != 0 {
            cb |= 4;
        }
        if self.ctrl & CTRL_ALT != 0 {
            cb |= 8;
        }
        if self.ctrl & CTRL_CTRL != 0 {
            cb |= 16;
        }
        let cx = u32::from(self.x) + 1;
        let cy = u32::from(self.y) + 1;
        let suffix = if release { 'm' } else { 'M' };
        format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes()
    }

    /// Converts an SGR button code `cb` (`0..127`), 1-based `(cx, cy)`, and `release` flag into a `MouseStep`.
    pub fn from_sgr(cb: u16, cx: u16, cy: u16, release: bool) -> Option<Self> {
        let low = (cb & 3) as u8;
        let mut ctrl = if cb & 64 != 0 {
            CTRL_WHEEL | low
        } else if cb & 32 != 0 {
            CTRL_MOTION | low
        } else if release {
            if low >= 3 {
                return None;
            }
            CTRL_RELEASE | low
        } else {
            if low >= 3 {
                return None;
            }
            low
        };
        if cb & 4 != 0 {
            ctrl |= CTRL_SHIFT;
        }
        if cb & 8 != 0 {
            ctrl |= CTRL_ALT;
        }
        if cb & 16 != 0 {
            ctrl |= CTRL_CTRL;
        }
        is_valid_ctrl(ctrl).then_some(Self {
            ctrl,
            x: cx.saturating_sub(1),
            y: cy.saturating_sub(1),
        })
    }
}

/// Scans `buf` and extracts all complete SGR (`\x1b[<b;x;yM/m`) mouse steps without mutating non-mouse bytes.
pub fn scan_sgr_mouse(mut b: &[u8]) -> Vec<MouseStep> {
    let mut out = Vec::new();
    while let Some(pos) = b.windows(3).position(|w| w == b"\x1b[<") {
        b = &b[pos + 3..];
        if let Some(end_off) = b.iter().position(|&c| c == b'M' || c == b'm') {
            let release = b[end_off] == b'm';
            if let Ok(s) = std::str::from_utf8(&b[..end_off]) {
                let mut it = s.split(';');
                if let (Some(cb), Some(cx), Some(cy), None) = (
                    it.next().and_then(|v| v.parse::<u16>().ok()),
                    it.next().and_then(|v| v.parse::<u16>().ok()),
                    it.next().and_then(|v| v.parse::<u16>().ok()),
                    it.next(),
                ) {
                    if let Some(step) = MouseStep::from_sgr(cb, cx, cy, release) {
                        out.push(step);
                    }
                }
            }
            b = &b[end_off + 1..];
        } else {
            break;
        }
    }
    out
}

fn btn_bits(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

fn btn_from_bits(b: u8) -> Result<MouseButton> {
    match b {
        0 => Ok(MouseButton::Left),
        1 => Ok(MouseButton::Middle),
        2 => Ok(MouseButton::Right),
        _ => Err(Error::Corrupt),
    }
}

/// Per-input-source mouse encoder/decoder maintaining independent TX and RX
/// delta coordinate references across live packets and reconnects.
#[derive(Clone, Debug, Default)]
pub struct MouseLink {
    tx_acq: MouseAcquirer,
    tx_wire: MouseState,
    tx_pending: Vec<MouseStep>,
    rx_state: MouseState,
}

impl MouseLink {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets outgoing acquisition and delta reference (must be called on reconnect).
    pub fn reset_tx(&mut self) {
        self.tx_acq.set_state(MouseState::default());
        self.tx_wire = MouseState::default();
        self.tx_pending.clear();
    }

    /// Resets incoming delta reference (used for a new client connection).
    pub fn reset_rx(&mut self) {
        self.rx_state = MouseState::default();
    }

    pub fn tx_state(&self) -> MouseState {
        self.tx_wire
    }

    pub fn rx_state(&self) -> MouseState {
        self.rx_state
    }

    pub fn has_pending(&self) -> bool {
        !self.tx_pending.is_empty()
    }

    /// Filters and queues one raw mouse report for the next outgoing batch.
    pub fn push_step(&mut self, ctrl: u8, x: u16, y: u16) -> Result<bool> {
        if let Some(step) = self.tx_acq.accept(ctrl, x, y)? {
            self.tx_pending.push(step);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Filters and queues a structured `MouseEvent` for the next outgoing batch.
    pub fn push_event(&mut self, ev: MouseEvent) -> Result<bool> {
        let step = MouseStep::from_mouse_event(ev);
        self.push_step(step.ctrl, step.x, step.y)
    }

    /// Drains up to `MAX_MOUSE_PER_BEAT` queued steps into one compact mouse payload.
    pub fn flush_batch(&mut self) -> Result<Option<Vec<u8>>> {
        if self.tx_pending.is_empty() {
            return Ok(None);
        }
        let take = self.tx_pending.len().min(MAX_MOUSE_PER_BEAT);
        let mut out = Vec::with_capacity(1 + 2 * take + 4);
        encode_beat(&mut self.tx_wire, &self.tx_pending[..take], &mut out)?;
        self.tx_pending.drain(..take);
        Ok(Some(out))
    }

    /// Drains up to `MAX_MOUSE_PER_BEAT` queued steps into an `InputEvent::MouseBatch`.
    pub fn flush_packet(&mut self) -> Result<Option<InputEvent>> {
        Ok(self.flush_batch()?.map(InputEvent::MouseBatch))
    }

    /// Decodes one complete compact mouse batch against this source's `rx_state`.
    pub fn decode_batch(&mut self, bytes: &[u8]) -> Result<Vec<MouseStep>> {
        let mut rd = Rd::new(bytes);
        let steps = decode_beat(&mut rd, &mut self.rx_state)?;
        if !rd.end() {
            return Err(Error::Corrupt);
        }
        Ok(steps)
    }

    /// Non-blocking stream reassembler: consumes all complete batches from `buf`,
    /// leaving any trailing partial batch intact for subsequent socket reads.
    pub fn decode_stream(&mut self, buf: &mut Vec<u8>) -> Result<Vec<MouseStep>> {
        let mut all = Vec::new();
        let mut consumed = 0usize;
        while consumed < buf.len() {
            match peek_beat_len(&buf[consumed..]) {
                Ok(Some(len)) => {
                    let mut rd = Rd::new(&buf[consumed..consumed + len]);
                    let steps = decode_beat(&mut rd, &mut self.rx_state)?;
                    all.extend(steps);
                    consumed += len;
                }
                Ok(None) => break,
                Err(e) => {
                    buf.drain(..consumed);
                    return Err(e);
                }
            }
        }
        if consumed > 0 {
            buf.drain(..consumed);
        }
        Ok(all)
    }

    /// Decodes either `InputEvent::MouseBatch` or single `InputEvent::Mouse`,
    /// keeping `rx_state` coherent and returning `(steps, sgr_vt_bytes)`.
    pub fn accept_input(&mut self, ev: &InputEvent) -> Result<Option<(Vec<MouseStep>, Vec<u8>)>> {
        match ev {
            InputEvent::MouseBatch(bytes) => {
                let steps = self.decode_batch(bytes)?;
                let mut vt = Vec::with_capacity(steps.len() * 14);
                for s in &steps {
                    vt.extend_from_slice(&s.to_sgr_bytes());
                }
                Ok(Some((steps, vt)))
            }
            InputEvent::Mouse(m) => {
                let step = MouseStep::from_mouse_event(*m);
                self.rx_state.apply_step(step.ctrl, step.x, step.y);
                let vt = step.to_sgr_bytes();
                Ok(Some((vec![step], vt)))
            }
            _ => Ok(None),
        }
    }
}
