//! Render archive tiles on the decoder thread. Immutable buffers can be
//! shared between successive publications while the user moves or copies.
use super::*;
use crate::state::State;
use native::Native;
use std::collections::VecDeque;

#[derive(Clone)]
struct Page {
    up: u64,
    cells: Arc<Vec<u64>>,
}

type Slice<'a> = (&'a Page, usize);
#[derive(Clone, Default)]
pub(super) struct Pages {
    lru: VecDeque<Page>,
    stride: usize,
    height: usize,
}

impl Pages {
    fn new(rows: u32, cols: u32, bytes: usize) -> Result<Self> {
        crate::state::check_geometry(cols, rows)?;
        if bytes == 0 || bytes > 256 {
            return Err(Error::InvalidArg);
        }
        Ok(Self {
            stride: cols as usize * bytes,
            height: rows as usize,
            ..Self::default()
        })
    }

    // Adjacent tiles also service unaligned wheel gestures. First validate
    // the complete range so a miss cannot partially overwrite the display.
    fn parts(&self, up: u64) -> Option<(&Page, usize, Option<Slice<'_>>)> {
        let row = |p: &Page, r: u64| p.up.checked_sub(r).filter(|&n| n < self.height as u64);
        let p = self
            .lru
            .iter()
            .filter(|p| (up > 0 || p.up == 0) && row(p, up).is_some())
            .min_by_key(|p| p.up)?;
        let offset = row(p, up)? as usize;
        let second = if offset > 0 {
            // Compute the join relative to the two page starts. The
            // second half may lie below the history boundary (negative up).
            let q = self
                .lru
                .iter()
                .filter(|q| q.up > 0 && q.up <= up && p.up - q.up <= self.height as u64)
                .max_by_key(|q| q.up)?;
            Some((q, self.height - (p.up - q.up) as usize))
        } else {
            None
        };
        Some((p, offset, second))
    }
    pub(super) fn copy(&self, up: u64, out: *mut c_void, copied: &mut u64) -> bool {
        let Some((p, row, second)) = self.parts(up) else {
            return false;
        };
        let stride = self.stride;
        let n = (self.height - row) * stride;
        let dst = out.cast::<u8>();
        // SAFETY: the host provides a full writable page. The immutable
        // buffers contain exactly height rows, clipped above by parts().
        unsafe {
            std::ptr::copy_nonoverlapping(p.cells.as_ptr().cast::<u8>().add(row * stride), dst, n);
            if let Some((q, start)) = second {
                std::ptr::copy_nonoverlapping(
                    q.cells.as_ptr().cast::<u8>().add(start * stride),
                    dst.add(n),
                    row * stride,
                );
            }
        }
        *copied += (stride * self.height) as u64;
        true
    }
    pub(super) fn needs_prefetch(&self, up: u64, count: u64) -> bool {
        let span = self.height as u64 * 2;
        self.parts((up + span).min(count)).is_none()
            || self.parts(up.saturating_sub(span).max(1)).is_none()
    }

    fn rebase(&mut self, was: th_scroll_info, now: th_scroll_info) {
        if was.count == now.count {
            return;
        }
        for page in &mut self.lru {
            let top = was.count - page.up;
            if top < was.head_rows {
                page.up = now.count - top;
            }
        }
    }

    fn touch(&mut self, up: u64) {
        if let Some(i) = self.lru.iter().position(|p| p.up == up) {
            let p = self.lru.remove(i).unwrap();
            self.lru.push_front(p);
        }
    }
}

pub(super) struct Engine {
    source: Source,
    cell_bytes: usize,
    render: Render,
    play: Option<th_play>,
    scratch: Option<State>,
    pages: Pages,
    info: th_scroll_info,
    prior: History,
}

impl Engine {
    pub(super) fn new(source: Source, cell_bytes: usize, render: Render) -> Self {
        Self {
            source,
            cell_bytes,
            render,
            play: None,
            scratch: None,
            pages: Pages::default(),
            info: Default::default(),
            prior: History::default(),
        }
    }
    fn open(&self, cancel: &AtomicBool) -> Result<th_play> {
        let n = match &self.source {
            Source::File(path) => Native::open_window(path, None, 1, cancel)?,
            Source::Linked(calls) => {
                let mut size = 0;
                if unsafe { (calls.size)(calls.ctx, 1, &mut size) } != 0 {
                    return Err(Error::Io);
                }
                Native::linked_cancel(*calls, size, cancel)?
            }
        };
        Ok(th_play(Box::new(n)))
    }
    fn layout(&mut self, l: &Layout, cancel: &AtomicBool) -> Result<()> {
        let pages = Pages::new(l.rows, l.cols, self.cell_bytes)?;
        let mut reuse = false;
        let mut reload = true;
        if let Some(play) = &mut self.play {
            let n = &mut play.0;
            let old = (n.size, n.player.archive.total_beats);
            reload = l.refresh && !n.refresh_incremental().unwrap_or(false);
            reuse = !reload
                && old == (n.size, n.player.archive.total_beats)
                && self.info.rows == l.rows
                && self.info.cols == l.cols
                && (n.window.first == 0 || n.limit as u64 >= l.live + u64::from(l.rows) * 3);
        }
        // Invalidate stale geometry before any fallible reflow or reload.
        // An interrupted layout must never be reused as a completed one.
        if !reuse {
            self.info = th_scroll_info::default();
            self.pages = Pages::default();
            self.prior = History::default();
        }
        if reload {
            self.play = None;
            self.play = Some(self.open(cancel)?);
        }
        let play = self.play.as_mut().unwrap();
        let n = &mut play.0;
        let dims = Some((l.rows, l.cols));
        // Probe only the suffix which can overlap the immutable live ring.
        let depth = if l.warm_step > 0 {
            l.warm_step.max(l.live)
        } else {
            l.live + u64::from(l.rows) * 3
        };
        let count = n.older_to_row(depth, dims, cancel)?;
        let base = if n.player.spatial.alt_screen() {
            0
        } else {
            n.line_base()
        };
        let terminal = !n.player.spatial.alt_screen();
        let overlap = match &l.snapshot {
            Some(s) if count > 0 => unsafe { (s.probe)(s.ctx, play, count, l.rows, l.cols) },
            _ => 0,
        };
        if overlap > count {
            return Err(Error::Io);
        }
        if reuse {
            self.info.overlap = overlap;
            return Ok(());
        }
        self.info = th_scroll_info {
            count: count + base,
            head_rows: 0,
            overlap,
            rows: l.rows,
            cols: l.cols,
            terminal,
        };
        self.pages = pages;
        if self.scratch.is_none() {
            self.scratch = Some(State::new(l.cols, l.rows)?);
        }
        Ok(())
    }

    fn tile(&mut self, up: u64, cancel: &AtomicBool) -> Result<()> {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if let Some((a, _, b)) = self.pages.parts(up) {
            let (a, b) = (a.up, b.map(|(p, _)| p.up));
            self.pages.touch(a);
            if let Some(b) = b {
                self.pages.touch(b);
            }
            return Ok(());
        }
        let info = self.info;
        let n = &mut self.play.as_mut().ok_or(Error::NotFound)?.0;
        let (view, local) = if up <= n.limit as u64 {
            (&mut **n, up)
        } else {
            let page = self.prior.page(n, up, &mut self.info, cancel)?;
            self.pages.rebase(info, self.info);
            page
        };
        let state = self.scratch.as_mut().ok_or(Error::NotFound)?;
        view.scroll(state, local, info.rows, info.cols)?;
        let bytes = self.pages.stride * self.pages.height;
        let mut cells = vec![0u64; bytes.div_ceil(8)];
        metrics::allocated(bytes);
        if !unsafe {
            (self.render)(
                th_state::borrow_state(state),
                view.first_wrapped(),
                info.rows,
                info.cols,
                cells.as_mut_ptr().cast(),
            )
        } {
            return Err(Error::Io);
        }
        // Five viewport pages, two seam pages, and room for reverse motion.
        self.pages.lru.push_front(Page {
            up,
            cells: Arc::new(cells),
        });
        self.pages.lru.truncate(12);
        Ok(())
    }

    pub(super) fn execute(&mut self, cmd: &Command) -> Result<(th_scroll_info, Pages)> {
        if let Some(l) = &cmd.layout {
            self.layout(l, &cmd.cancel)?;
            if l.warm_step > 0 {
                let up = l.warm_step.saturating_sub(l.live) + self.info.overlap;
                if self.info.count > 0 {
                    self.tile(up.min(self.info.count), &cmd.cancel)?;
                }
                return Ok((self.info, self.pages.clone()));
            }
        }
        let info = self.info;
        if info.count > 0 {
            let h = u64::from(info.rows);
            let mut center = cmd.up.min(info.count);
            let published = if cmd.layout.is_some() {
                info
            } else {
                cmd.published
            };
            let top = published.count.saturating_sub(cmd.up);
            if center > self.play.as_ref().unwrap().0.limit as u64
                && top <= published.head_rows + 4 * h
            {
                self.prior.forward(
                    &self.play.as_ref().unwrap().0,
                    top + 2 * h,
                    &mut self.info,
                    &cmd.cancel,
                )?;
                self.pages.rebase(info, self.info);
                center = self.info.count.saturating_sub(top).max(1);
            }
            self.tile(center, &cmd.cancel)?;
            for distance in [h, 2 * h] {
                self.tile((center + distance).min(self.info.count), &cmd.cancel)?;
                self.tile(center.saturating_sub(distance).max(1), &cmd.cancel)?;
            }
            for distance in [h, 2 * h] {
                self.tile((info.overlap + distance).min(self.info.count), &cmd.cancel)?;
            }
        }
        Ok((self.info, self.pages.clone()))
    }
}

#[path = "scroll_history.rs"]
mod history;
use history::History;
