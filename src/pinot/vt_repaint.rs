//! Some inline terminals clear and replay their own transcript after SIGWINCH.
//! Keep processing every byte in the VT. Do not turn the physical displacement
//! of that repaint into a second recording of the transcript.
use super::compose::{rows_to_line_record, wrap_line};
use super::recorder::PinotRecorder;
use super::vt::PinotVt;

/// An already displayed row for which the application supplied a different
/// line break. It has no safe logical patch target.
pub(super) const REPAINTED: u64 = u64::MAX;

#[derive(Default, Clone, Copy)]
pub(super) enum Repaint {
    #[default]
    Idle,
    Resized(u16),
    Cleared(u16),
    Drawing(u16),
    Follow(u16),
}

impl Repaint {
    pub(super) fn drawing(self) -> bool { matches!(self, Self::Drawing(_)) }

    pub(super) fn clear(&mut self) {
        if let Self::Resized(depth) = *self { *self = Self::Cleared(depth); }
    }

    pub(super) fn erase_history(&mut self) -> bool {
        if let Self::Cleared(depth) = *self {
            *self = Self::Drawing(depth);
            true
        } else {
            false
        }
    }

    pub(super) fn printed(&mut self) {
        if !self.drawing() { *self = Self::Idle; }
    }

    pub(super) fn follow(&mut self) {
        if let Self::Follow(depth) = *self {
            *self = Self::Drawing(depth);
        }
    }
}

fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

impl PinotVt {
    pub(super) fn end_repaint(&mut self, rec: &mut PinotRecorder) {
        let Repaint::Drawing(depth) = self.repaint else { return };
        if self.active != 0 || self.pinned_bottom {
            self.repaint = Repaint::Idle;
            return;
        }
        self.repaint = Repaint::Follow(depth);
        self.band_rows = Some(depth);
        let Some((stop, _)) = self.band() else { return };
        self.prefix_dirty = false;
        self.prefix_edited = false;
        self.row_lines.fill(None);
        self.row_lines[..stop as usize].fill(Some(REPAINTED));
        self.prev_primary_snap.copy_from(&self.primary);
        self.snap_epoch = self.primary_epoch;

        // Offset zero is immediately above the widget. Compare only the
        // three most recent physical fragments at the new terminal width.
        const MATCH: usize = 3;
        let mut prior = Vec::new();
        for line in rec.logical.lines.iter().rev().filter(|l| !l.truncated) {
            for part in wrap_line(0, line, self.primary.cols, None).into_iter().rev() {
                let text = part.text.trim_end_matches(' ');
                prior.push((fingerprint(text), text));
                if prior.len() == MATCH { break; }
            }
            if prior.len() == MATCH { break; }
        }
        if prior.len() < MATCH || stop < MATCH as u16 { return; }
        let mut window = std::collections::VecDeque::with_capacity(MATCH);
        let mut start = stop;
        for row in (0..stop).rev() {
            let text = rows_to_line_record(&self.primary, &rec.glyphs, row, row, true).text;
            window.push_back((fingerprint(&text), text));
            if window.len() < MATCH { continue; }
            let end = row + MATCH as u16;
            if !self.primary.wraps[end as usize - 1] && window.iter().zip(&prior)
                .all(|((h, line), (old, text))| h == old && line == text)
            {
                start = end;
                break;
            }
            window.pop_front();
        }
        // Leave repainted fragments unmapped. Patching a single fragment
        // later would replace the full original logical line.
        while start < stop {
            let mut last = start;
            while last + 1 < stop && self.primary.wraps[last as usize] { last += 1; }
            let line = rows_to_line_record(&self.primary, &rec.glyphs, start, last, true);
            let id = rec.logical_append(line);
            self.row_lines[start as usize..=last as usize].fill(Some(id));
            start = last + 1;
        }
    }
}
