//! Native presentation of the shared Pinot player. The row directory is
//! retained across seeks and appends, never written to the recording.
#[path = "native_index.rs"]
mod index;
use super::*;
use crate::{
    cell::{Cell, Cursor, RowMeta, ROLE_CONTINUATION, ROLE_EMPTY, ROLE_LEADING, ROW_SOFT_WRAP, ROW_SPATIAL},
    pinot::{
        chunks,
        color::{attr, decode_color, DecodedColor},
        compose::{render_wrapped_row, wrap_into, ComposedView},
        layers::Screen,
        mouse_spline::PinotMouseTimeline,
        player::PinotPlayer,
        BEAT_NS,
    },
    state::State,
    style::{Color, Style},
};
use std::{path::PathBuf, sync::atomic::AtomicBool};
pub struct Native {
    pub(crate) player: PinotPlayer,
    pub(crate) origin: u64,
    pub(super) selected_end: Option<u64>,
    pub(super) window: super::window::Window,
    pub(crate) size: u64,
    pub(super) chunks: Option<chunks::linked::ChunkList>,
    pub(crate) at: u64,
    pub(super) root: PathBuf,
    pub(super) path: PathBuf,
    pub(super) link: Option<Calls>,
    pub(super) tail: Option<Box<chunks::tail::Tail>>,
    pub(super) picture: Option<ComposedView>,
    pub(super) position: Option<(u64, bool)>,
    scrolled: Screen,
    index_key: index::Position,
    pub(crate) offsets: Vec<usize>,
    pub(super) limit: usize,
    pub(super) dims: Option<(u32, u32)>,
    pub(super) mouse: PinotMouseTimeline,
}

fn color(v: u32) -> Color {
    match decode_color(v) {
        DecodedColor::Default => Color::default(),
        DecodedColor::Indexed(i) => Color::indexed(i),
        DecodedColor::Rgb(r, g, b) => Color::rgb(r, g, b),
    }
}
fn flags(v: u32) -> u32 {
    (v & 7) | ((v >> 1) & 120)
}
fn underline(v: u32) -> u8 {
    ((v >> 8 & 7) as u8).max(u8::from(v & attr::UNDERLINE != 0))
}
fn glyph(out: &mut Cell, c: [u32; 6], s: &str) {
    let a = c[3];
    out.style = Style {
        flags: flags(a),
        underline: underline(a),
        fg: color(c[1]),
        bg: color(c[2]),
        underline_color: color(c[4]),
        hyperlink_id: c[5],
    };
    // State interns distinct cells. Reuse this temporary grapheme buffer
    // across the page instead of allocating a fresh Vec per printed glyph.
    out.text.clear();
    (out.role, out.width, out.meaningful) = if a & attr::WIDE_TRAIL != 0 {
        (ROLE_CONTINUATION, 0, true)
    } else if s.is_empty() {
        (ROLE_EMPTY, 1, false)
    } else {
        if s.len() > out.text.capacity() {
            out.text.reserve(s.len());
            metrics::allocated(out.text.capacity());
        }
        out.text.extend_from_slice(s.as_bytes());
        (ROLE_LEADING, if a & attr::WIDE_LEAD != 0 { 2 } else { 1 }, true)
    };
}
impl Native {
    /// Full read retained as a reference measurement for window tests.
    #[cfg(test)]
    pub(super) fn open(path: &Path) -> Result<Self> {
        let list = chunks::linked::ChunkList::open(path).map_err(|_| Error::Io)?;
        let (archive, origin, _) = chunks::linked::receive(
            |at, b| list.read(at, b).map_err(|_| Error::Io), list.size, Some(path),
        )?;
        Self::from_archive(archive, list.data_bytes(), origin)
    }
    pub(super) fn linked(calls: Calls, size: u64) -> Result<Self> {
        Self::linked_cancel(calls, size, &AtomicBool::new(false))
    }
    pub(super) fn linked_cancel(calls: Calls, size: u64, cancel: &AtomicBool) -> Result<Self> {
        let list = chunks::linked::ChunkList::remote(calls, size, cancel)?;
        let mut n = Self::decode(&list, list.len(), 1, cancel)?;
        n.link = Some(calls);
        n.size = size;
        n.chunks = Some(list);
        Ok(n)
    }
    pub fn from_archive(archive: crate::pinot::archive::PinotArchive, size: u64, origin: u64) -> Result<Self> {
        let mouse = PinotMouseTimeline::from_archive(&archive);
        Ok(Self {
            player: PinotPlayer::from_archive(archive),
            origin,
            selected_end: None,
            window: Default::default(),
            size,
            chunks: None,
            at: 0,
            root: PathBuf::new(),
            path: PathBuf::new(),
            link: None,tail:None,
            picture: None,
            position: None,
            scrolled: Screen::new(0, 0),
            index_key: index::Position::default(),
            offsets: vec![],
            limit: 0,
            dims: None,
            mouse,
        })
    }
    pub fn end(&self) -> u64 {
        self.origin
            .saturating_add(self.player.archive.total_beats.saturating_mul(BEAT_NS))
            .max(self.window.through)
    }
    pub(super) fn select(&mut self, window: crate::run::RunWindow) -> Result<()> {
        if self.root != self.path && self.origin != window.start_ns {
            let selected = chunks::session(&self.root, Some(window.start_ns)).map_err(|_| Error::NotFound)?;
            let mut next = Self::open_selected(&selected, None, 1, &AtomicBool::new(false))?;
            next.root = self.root.clone();
            next.path = selected;
            *self = next;
        }
        if self.origin != 0 && !window.contains(self.origin) {
            return Err(Error::NotFound);
        }
        self.selected_end = Some(window.end_ns);
        Ok(())
    }
    pub(super) fn refresh(&mut self) -> Result<()> {
        if !self.refresh_incremental()? {
            let mut next = if let Some(calls) = self.link {
                let mut size = 0;
                if unsafe { (calls.size)(calls.ctx, 1, &mut size) } != 0 {
                    return Err(Error::Io);
                }
                Self::linked(calls, size)?
            } else {
                Self::open_selected(&self.path, None, 1, &AtomicBool::new(false))?
            };
            next.root = self.root.clone();
            next.path = self.path.clone();
            next.at = self.at;
            next.selected_end = self.selected_end;
            next.player.speed = self.player.speed;
            next.dims = self.dims;
            if let Some((t, s)) = self.position {
                next.seek(t, s)?;
                next.restore_anchor(self.scroll_anchor())?;
            }
            *self = next;
        }
        Ok(())
    }
    pub(crate) fn neighbors(&self, ns: u64) -> (Option<u64>, Option<u64>) {
        let beat = ns.saturating_sub(self.origin) / BEAT_NS;
        let time = |b: u64| self.origin.saturating_add(b.saturating_mul(BEAT_NS));
        if ns < self.origin {
            return (None, self.player.next_active_beat(0).map(time));
        }
        (
            self.player.prev_active_beat(beat).map(time),
            self.player.next_active_beat(beat + 1).map(time),
        )
    }
    pub fn seek(&mut self, time: u64, spread: bool) -> Result<()> {
        if self.position == Some((time, spread)) {
            return Ok(());
        }
        let anchor = self.scroll_anchor();
        self.ensure_time(time)?;
        let t = time.saturating_sub(self.origin);
        self.position = None;
        self.picture = None;
        self.player.scroll_up = 0;
        self.limit = 0;
        self.player.seek_ns(t, spread)?;
        self.position = Some((time, spread));
        self.picture = Some(self.player.compose_native());
        self.restore_anchor(anchor)
    }
    pub(super) fn reset_for_unwind(&mut self) {
        self.position = None;
        self.offsets.clear();
        self.player.scroll_up = 0;
        self.limit = 0;
    }
    pub(super) fn set_native_picture(&mut self) {
        self.picture = Some(self.player.compose_native());
    }
    pub(super) fn info(&self) -> Result<th_play_screen> {
        let f = self.picture.as_ref().ok_or(Error::NotFound)?;
        Ok(th_play_screen {
            rows: f.screen.rows,
            cols: f.screen.cols,
            cursor_row: f.cursor_row,
            cursor_col: f.cursor_col,
            cursor_flags: f.cursor_flags,
            alternate: self.player.spatial.alt_screen().into(),
        })
    }
    pub(super) fn cell(&self, row: u16, col: u16) -> Result<th_rec_cell> {
        let f = self.picture.as_ref().ok_or(Error::NotFound)?;
        if row >= f.screen.rows || col >= f.screen.cols {
            return Err(Error::InvalidArg);
        }
        let [id, fg, bg, a, ul, link] = f.screen.get_cell(row, col);
        let text = self.player.glyphs.resolve_at(id, self.player.playback_ns);
        let legacy = |v: u32| match decode_color(v) {
            DecodedColor::Rgb(r, g, b) => crate::color_rgb(r, g, b),
            _ => v,
        };
        let attr = flags(a)
            | (u32::from(underline(a)) << 8)
            | if text.is_empty() {
                0
            } else {
                (1 << 11) | if a & attr::WIDE_LEAD != 0 { 2 << 12 } else { 1 << 12 }
            };
        Ok(th_rec_cell {
            text: text.as_ptr(),
            text_len: text.len(),
            fg: legacy(fg),
            bg: legacy(bg),
            attr,
            underline_color: legacy(ul),
            link,
        })
    }
    pub(crate) fn geometry(&self, d: Option<(u32, u32)>) -> Result<(u16, u16)> {
        let s = &self.player.spatial;
        let Some((rows, cols)) = d else {
            return Ok((s.term_rows, s.term_cols));
        };
        crate::state::check_geometry(cols, rows)?;
        if s.alt_screen() {
            return Ok((s.term_rows, s.term_cols));
        }
        let use_req = self.player.scroll_up == 0 && !s.pinned_bottom();
        Ok((rows as u16, if s.h_spatial > 0 && !use_req { s.term_cols } else { cols as u16 }))
    }
    pub(super) fn trailing_row(&self) -> usize {
        let p = &self.player;
        usize::from(p.spatial.h_spatial == 0 && p.spatial.cursor.after_line(
            p.logical_head.checked_sub(1).and_then(|id| p.get_line(id as usize)), p.logical_tail_bytes))
    }
    pub(crate) fn index(&mut self, h: u16, w: u16) -> Result<usize> {
        let p = &self.player;
        if p.spatial.alt_screen() {
            self.limit = 0;
            return Ok(0);
        }
        self.index_viewport(h, w)?;
        let p = &self.player;
        let trailing = self.trailing_row();
        let total = self.offsets.last().copied().unwrap_or(0).saturating_add(trailing);
        let pinned = p.spatial.pinned_bottom();
        let col_total = if pinned { total } else { total + usize::from(p.spatial.h_spatial) };
        let avail = if pinned { usize::from(h.saturating_sub(p.spatial.h_spatial)) } else { usize::from(h) };
        self.limit = col_total.saturating_sub(avail);
        Ok(self.limit)
    }
    pub(super) fn count(&mut self, d: Option<(u32, u32)>) -> Result<u64> {
        self.seek(if self.at == 0 { self.end() } else { self.at }, false)?;
        let (h, w) = self.geometry(d)?;
        Ok(self.index(h, w)? as u64)
    }
    pub(super) fn scroll(&mut self, s: &mut State, up: u64, h: u32, w: u32) -> Result<()> {
        let d = Some((h, w));
        let limit = if self.chunks.is_some() {
            self.older_to_row(up, d, &AtomicBool::new(false))?
        } else {
            self.count(d)?
        };
        self.player.scroll_up = up.min(limit) as usize;
        self.fill(s, d)
    }
    /// Row metadata records how a row ends. A cached page also needs to
    /// know whether its first row continues a line from the previous page.
    pub(super) fn first_wrapped(&self) -> bool {
        if self.player.spatial.alt_screen() || (self.player.spatial.pinned_bottom()
            && self.scrolled.rows <= self.player.spatial.h_spatial) {
            return false;
        }
        let start = self.limit.saturating_sub(self.player.scroll_up);
        self.offsets.last().is_some_and(|&total| start < total)
            && self.offsets.binary_search(&start).is_err()
    }
    pub(super) fn bar(&self) -> (usize, usize) {
        (self.limit, self.player.scroll_up)
    }
    pub(super) fn wheel(&mut self, delta: i32) -> Result<bool> {
        let (h, w) = self.geometry(self.dims)?;
        let old = self.player.scroll_up;
        let target = old.saturating_add_signed(delta as isize);
        let mut limit = self.index(h, w)?;
        if let Some((time, spread)) = self.position {
            limit = self.extend_to_row(time, spread, target, limit, (h, w))?;
        }
        self.player.scroll_up = target.min(limit);
        Ok(old != self.player.scroll_up)
    }
    pub fn fill(&mut self, s: &mut State, d: Option<(u32, u32)>) -> Result<()> {
        let (h, w) = self.geometry(d)?;
        self.dims = d;
        let limit = self.index(h, w)?;
        let up = self.player.scroll_up.min(limit);
        self.player.scroll_up = up;
        // Locate the first visible logical slice by prefix sum. Never walk back
        // from the tail through the skipped rows on a wheel movement.
        let mut wraps = Vec::new();
        let proj;
        let (screen, cr, cc, flags, wrapped) = if up > 0 {
            let skip = up;
            let trailing = self.trailing_row();
            let p = &mut self.player;
            // The page is completely determined by the row index and spatial
            // band. Avoid composing the live tail only to overwrite every cell.
            let native = self.picture.as_ref().ok_or(Error::NotFound)?;
            let page = &mut self.scrolled;
            if page.rows == h && page.cols == w {
                page.clear();
            } else {
                *page = Screen::new(h, w);
                metrics::allocated(page.allocated_bytes());
            }
            let total = self.offsets.last().copied().unwrap_or(0) + trailing;
            let (start, text_end, sp_src_top) = if p.spatial.pinned_bottom() {
                let h_log = h.saturating_sub(p.spatial.h_spatial);
                let s = total.saturating_sub(usize::from(h_log) + skip);
                (s, h_log, p.spatial.h_spatial.saturating_sub(h))
            } else {
                let col_total = total + usize::from(p.spatial.h_spatial);
                let v_end = col_total.saturating_sub(skip);
                let v_start = if col_total <= usize::from(h) { 0 } else { v_end.saturating_sub(usize::from(h)) };
                let log_end = v_end.min(total);
                let log_start = v_start.min(total);
                (log_start, log_end.saturating_sub(log_start) as u16, v_start.saturating_sub(total) as u16)
            };
            let mut id = self.offsets.partition_point(|&v| v <= start).saturating_sub(1);
            let mut y = 0;
            let base = if p.active_thalt == 0 { &p.archive.logical } else {
                p.archive.alts.get((p.active_thalt - 1) as usize).ok_or(Error::Corrupt)?
            };
            let mut rows = Vec::new();
            while id + 1 < self.offsets.len() && y < text_end {
                let line = p.line_overlay.get(&id).or_else(|| base.lines.get(id)).ok_or(Error::Corrupt)?;
                if !line.truncated {
                    wrap_into(
                        &mut rows,
                        id as u64,
                        line,
                        w,
                        (id + 1 == p.logical_head as usize).then_some(p.logical_tail_bytes as usize),
                    );
                    for (j, r) in rows.iter().enumerate().skip(start.saturating_sub(self.offsets[id])) {
                        if y == text_end {
                            break;
                        }
                        render_wrapped_row(page, y, r, &mut p.glyphs);
                        page.wraps[y as usize] = j + 1 < rows.len();
                        y += 1;
                    }
                }
                id += 1;
            }
            let mut sy = sp_src_top;
            while y < h && sy < p.spatial.h_spatial {
                for x in 0..w {
                    if x < p.spatial.grid.cols {
                        page.set_cell(y, x, p.spatial.grid.get_cell(sy, x));
                    }
                }
                y += 1;
                sy += 1;
            }
            (&*page, native.cursor_row.min(h - 1), native.cursor_col.min(w - 1), 0, &page.wraps)
        } else {
            let native = self.picture.as_ref().ok_or(Error::NotFound)?;
            let f = if native.screen.rows == h && native.screen.cols == w {
                native
            } else {
                proj = if d.is_some() && !self.player.spatial.alt_screen() && !self.player.spatial.pinned_bottom() && self.player.spatial.h_spatial > 0 && w < self.player.spatial.grid.cols {
                    wraps.resize(h as usize, false);
                    super::native_wrap::compose_wrapped(&mut self.player, w, h, &mut wraps)
                } else {
                    self.player.compose(w, h)
                };
                &proj
            };
            (&f.screen, f.cursor_row, f.cursor_col, f.cursor_flags, &wraps)
        };
        let b = u8::from(self.player.spatial.alt_screen());
        if s.dims() != (w.into(), h.into()) {
            s.resize(w.into(), h.into())?;
        }
        s.set_active_buffer(b)?;
        let mut data = Cell::empty();
        let mut copied = 0;
        for row in 0..h {
            for col in 0..w {
                let c = screen.get_cell(row, col);
                glyph(&mut data, c, self.player.glyphs.resolve_at(c[0], self.player.playback_ns));
                copied += data.text.len();
                s.set_cell(b, row.into(), col.into(), &data)?;
            }
            s.set_row_meta(
                b,
                row.into(),
                &RowMeta {
                    used_columns: w.into(),
                    ending: if wrapped.get(row as usize).copied().unwrap_or(false) {
                        ROW_SOFT_WRAP
                    } else {
                        ROW_SPATIAL
                    },
                    ..Default::default()
                },
            )?;
        }
        metrics::copied(copied);
        s.set_cursor(
            b,
            &Cursor {
                row: cr.into(),
                column: cc.into(),
                visible: flags & 1 != 0,
                blink: flags & 2 != 0,
                shape: flags >> 2 & 3,
                wrap_pending: flags & 64 != 0,
            },
        )
    }
}
