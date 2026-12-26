//! Native presentation of the shared Pinot player. The row directory belongs
//! to a single (position, width), never to the persistent recording.
use super::*;
use crate::{
    cell::{Cell, Cursor, RowMeta, ROW_SOFT_WRAP, ROW_SPATIAL},
    pinot::{
        chunks,
        clock::PlaybackClock,
        color::{attr, decode_color, DecodedColor},
        compose::{render_wrapped_row, wrap_line, ComposedView},
        mouse_spline::{project_y, PinotMouseTimeline},
        player::PinotPlayer,
        Speed, Tick, BEAT_NS,
    },
    state::State,
    style::{Color, Style},
};
use std::path::PathBuf;
pub struct Native {
    pub(crate) player: PinotPlayer,
    pub(crate) origin: u64,
    selected_end: Option<u64>,
    pub(crate) size: u64,
    generation: u64,
    pub(crate) at: u64,
    root: PathBuf,
    path: PathBuf,
    link: Option<Calls>,
    tail: Option<Box<chunks::tail::Tail>>,
    picture: Option<ComposedView>,
    position: Option<(u64, bool)>,
    index_key: (u16, u32, u64, u32),
    pub(crate) offsets: Vec<usize>,
    limit: usize,
    dims: Option<(u32, u32)>,
    mouse: PinotMouseTimeline,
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
fn glyph(c: [u32; 6], s: &str) -> Cell {
    let a = c[3];
    let style = Style {
        flags: flags(a),
        underline: underline(a),
        fg: color(c[1]),
        bg: color(c[2]),
        underline_color: color(c[4]),
        hyperlink_id: c[5],
    };
    if a & attr::WIDE_TRAIL != 0 { return Cell::continuation(style); }
    if s.is_empty() { return Cell { style, ..Cell::empty() }; }
    Cell::glyph(s, if a & attr::WIDE_LEAD != 0 { 2 } else { 1 }, style)
}
impl Native {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let root = path.to_owned();
        let path = chunks::session(path, None).map_err(|_| Error::Io)?;
        let mut n=if path.is_dir(){
            let list=chunks::linked::ChunkList::open(&path).map_err(|_|Error::Io)?;
            let (a,origin,t)=chunks::linked::receive(|at,b|list.read(at,b).map_err(|_|Error::Io),list.size,Some(&path))?;
            let mut n=Self::from_archive(a,list.data_bytes(),origin)?;
            n.generation=list.generation;
            n.tail=Some(Box::new(t));n
        }else{
            let (archive, size, origin) = chunks::open_timed(&path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::Unsupported { Error::Unsupported } else { Error::Corrupt }
            })?;
            Self::from_archive(archive,size,origin)?
        };
        n.root = root;
        n.path = path;
        Ok(n)
    }
    pub(super) fn linked(calls: Calls, size: u64) -> Result<Self> {
        let (archive, origin,t) = chunks::linked::receive(chunks::linked::reader(calls), size,None)?;
        let mut n = Self::from_archive(archive, size, origin)?;
        n.link = Some(calls);n.tail=Some(Box::new(t));
        Ok(n)
    }
    pub fn from_archive(archive: crate::pinot::archive::PinotArchive, size: u64, origin: u64) -> Result<Self> {
        let mouse = PinotMouseTimeline::from_archive(&archive);
        Ok(Self {
            player: PinotPlayer::from_archive(archive),
            origin,
            selected_end: None,
            size,
            generation: 0,
            at: 0,
            root: PathBuf::new(),
            path: PathBuf::new(),
            link: None,tail:None,
            picture: None,
            position: None,
            index_key: (0, 0, 0, 0),
            offsets: vec![],
            limit: 0,
            dims: None,
            mouse,
        })
    }
    pub fn end(&self) -> u64 {
        self.origin
            .saturating_add(self.player.archive.total_beats.saturating_mul(BEAT_NS))
    }
    pub(super) fn select(&mut self, window: crate::run::RunWindow) -> Result<()> {
        if self.root != self.path && self.origin != window.start_ns {
            let selected = chunks::session(&self.root, Some(window.start_ns)).map_err(|_| Error::NotFound)?;
            let mut next = Self::open(&selected)?;
            next.root = self.root.clone();
            *self = next;
        }
        if self.origin != 0 && !window.contains(self.origin) {
            return Err(Error::NotFound);
        }
        self.selected_end = Some(window.end_ns);
        Ok(())
    }
    pub(super) fn refresh(&mut self) -> Result<()> {
        let list=if self.link.is_none() && self.path.is_dir(){Some(chunks::linked::ChunkList::open(&self.path).map_err(|_|Error::Io)?)}else{None};
        let generation = list.as_ref().map_or(0, |l| l.generation);
        let size=if let Some(calls)=self.link{
            let mut n=0; if unsafe{(calls.size)(calls.ctx,1,&mut n)}!=0{return Err(Error::Io)} n
        }else if let Some(files)=&list{files.data_bytes()}else{self.path.metadata().map_err(|_|Error::Io)?.len()};
        if size>self.size {
            if let Some(t)=self.tail.as_mut(){
                let first=self.player.archive.total_beats;
                let prev_undo=self.player.archive.undo.byte_len();
                let end=list.as_ref().map_or(size,|l|l.size);
                let result=if let Some(c)=self.link{t.refresh(&mut self.player,end,chunks::linked::reader(c))}
                    else if let Some(files)=list{t.refresh(&mut self.player,end,|at,b|files.read(at,b).map_err(|_|Error::Io))}
                    else{Err(Error::Corrupt)};
                if result.is_ok() {
                    self.size = size;
                    self.generation = generation;
                    let undo_grew = self.player.archive.undo.byte_len() != prev_undo;
                    self.mouse.extend_from_archive(&self.player.archive, first);
                    // Preserve cached picture/layout when pinned to a historical
                    // position whose beat didn't change on append-only tail growth.
                    // Re-seek if undo grew (patch/splice/truncate/reflow) so the
                    // pinned historical overlay unwinds cleanly.
                    if let Some((time, spread)) = self.position {
                        if undo_grew || time >= self.origin.saturating_add(first.saturating_mul(BEAT_NS)) {
                            self.position = None;
                            self.seek(time, spread)?;
                        }
                    }
                    return Ok(());
                }
                self.tail=None;
            }
        }
        if self.size != size || self.generation != generation {
            let mut next = if let Some(calls) = self.link {
                Self::linked(calls, size)?
            } else {
                Self::open(&self.path)?
            };
            next.root = self.root.clone();
            next.at = self.at;
            next.player.speed = self.player.speed;
            (next.dims, next.index_key, next.limit, next.player.scroll_up) = (self.dims, self.index_key, self.limit, self.player.scroll_up);
            if let Some((t, s)) = self.position {
                next.seek(t, s)?;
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
        let t = time.saturating_sub(self.origin);
        if self.position == Some((time, spread)) {
            return Ok(());
        }
        let prev_up = self.player.scroll_up;
        let prev_top = (prev_up > 0).then(|| self.limit.saturating_sub(prev_up));
        let prev_w = self.index_key.0;
        self.position = None;
        self.picture = None;
        self.offsets.clear();
        self.player.scroll_up = 0;
        self.limit = 0;
        if spread {
            let mut clock = PlaybackClock::new(Tick(0), 0);
            clock.set_rate(0, Speed::from_shift(0), false);
            self.player.step_at(&clock, t)?;
        } else {
            self.player.seek_beat(t / BEAT_NS)?;
        }
        self.position = Some((time, spread));
        self.picture = Some(self.player.compose_native());
        if prev_up > 0 {
            let (h, w) = self.geometry(self.dims)?;
            let new_limit = self.index(h, w)?;
            self.player.scroll_up = if w == prev_w {
                prev_top.map_or(0, |top| new_limit.saturating_sub(top))
            } else {
                prev_up.min(new_limit)
            };
        }
        Ok(())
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
        let text = self.player.glyphs.resolve(id);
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
    fn trailing_row(&self) -> usize {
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
        let key = (w, p.active_thalt, p.logical_head, p.logical_tail_bytes);
        if self.index_key != key || self.offsets.is_empty() {
            self.index_key = key;
            self.offsets.clear();
            self.offsets.push(0);
            let head = p.logical_head as usize;
            let mut n = 0;
            for id in 0..head {
                let line = p.get_line(id).ok_or(Error::Corrupt)?;
                if !line.truncated {
                    let cap = (id + 1 == head).then_some(p.logical_tail_bytes as usize);
                    n += if cap.unwrap_or(line.text.len()) <= w as usize {
                        1
                    } else {
                        wrap_line(id as u64, line, w, cap).len()
                    };
                }
                self.offsets.push(n);
            }
        }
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
        self.player.scroll_up = self.count(d)?.min(up) as usize;
        self.fill(s, d)
    }
    pub(super) fn bar(&self) -> (usize, usize) {
        (self.limit, self.player.scroll_up)
    }
    pub(super) fn wheel(&mut self, delta: i32) -> Result<bool> {
        let (h, w) = self.geometry(self.dims)?;
        let old = self.player.scroll_up;
        self.player.scroll_up = old.saturating_add_signed(delta as isize).min(self.index(h, w)?);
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
        let mut wrapped = vec![false; h as usize];
        let mut proj;
        let f = if up > 0 {
            let skip = up;
            let trailing = self.trailing_row();
            let p = &mut self.player;
            p.scroll_up = 0;
            proj = p.compose(w, h);
            p.scroll_up = skip;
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
            while id + 1 < self.offsets.len() && y < text_end {
                let line = p.line_overlay.get(&id).or_else(|| base.lines.get(id)).ok_or(Error::Corrupt)?;
                if !line.truncated {
                    let rows = wrap_line(
                        id as u64,
                        line,
                        w,
                        (id + 1 == p.logical_head as usize).then_some(p.logical_tail_bytes as usize),
                    );
                    for (j, r) in rows.iter().enumerate().skip(start.saturating_sub(self.offsets[id])) {
                        if y == text_end {
                            break;
                        }
                        for x in 0..w {
                            proj.screen.set_cell(y, x, [0; 6]);
                        }
                        render_wrapped_row(&mut proj.screen, y, r, &mut p.glyphs);
                        wrapped[y as usize] = j + 1 < rows.len();
                        y += 1;
                    }
                }
                id += 1;
            }
            let mut sy = sp_src_top;
            while y < h && sy < p.spatial.h_spatial {
                for x in 0..w {
                    if x < p.spatial.grid.cols {
                        proj.screen.set_cell(y, x, p.spatial.grid.get_cell(sy, x));
                    }
                }
                y += 1;
                sy += 1;
            }
            proj.cursor_flags = 0;
            &proj
        } else {
            let native = self.picture.as_ref().ok_or(Error::NotFound)?;
            if native.screen.rows == h && native.screen.cols == w {
                native
            } else {
                proj = if d.is_some() && !self.player.spatial.alt_screen() && !self.player.spatial.pinned_bottom() && self.player.spatial.h_spatial > 0 && w < self.player.spatial.grid.cols {
                    super::native_wrap::compose_wrapped(&mut self.player, w, h, &mut wrapped)
                } else {
                    self.player.compose(w, h)
                };
                &proj
            }
        };
        let b = u8::from(self.player.spatial.alt_screen());
        if s.dims() != (w.into(), h.into()) {
            s.resize(w.into(), h.into())?;
        }
        s.set_active_buffer(b)?;
        for row in 0..h {
            for col in 0..w {
                let c = f.screen.get_cell(row, col);
                let data = glyph(c, self.player.glyphs.resolve(c[0]));
                s.set_cell(b, row.into(), col.into(), &data)?;
            }
            s.set_row_meta(
                b,
                row.into(),
                &RowMeta {
                    used_columns: w.into(),
                    ending: if wrapped[row as usize] {
                        ROW_SOFT_WRAP
                    } else {
                        ROW_SPATIAL
                    },
                    ..Default::default()
                },
            )?;
        }
        s.set_cursor(
            b,
            &Cursor {
                row: f.cursor_row.into(),
                column: f.cursor_col.into(),
                visible: f.cursor_flags & 1 != 0,
                blink: f.cursor_flags & 2 != 0,
                shape: f.cursor_flags >> 2 & 3,
                wrap_pending: f.cursor_flags & 64 != 0,
            },
        )
    }
    pub(super) fn mouse(&self, time: u64) -> th_play_mouse_sample {
        if self.position.is_some() && ((self.player.mouse_mode & 7) == 0 || self.player.scroll_up > 0) {
            return th_play_mouse_sample::default();
        }
        let s = self.mouse.sample(time.saturating_sub(self.origin));
        if !s.valid { return th_play_mouse_sample::default(); }
        let (p, sp) = (&self.player, &self.player.spatial);
        let (view_rows, y_sp, sp_src_top, r_wrapped) = if let Some(f) = &self.picture {
            let h = self.geometry(self.dims).map_or(f.screen.rows, |(r, _)| r);
            if p.scroll_up > 0 {
                let total = self.offsets.last().copied().unwrap_or(f.r_wrapped) + self.trailing_row();
                if sp.pinned_bottom() { (h, h.saturating_sub(sp.h_spatial), sp.h_spatial.saturating_sub(h), total) }
                else {
                    let col_total = total + usize::from(sp.h_spatial);
                    let v_end = col_total.saturating_sub(p.scroll_up.min(self.limit));
                    let v_start = if col_total <= usize::from(h) { 0 } else { v_end.saturating_sub(usize::from(h)) };
                    (h, v_end.min(total).saturating_sub(v_start.min(total)) as u16, v_start.saturating_sub(total) as u16, total)
                }
            } else if h == f.screen.rows {
                (h, f.y_spatial, if sp.alt_screen() { 0 } else { sp.h_spatial.saturating_sub(h) }, f.r_wrapped)
            } else if sp.pinned_bottom() {
                (h, h.saturating_sub(sp.h_spatial), sp.h_spatial.saturating_sub(h), f.r_wrapped)
            } else {
                let v_start = (f.r_wrapped + usize::from(sp.h_spatial)).saturating_sub(usize::from(h));
                (h, f.r_wrapped.saturating_sub(v_start) as u16, v_start.saturating_sub(f.r_wrapped) as u16, f.r_wrapped)
            }
        } else { (sp.term_rows, sp.term_rows.saturating_sub(sp.h_spatial), 0, 0) };
        let py = project_y(s.y, sp.flags, sp.h_spatial, sp.term_rows, view_rows, y_sp, sp_src_top, r_wrapped, p.scroll_up);
        let in_view = py >= 0.0 && (view_rows == 0 || py < f64::from(view_rows));
        th_play_mouse_sample {
            x: s.x, y: py, since_discrete_sec: s.since_discrete_sec, col: s.col,
            row: if py <= 0.0 { 0 } else { py.floor().min(65535.0) as u16 },
            valid: u8::from(in_view), held: s.held, mods: s.mods, last_ctrl: s.last_ctrl,
        }
    }
}
