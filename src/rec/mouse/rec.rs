//! Per-beat mouse event staging and single-block `OP_MOUSE` flushing for `Recorder`.

use super::{encode_beat, MouseAcquirer, MouseState, MouseStep};
use crate::rec::moves::{MoveWriter, OP_MOUSE};
use crate::rec::recorder::{One, Recorder};
use crate::{Error, Result, BEAT_NS};

#[derive(Clone, Debug, Default)]
pub(crate) struct MouseStage {
    pub(crate) acquirer: MouseAcquirer,
    pub(crate) pending_beat: Option<u64>,
    pub(crate) pending: Vec<MouseStep>,
}

impl MouseStage {
    #[inline]
    pub(crate) fn pending_before(&self, beat: u64) -> bool {
        self.pending_beat.is_some_and(|b| b < beat) && !self.pending.is_empty()
    }
}

impl Recorder {
    /// Records a single terminal mouse report `(ctrl, x, y)` at `now_ns`.
    /// Redundant consecutive motion reports at the same cell, held buttons,
    /// and modifiers are omitted automatically.
    pub fn mouse(&mut self, now_ns: u64, ctrl: u8, x: u16, y: u16) -> Result<bool> {
        let raw_beat = now_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS;
        let beat = raw_beat.max(self.reached().unwrap_or(0));
        if self.mouse_stage.pending_before(beat) {
            if self.motion.has_staged() {
                self.flush_motion(true)?;
            }
            self.flush_mouse()?;
        }
        let Some(step) = self.mouse_stage.acquirer.accept(ctrl, x, y)? else {
            return Ok(false);
        };
        self.mouse_stage.pending_beat = Some(beat);
        self.mouse_stage.pending.push(step);
        Ok(true)
    }

    /// Records a pre-decoded batch of mouse reports at `now_ns` (e.g. received
    /// from a live return-channel packet), re-filtering against the recorder's
    /// unified acquisition state.
    pub fn mouse_batch(&mut self, now_ns: u64, steps: &[MouseStep]) -> Result<usize> {
        let mut kept = 0usize;
        for s in steps {
            if self.mouse(now_ns, s.ctrl, s.x, s.y)? {
                kept += 1;
            }
        }
        Ok(kept)
    }

    /// Whether one or more mouse events are staged in the current beat waiting to flush.
    #[inline]
    pub fn has_staged_mouse(&self) -> bool {
        !self.mouse_stage.pending.is_empty()
    }

    /// Flushes any completed mouse beat strictly earlier than `now_ns`'s beat
    /// so `.tail` files and live `THSTRM06` subscribers observe mouse-only
    /// beats promptly once their 62.5 ms window closes, without ever splitting
    /// an open beat into multiple blocks.
    pub fn flush_mouse_settled(&mut self, now_ns: u64) -> Result<()> {
        let beat = now_ns.checked_sub(self.origin_ns).ok_or(Error::InvalidArg)? / BEAT_NS;
        if self.mouse_stage.pending_before(beat) {
            if self.motion.has_staged() {
                self.flush_motion(true)?;
            }
            self.flush_mouse()?;
        }
        Ok(())
    }

    /// Resets the mouse layer's delta prediction and button/modifier state
    /// (the next mouse report will escape both coordinates).
    pub fn reset_mouse(&mut self, now_ns: u64) -> Result<()> {
        self.flush_mouse()?;
        let _ = now_ns;
        self.mouse_stage.acquirer.set_state(MouseState::default());
        self.frame.mouse = MouseState::default();
        Ok(())
    }

    /// Emits the staged `pending` events as a single `OP_MOUSE` opcode at `pending_beat`.
    pub(crate) fn flush_mouse(&mut self) -> Result<()> {
        let Some(beat) = self.mouse_stage.pending_beat.take() else {
            return Ok(());
        };
        let events = std::mem::take(&mut self.mouse_stage.pending);
        if events.is_empty() {
            return Ok(());
        }
        if self.one == One::Begun {
            MoveWriter::one(&mut self.open.as_mut().expect("open").body);
            self.one = One::Asked;
        }
        self.go(self.origin_ns + beat * BEAT_NS)?;
        MoveWriter::mouse(
            &mut self.open.as_mut().expect("open").body,
            &mut self.frame.mouse,
            &events,
        )
    }
}

impl MoveWriter {
    pub fn mouse(out: &mut Vec<u8>, state: &mut MouseState, events: &[MouseStep]) -> Result<()> {
        out.push(OP_MOUSE);
        encode_beat(state, events, out)
    }
}
