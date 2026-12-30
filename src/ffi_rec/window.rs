//! Playback positions remain absolute when only a suffix of the logical arena
//! is resident. Decode preceding rows only on a window boundary.
use super::{native::Native, *};
use crate::pinot::chunks::{self, linked::ChunkList};
use std::sync::atomic::AtomicBool;

#[derive(Default, Copy, Clone)]
pub(super) struct Window {
    pub first: usize,
    pub end: usize,
    pub through: u64,
    pub retain_until: usize,
    // Earlier dependency chunks supply text and an anchor. A timestamp
    // within one of them may still need a preceding picture to be complete.
    valid_from: usize,
    // Height covered at every timestamp of this window at any column count.
    rows: u16,
}

impl Native {
    pub(super) fn open_window(
        root: &Path,
        target: Option<u64>,
        min_chunks: usize,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let path = chunks::session(root, None).map_err(|_| Error::Io)?;
        let mut n = Self::open_selected(&path, target, min_chunks, cancel)?;
        n.root = root.to_owned();
        n.path = path;
        Ok(n)
    }

    pub(super) fn open_selected(
        path: &Path,
        target: Option<u64>,
        min_chunks: usize,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        Self::open_selected_view(path, target, min_chunks, 0, cancel)
    }

    pub(super) fn open_selected_view(
        path: &Path,
        target: Option<u64>,
        min_chunks: usize,
        rows: u16,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        if !path.is_dir() {
            let (archive, size, origin) =
                chunks::open_timed_with_cancel(path, cancel).map_err(|e| match e.kind() {
                    std::io::ErrorKind::Interrupted => Error::Cancelled,
                    std::io::ErrorKind::Unsupported => Error::Unsupported,
                    _ => Error::Corrupt,
                })?;
            return Self::from_archive(archive, size, origin);
        }
        let list = ChunkList::open_session(path).map_err(|_| Error::Io)?;
        let end = target.map_or_else(|| list.len(), |ns| list.at_time(ns));
        let mut n = Self::decode_view(&list, end, min_chunks, rows, cancel)?;
        n.chunks = Some(list);
        Ok(n)
    }

    pub(super) fn decode(
        list: &ChunkList,
        end: usize,
        min: usize,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        Self::decode_view(list, end, min, 0, cancel)
    }

    pub(super) fn decode_view(
        list: &ChunkList,
        end: usize,
        min: usize,
        rows: u16,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        Self::decode_through(list, end, min, u64::MAX, rows, cancel)
    }

    pub(super) fn resident(&self, ns: u64, rows: u16) -> bool {
        let Some(list) = self.chunks.as_ref().filter(|_| self.window.end != 0) else {
            return true;
        };
        self.window.covers(list.at_time(ns)) && (self.window.first == 0 || rows <= self.window.rows)
    }

    fn decode_through(
        list: &ChunkList,
        end: usize,
        min: usize,
        floor: u64,
        rows: u16,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let (a, origin, tail, first, rows) = list.window_for_view(end, min, floor, rows, cancel)?;
        let mut n = Self::from_archive(a, list.data_bytes(), origin)?;
        n.window = Window {
            rows,
            first,
            end,
            through: 0,
            // The usual window is bounded at six. A longer mandatory
            // dependency chain needs some room to append without reloading
            // every frame once the ordinary limit has been reached.
            retain_until: if end - first > 6 { end + 6 } else { first + 6 },
            valid_from: if first == 0 {
                0
            } else {
                end.saturating_sub(min)
            },
        };
        n.tail = Some(Box::new(tail));
        Ok(n)
    }

    fn replace_window(&mut self, end: usize, min: usize, cancel: &AtomicBool) -> Result<()> {
        self.replace_through(end, min, u64::MAX, cancel)
    }

    fn replace_through(
        &mut self,
        end: usize,
        min: usize,
        floor: u64,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let list = self.chunks.as_ref().ok_or(Error::NotFound)?;
        let rows = self.dims.map_or(0, |(h, _)| h as u16);
        let mut next = Self::decode_through(list, end, min, floor, rows, cancel)?;
        if next.origin != self.origin {
            return Err(Error::Corrupt);
        }
        next.window.through = self.end();
        next.link = self.link;
        next.size = self.size;
        next.chunks = self.chunks.take();
        next.root = std::mem::take(&mut self.root);
        next.path = std::mem::take(&mut self.path);
        next.player.speed = self.player.speed;
        next.at = self.at;
        next.dims = self.dims;
        next.selected_end = self.selected_end;
        *self = next;
        Ok(())
    }

    // Estimate the number of preceding logical lines from actual wrap
    // density. Collect the corresponding chunks before assembling the new
    // arena, so a large overlap doesn't repeatedly decode the same suffix.
    fn widen_for_rows(&mut self, missing: u64, cancel: &AtomicBool) -> Result<()> {
        let Window { first, end, .. } = self.window;
        let rows = self.offsets.last().copied().unwrap_or(0) as u64;
        let lines = self.player.logical_head;
        let needed = if rows > lines && lines > 0 {
            (u128::from(missing) * u128::from(lines)).div_ceil(u128::from(rows)) as u64
        } else {
            missing
        };
        let floor = self.line_base().saturating_sub(needed);
        self.replace_through(end, end - first + 1, floor, cancel)
    }

    /// The exact visual count is known only after wrapping. A taller host
    /// or wider columns can expose rows preceding the recorded picture.
    /// An indexed seek prepared for this height normally needs no extension.
    pub(super) fn index_viewport(&mut self, h: u16, w: u16) -> Result<()> {
        self.update_offsets(w)?;
        let Some((ns, spread)) = self.position else {
            return Ok(());
        };
        while self.window.first > 0 && self.chunks.is_some() && self.line_base() != 0 {
            let need = usize::from(h.saturating_sub(self.player.spatial.h_spatial));
            let visible = self.offsets.last().copied().unwrap_or(0) + self.trailing_row();
            if visible >= need {
                break;
            }
            let up = self.player.scroll_up;
            let floor = self.line_base().saturating_sub((need - visible) as u64);
            let end = self.window.end;
            self.replace_through(
                end,
                end - self.window.valid_from,
                floor,
                &AtomicBool::new(false),
            )?;
            self.seek(ns, spread)?;
            self.player.scroll_up = up;
            self.update_offsets(w)?;
        }
        Ok(())
    }

    pub(super) fn older_to_row(
        &mut self,
        target: u64,
        dims: Option<(u32, u32)>,
        cancel: &AtomicBool,
    ) -> Result<u64> {
        let mut count = self.count(dims)?;
        while count < target && self.window.first != 0 && !self.player.spatial.alt_screen() {
            self.widen_for_rows(target - count, cancel)?;
            count = self.count(dims)?;
        }
        Ok(count)
    }

    #[cfg(test)]
    pub(super) fn older(&mut self, cancel: &AtomicBool) -> Result<bool> {
        if self.window.first == 0 {
            return Ok(false);
        }
        self.widen_for_rows(1, cancel)?;
        Ok(true)
    }

    pub(super) fn ensure_time(&mut self, ns: u64) -> Result<()> {
        let Some(list) = self.chunks.as_ref().filter(|_| self.window.end != 0) else {
            return Ok(());
        };
        let end = list.at_time(ns);
        if !self.window.covers(end) {
            // An anchored viewport can straddle the old and new windows as
            // playback steps into the next chunk. Keep its preceding rows.
            let min = if self.player.scroll_up > 0 && end == self.window.end + 1 {
                end - self.window.first
            } else {
                1
            };
            self.replace_window(end, min, &AtomicBool::new(false))?;
        }
        Ok(())
    }

    /// A caller asking for the exact reflowed size needs all lines up to
    /// its timestamp. Local page reads and the async viewer never call this.
    pub(super) fn exact_count(&mut self, dims: Option<(u32, u32)>) -> Result<u64> {
        if let Some(list) = self.chunks.as_ref().filter(|_| self.window.end != 0) {
            let end = if self.at == 0 {
                list.len()
            } else {
                list.at_time(self.at)
            };
            if self.window.first != 0 || self.window.end < end {
                self.replace_window(end, end, &AtomicBool::new(false))?;
            }
        }
        self.count(dims)
    }

    /// Extend only when the requested row would be clipped by the current
    /// window. Keep the playhead on the chosen beat.
    pub(super) fn extend_to_row(
        &mut self,
        time: u64,
        spread: bool,
        target: usize,
        mut limit: usize,
        (h, w): (u16, u16),
    ) -> Result<usize> {
        while target > limit && self.window.first != 0 && !self.player.spatial.alt_screen() {
            self.widen_for_rows((target - limit) as u64, &AtomicBool::new(false))?;
            self.seek(time, spread)?;
            limit = self.index(h, w)?;
        }
        Ok(limit)
    }

    /// A transport query must leave the displayed position untouched. Reuse
    /// a single independent window for all steps in the same idle-skip call.
    pub(super) fn idle_neighbors(
        &self,
        ns: u64,
        probe: &mut Option<Native>,
    ) -> Result<(Option<u64>, Option<u64>)> {
        let Some(list) = self.chunks.as_ref().filter(|_| self.window.end != 0) else {
            return Ok(self.neighbors(ns));
        };
        let end = list.at_time(ns);
        let view = if self.window.covers(end) {
            self
        } else {
            if !probe.as_ref().is_some_and(|n| n.window.covers(end)) {
                *probe = Some(Self::decode(list, end, 1, &AtomicBool::new(false))?);
            }
            probe.as_ref().ok_or(Error::NotFound)?
        };
        let (left, right) = view.neighbors(ns);
        let next = right
            .or_else(|| (view.window.end < list.len()).then(|| list.first_ns(view.window.end)));
        Ok((left, next))
    }

    pub(crate) fn complete_archive(&mut self) -> Result<()> {
        if let Some(list) = self.chunks.as_ref().filter(|_| self.window.end != 0) {
            if self.window.first > 0 || self.window.end != list.len() {
                self.replace_window(list.len(), list.len(), &AtomicBool::new(false))?;
            }
        }
        Ok(())
    }

    // Logical coordinates survive an arena rebase. An absolute visual row
    // would drift whenever the newly loaded prefix contains soft wraps.
    pub(super) fn scroll_anchor(&self) -> Option<(u64, usize)> {
        if self.player.scroll_up == 0 {
            return None;
        }
        let top = self.limit.saturating_sub(self.player.scroll_up);
        let id = self.offsets.partition_point(|&n| n <= top).checked_sub(1)?;
        Some((
            self.line_base().saturating_add(id as u64),
            top - self.offsets[id],
        ))
    }

    pub(super) fn restore_anchor(&mut self, anchor: Option<(u64, usize)>) -> Result<()> {
        let Some((line, within)) = anchor else {
            return Ok(());
        };
        let (h, w) = self.geometry(self.dims)?;
        let limit = self.index(h, w)?;
        let top = if let Some(id) = line.checked_sub(self.line_base()) {
            let id = id as usize;
            let start = self.offsets.get(id).copied().unwrap_or(limit);
            let end = self
                .offsets
                .get(id + 1)
                .copied()
                .unwrap_or(limit.saturating_add(1));
            start.saturating_add(within).min(end.saturating_sub(1))
        } else {
            0
        };
        self.player.scroll_up = limit.saturating_sub(top);
        Ok(())
    }

    pub(super) fn line_base(&self) -> u64 {
        self.tail.as_ref().map_or(0, |t| t.line_base())
    }
}

impl Window {
    fn covers(&self, end: usize) -> bool {
        end > self.valid_from && end <= self.end
    }
}

#[cfg(test)]
#[path = "window_tests.rs"]
mod tests;
