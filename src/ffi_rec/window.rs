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
        let mut n = Self::decode(&list, end, min_chunks, cancel)?;
        n.chunks = Some(list);
        Ok(n)
    }

    pub(super) fn decode(
        list: &ChunkList,
        end: usize,
        min: usize,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        Self::decode_through(list, end, min, u64::MAX, cancel)
    }

    fn decode_through(
        list: &ChunkList,
        end: usize,
        min: usize,
        floor: u64,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let (a, origin, tail, first) = if floor == u64::MAX {
            list.window(end, min, cancel)?
        } else {
            list.window_for_line(end, min, floor, cancel)?
        };
        let mut n = Self::from_archive(a, list.data_bytes(), origin)?;
        n.window = Window {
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
        let mut next = Self::decode_through(list, end, min, floor, cancel)?;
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
mod tests {
    use super::*;
    use crate::pinot::{
        chunks::ChunkWriter, logical::LineRecord, recorder::PinotRecorder, Codec, BEAT_NS,
    };
    use std::{
        ffi::CString,
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    const ORIGIN: u64 = 1234;
    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn recording() -> (Fixture, ChunkWriter, PinotRecorder) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "pinot-local-player-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let writer = ChunkWriter::new(&path, ORIGIN).unwrap();
        let rec = PinotRecorder::new(4, 80, Codec::Stored);
        (Fixture(path), writer, rec)
    }

    fn append(writer: &mut ChunkWriter, rec: &mut PinotRecorder, i: u64) {
        rec.resize_spatial(80 + i as u16 % 2, 0, 4, 0, false);
        for j in 0..10 {
            rec.logical_append(LineRecord::plain(format!("row{:03}", i * 10 + j), true));
        }
        let f = rec.commit_beat(i * 100).unwrap();
        writer.append(rec, &f).unwrap();
        writer.seal().unwrap();
    }

    #[test]
    fn playback_skips_idle_and_scrolls_across_local_windows() {
        let (root, mut writer, mut rec) = recording();
        for i in 0..12 {
            append(&mut writer, &mut rec, i);
        }
        let file = CString::new(root.0.as_os_str().as_bytes()).unwrap();
        let mut ptr = std::ptr::null_mut();
        let before = metrics::snapshot();
        unsafe {
            assert_eq!(th_play_open(file.as_ptr(), &mut ptr), 0);
            let mut p = Box::from_raw(ptr);
            let p = &mut *p;
            assert_eq!((metrics::snapshot() - before).chunks_decoded, 1);
            let (mut start, mut end) = (0, 0);
            assert_eq!(th_play_range(p, &mut start, &mut end), 0);
            assert_eq!((start, end), (ORIGIN, ORIGIN + 1101 * BEAT_NS));
            let mid = ORIGIN + 600 * BEAT_NS;
            assert_eq!(th_play_seek(p, mid, false), 0);
            assert_eq!(p.0.window.first, 6);
            for (target, expected) in [
                (mid + BEAT_NS, mid + 100 * BEAT_NS),
                (mid - BEAT_NS, mid - 100 * BEAT_NS),
            ] {
                assert_eq!(th_play_idle_target(p, mid, target, start, end, 2), expected);
                assert_eq!(p.0.position, Some((mid, false)));
            }
            let mut changed = false;
            assert_eq!(th_play_wheel(p, 0, 0, 13, &mut changed), 0);
            assert!(changed);
            assert_eq!(p.0.window.first, 5);
            assert_eq!(p.0.player.scroll_up, 13);
            assert_eq!(th_play_seek(p, mid + 100 * BEAT_NS, false), 0);
            assert_eq!(p.0.player.scroll_up, 23);
            assert_eq!(p.0.end(), end);
            let mut count = 0;
            assert_eq!(th_play_scrollback_at(p, mid), 0);
            assert_eq!(th_play_scrollback_size(p, 4, 80, &mut count), 0);
            assert_eq!(count, 67);
            assert_eq!(th_play_scrollback_at(p, 0), 0);
            assert_eq!(th_play_scrollback_count(p, &mut count), 0);
            assert_eq!(count, 117);
        }
    }

    #[test]
    fn linked_seek_retains_transport_framing_and_refreshes_the_tail() {
        use std::ffi::c_void;
        unsafe extern "C" fn size(ctx: *mut c_void, _: i32, out: *mut u64) -> i32 {
            unsafe { *out = (*ctx.cast::<ChunkList>()).size };
            0
        }
        unsafe extern "C" fn read(
            ctx: *mut c_void,
            _: i32,
            at: u64,
            dst: *mut c_void,
            n: usize,
        ) -> i32 {
            i32::from(!unsafe { th_chunks_read(ctx.cast(), at, dst.cast(), n) })
        }
        let (root, mut writer, mut rec) = recording();
        for i in 0..10 {
            append(&mut writer, &mut rec, i);
        }
        let mut files = ChunkList::open(&root.0).unwrap();
        let calls = Calls {
            ctx: std::ptr::addr_of_mut!(files).cast(),
            size,
            read_at: read,
        };
        let before = metrics::snapshot();
        let mut n = Native::linked(calls, files.size).unwrap();
        n.seek(ORIGIN + 400 * BEAT_NS, false).unwrap();
        assert_eq!(n.window.first, 4);
        assert_eq!(n.size, files.size);
        assert!(n.link.is_some());
        let end = n.end();
        n.seek(end, false).unwrap();
        assert_eq!((metrics::snapshot() - before).chunks_decoded, 2);
        append(&mut writer, &mut rec, 10);
        files = ChunkList::open(&root.0).unwrap();
        assert!(n.refresh_incremental().unwrap());
        assert_eq!(n.size, files.size);
        assert_eq!(n.end(), end + 100 * BEAT_NS);
        n.seek(n.end(), false).unwrap();
        assert_eq!(n.player.get_line(19).unwrap().text, "row109");
    }

    #[test]
    fn large_overlap_assembles_once_across_more_than_six_chunks() {
        let (root, mut writer, mut rec) = recording();
        for i in 0..20 {
            append(&mut writer, &mut rec, i);
        }
        let cancel = AtomicBool::new(false);
        let before = metrics::snapshot();
        let mut n = Native::open_window(&root.0, None, 1, &cancel).unwrap();
        assert_eq!(n.older_to_row(83, Some((4, 80)), &cancel).unwrap(), 87);
        let work = metrics::snapshot() - before;
        assert_eq!((work.chunks_decoded, work.lines_indexed), (9, 100));
        assert_eq!(n.line_base(), 110);
    }

    #[test]
    fn repeated_refresh_bounds_independent_rotations() {
        let (root, mut writer, mut rec) = recording();
        append(&mut writer, &mut rec, 0);
        let mut n = Native::open_window(&root.0, None, 1, &AtomicBool::new(false)).unwrap();
        for i in 1..20 {
            append(&mut writer, &mut rec, i);
            n.refresh().unwrap();
            n.seek(n.end(), false).unwrap();
            assert_eq!(n.window.end, i as usize + 1);
            assert!(n.window.end - n.window.first <= 6);
            let last = n.player.logical_head as usize - 1;
            assert_eq!(
                n.player.get_line(last).unwrap().text,
                format!("row{:03}", i * 10 + 9)
            );
        }
    }
}
