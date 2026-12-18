//! Per-beat mouse event staging and single-block `OP_MOUSE` flushing for `Recorder`.

use super::{
    ctrl_is_motion, ctrl_is_press, ctrl_is_release, ctrl_is_wheel, encode_beat, MouseAcquirer,
    MouseState, MouseStep, MAX_MOUSE_PER_BEAT,
};
use crate::rec::moves::{MoveWriter, OP_MOUSE};
use crate::rec::recorder::{One, Recorder};
use crate::{Error, Result, BEAT_NS};
use std::collections::VecDeque;

#[derive(Clone, Debug, Default)]
pub(crate) struct MouseStage {
    pub(crate) acquirer: MouseAcquirer,
    pub(crate) pending_beat: Option<u64>,
    pending: VecDeque<MouseStep>,
    last_beat: Option<u64>,
}

impl MouseStage {
    #[inline]
    pub(crate) fn pending_before(&self, beat: u64) -> bool {
        self.pending_beat.is_some_and(|b| b < beat) && !self.pending.is_empty()
    }
}

fn click(down: MouseStep, up: MouseStep) -> bool {
    ctrl_is_press(down.ctrl)
        && ctrl_is_release(up.ctrl)
        && up.ctrl & 3 == down.ctrl & 3
        && (up.x, up.y) == (down.x, down.y)
}

impl Recorder {
    /// Sample the last position in a beat. A button or wheel action owns
    /// its cell. Motion following it starts the next beat.
    pub fn mouse(&mut self, now_ns: u64, ctrl: u8, x: u16, y: u16) -> Result<bool> {
        let raw = now_ns
            .checked_sub(self.origin_ns)
            .ok_or(Error::InvalidArg)?
            / BEAT_NS;
        let beat = raw
            .max(self.reached().unwrap_or(0))
            .max(self.mouse_stage.last_beat.map_or(0, |b| b + 1));
        self.settle_mouse(beat)?;
        let stage = &mut self.mouse_stage;
        let replace = stage.pending.back().is_some_and(|s| {
            ctrl_is_motion(s.ctrl) || (ctrl_is_wheel(s.ctrl) && ctrl_is_wheel(ctrl))
        });
        if !replace && stage.pending.len() >= MAX_MOUSE_PER_BEAT {
            return Err(Error::BudgetExceeded);
        }
        let Some(step) = stage.acquirer.accept(ctrl, x, y)? else {
            return Ok(false);
        };
        if replace {
            stage.pending.pop_back();
        }
        stage.pending_beat.get_or_insert(beat);
        stage.pending.push_back(step);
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

    /// End of the next pending beat on the recorder clock.
    pub fn mouse_deadline_ns(&self) -> Option<u64> {
        let end = self.mouse_stage.pending_beat?.checked_add(1)?;
        self.origin_ns.checked_add(end.checked_mul(BEAT_NS)?)
    }

    /// Keep the true stop time for a short final beat. Only extend a
    /// recording when an action needs a beat that has yet to start.
    pub fn mouse_end_ns(&self, now_ns: u64) -> u64 {
        let Some(mut end) = self.mouse_stage.pending_beat else {
            return now_ns;
        };
        let mut pending = self.mouse_stage.pending.iter().copied().peekable();
        while let Some(first) = pending.next() {
            pending.next_if(|&next| click(first, next));
            end += 1;
        }
        let start = self
            .origin_ns
            .saturating_add((end - 1).saturating_mul(BEAT_NS));
        if start < now_ns {
            now_ns
        } else {
            start.saturating_add(BEAT_NS)
        }
    }

    /// Flushes any completed mouse beat strictly earlier than `now_ns`'s beat
    /// so `.tail` files and live `THSTRM06` subscribers observe mouse-only
    /// beats promptly once their 62.5 ms window closes, without ever splitting
    /// an open beat into multiple blocks.
    pub fn flush_mouse_settled(&mut self, now_ns: u64) -> Result<()> {
        self.publish_mouse(now_ns).map(|_| ())
    }

    fn settle_mouse(&mut self, beat: u64) -> Result<bool> {
        if !self.mouse_stage.pending_before(beat) {
            return Ok(false);
        }
        if self.motion.has_staged() {
            self.flush_motion(true)?;
        }
        self.mouse_before(beat)?;
        Ok(true)
    }

    pub(crate) fn mouse_before(&mut self, beat: u64) -> Result<()> {
        while self.mouse_stage.pending_before(beat) {
            self.flush_mouse()?;
        }
        Ok(())
    }

    pub(crate) fn publish_mouse(&mut self, now_ns: u64) -> Result<bool> {
        let beat = now_ns
            .checked_sub(self.origin_ns)
            .ok_or(Error::InvalidArg)?
            / BEAT_NS;
        self.settle_mouse(beat)
    }

    /// Resets the mouse layer's delta prediction and button/modifier state
    /// (the next mouse report will escape both coordinates).
    pub fn reset_mouse(&mut self, now_ns: u64) -> Result<()> {
        self.flush_mouse_settled(now_ns)?;
        self.flush_mouse()?;
        self.mouse_stage = MouseStage::default();
        self.frame.mouse = MouseState::default();
        Ok(())
    }

    /// Emits the staged `pending` events as a single `OP_MOUSE` opcode at `pending_beat`.
    pub(crate) fn flush_mouse(&mut self) -> Result<()> {
        let Some(beat) = self.mouse_stage.pending_beat.take() else {
            return Ok(());
        };
        let stage = &mut self.mouse_stage;
        let Some(first) = stage.pending.pop_front() else {
            return Ok(());
        };
        let mut events = [first; 2];
        // A click has one endpoint. The existing pair of control bytes
        // preserves modifiers and the final held state on the live link.
        let mut n = 1;
        if stage.pending.front().is_some_and(|&up| click(first, up)) {
            events[1] = stage.pending.pop_front().unwrap();
            n = 2;
        }
        if !stage.pending.is_empty() {
            stage.pending_beat = Some(beat + 1);
        }
        let prev = self.frame.mouse;
        if ctrl_is_motion(first.ctrl)
            && prev.valid
            && (first.x, first.y, first.mods()) == (prev.x, prev.y, prev.mods)
        {
            return Ok(());
        }
        stage.last_beat = Some(beat);
        if self.one == One::Begun {
            MoveWriter::one(&mut self.open.as_mut().expect("open").body);
            self.one = One::Asked;
        }
        let offset = beat.checked_mul(BEAT_NS).ok_or(Error::InvalidArg)?;
        self.go(self
            .origin_ns
            .checked_add(offset)
            .ok_or(Error::InvalidArg)?)?;
        MoveWriter::mouse(
            &mut self.open.as_mut().expect("open").body,
            &mut self.frame.mouse,
            &events[..n],
        )
    }
}

impl MoveWriter {
    pub fn mouse(out: &mut Vec<u8>, state: &mut MouseState, events: &[MouseStep]) -> Result<()> {
        out.push(OP_MOUSE);
        encode_beat(state, events, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rec::chunk::Chunk;

    fn capture(xs: &[u16]) -> Vec<u8> {
        let mut r = Recorder::new(8, 100, 0);
        for &x in xs {
            r.mouse(1, 11, x, 3).unwrap();
        }
        r.finish().unwrap();
        r.take_chunks().pop().unwrap()
    }

    #[test]
    fn a_sweep_costs_one_endpoint_even_after_thousands_of_reports() {
        let xs: Vec<_> = (0..96).cycle().take(9600).collect();
        assert_eq!(capture(&xs), capture(&[95]));
        let mut r = Recorder::new(8, 100, 0);
        r.mouse(1, 11, 25, 3).unwrap();
        r.mouse(BEAT_NS, 11, 45, 3).unwrap();
        r.mouse(BEAT_NS, 11, 25, 3).unwrap();
        r.finish().unwrap();
        assert_eq!(r.take_chunks().pop().unwrap(), capture(&[25]));
    }

    #[test]
    fn each_click_owns_a_beat_and_motion_follows_the_action() {
        let mut r = Recorder::new(8, 100, 0);
        for (ctrl, x) in [(11, 3), (0, 5), (4, 5), (11, 6), (0, 8), (4, 8), (11, 12)] {
            r.mouse(1, ctrl, x, 3).unwrap();
        }
        assert_eq!(r.mouse_deadline_ns(), Some(BEAT_NS));
        r.flush_mouse_settled(BEAT_NS).unwrap();
        assert_eq!(r.mouse_deadline_ns(), Some(2 * BEAT_NS));
        assert_eq!(r.frame().mouse.x, 5);
        assert!(r.has_staged_mouse());
        r.bell(3 * BEAT_NS).unwrap();
        assert_eq!(r.mouse_deadline_ns(), None);
        r.finish().unwrap();
        let (c, _) = Chunk::parse(&r.take_chunks()[0]).unwrap();
        for (beat, x) in [(2, 12), (0, 5), (1, 8)] {
            let m = c.seek(beat, None, None).unwrap().mouse;
            assert_eq!((m.x, m.y, m.held), (x, 3, 0));
        }
    }
}
