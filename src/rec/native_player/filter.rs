//! Optional embedded interactive log filter for `NativePlayer` (`th::search::Search`).
//!
//! When compiled with `feature = "log-filter"` (on by default), embeds incremental
//! outward substring search, terminal history filtering, and `Insert`
//! FNV-1a Sørensen–Dice word-profile exclusions (`Ctrl-Z` undo, `Enter` sub-beat jump).
//! When built with `--no-default-features`, compiles to a zero-overhead no-op stub.

use crate::rec::regions::search::Hit;

#[cfg_attr(not(feature = "log-filter"), allow(dead_code))]
pub(super) enum FilterOutcome {
    Redraw,
    Closed,
    Jump(Hit),
}

#[cfg(feature = "log-filter")]
pub(super) const COMPILED_IN: bool = true;
#[cfg(not(feature = "log-filter"))]
pub(super) const COMPILED_IN: bool = false;

#[cfg(feature = "log-filter")]
mod imp {
    use std::fs::File;
    use std::os::fd::{AsFd, AsRawFd, RawFd};
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::super::{BackingSource, PlayerKey};
    use super::FilterOutcome;
    use crate::cell::{Cell, ROLE_LEADING};
    use crate::rec::file::Recording;
    use crate::rec::regions::search::Scope;
    use crate::search::{Action, EditIssue, Search, Source};
    use crate::state::State;
    use crate::style::{Color, Style};
    use crate::{Error, Result};

    struct PlayerSearchSource {
        th6_path: Option<PathBuf>,
        runs_path: Option<PathBuf>,
        th6_mem: Option<Arc<Vec<u8>>>,
    }

    impl Source for PlayerSearchSource {
        fn archive(&self) -> Result<File> {
            match &self.runs_path {
                Some(p) => File::open(p).map_err(|_| Error::NotFound),
                None => Err(Error::NotFound),
            }
        }
        fn screens(&self) -> Result<Recording> {
            if let Some(ref p) = self.th6_path {
                Recording::open(p)
            } else if let Some(ref bytes) = self.th6_mem {
                Recording::from_bytes((**bytes).clone())
            } else {
                Err(Error::NotFound)
            }
        }
    }

    #[derive(Default)]
    pub struct FilterController {
        search: Option<Search>,
        query: String,
        generation: u64,
        height: usize,
        origin_ns: u64,
        end_ns: u64,
        center_ns: u64,
        region: Option<(u16, u16)>,
    }

    impl FilterController {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn is_open(&self) -> bool {
            self.search.is_some()
        }

        pub fn fd(&self) -> Option<RawFd> {
            self.search.as_ref().map(|s| s.as_fd().as_raw_fd())
        }

        pub fn poll(&mut self) -> bool {
            if let Some(ref mut s) = self.search {
                let before = (s.current().info.generation, s.current().info.done, s.current().info.count);
                let now = {
                    let p = s.page();
                    (p.info.generation, p.info.done, p.info.count)
                };
                return now != before;
            }
            false
        }

        #[allow(clippy::too_many_arguments)]
        pub fn open(
            &mut self,
            backing: &BackingSource,
            origin_ns: u64,
            end_ns: u64,
            center_ns: u64,
            region: Option<(u16, u16)>,
            height: usize,
            _cols: usize,
        ) -> Result<bool> {
            let src = match backing {
                BackingSource::Files { th6, runs } => PlayerSearchSource {
                    th6_path: Some(th6.clone()),
                    runs_path: runs.clone(),
                    th6_mem: None,
                },
                BackingSource::Memory { th6 } => PlayerSearchSource {
                    th6_path: None,
                    runs_path: None,
                    th6_mem: Some(Arc::clone(th6)),
                },
            };
            let scope = Scope {
                start: origin_ns,
                end: end_ns,
                center: center_ns,
                row: region.map_or(-1, |(r, _)| i32::from(r)),
                col: region.map_or(-1, |(_, c)| i32::from(c)),
            };
            let s = Search::from_source(src, scope).map_err(|_| Error::Io)?;
            self.generation = 1;
            self.height = height.max(2);
            self.origin_ns = origin_ns;
            self.end_ns = end_ns;
            self.center_ns = center_ns;
            self.region = region;
            self.query.clear();
            s.edit(String::new(), Action::Update, self.height, self.generation)?;
            self.search = Some(s);
            Ok(true)
        }

        pub fn handle_wheel(&mut self, rows_up: i32) -> bool {
            let Some(ref s) = self.search else { return false };
            self.generation += 1;
            let act = Action::Move {
                backwards: rows_up > 0,
                page: false,
            };
            let _ = s.edit(self.query.clone(), act, self.height, self.generation);
            true
        }

        pub fn handle_key(&mut self, key: PlayerKey) -> Result<Option<FilterOutcome>> {
            let Some(ref mut s) = self.search else { return Ok(None) };
            match key {
                PlayerKey::Escape | PlayerKey::Ctrl('c') => {
                    self.search = None;
                    return Ok(Some(FilterOutcome::Closed));
                }
                PlayerKey::Enter => {
                    let page = s.page();
                    // An edit can still be in flight. Never jump using the previous query.
                    if page.info.generation != self.generation {
                        return Ok(Some(FilterOutcome::Redraw));
                    }
                    if let Some((hit, _)) = page.rows.get(page.info.selected) {
                        let target = *hit;
                        self.search = None;
                        return Ok(Some(FilterOutcome::Jump(target)));
                    }
                    return Ok(Some(FilterOutcome::Redraw));
                }
                PlayerKey::Ctrl('f') if self.region.is_some() => {
                    self.region = None;
                    s.source(Scope {
                        start: self.origin_ns,
                        end: self.end_ns,
                        center: self.center_ns,
                        row: -1,
                        col: -1,
                    })?;
                    return Ok(Some(FilterOutcome::Redraw));
                }
                PlayerKey::Insert => {
                    self.generation += 1;
                    s.edit(self.query.clone(), Action::Exclude(None), self.height, self.generation)?;
                }
                PlayerKey::Ctrl('z') | PlayerKey::Delete => {
                    self.generation += 1;
                    s.edit(self.query.clone(), Action::Undo, self.height, self.generation)?;
                }
                PlayerKey::Ctrl('r') => {
                    self.query.clear();
                    self.generation += 1;
                    s.edit(self.query.clone(), Action::Clear, self.height, self.generation)?;
                }
                PlayerKey::Backspace => {
                    let action = if self.query.pop().is_none() { Action::Undo } else { Action::Update };
                    self.generation += 1;
                    s.edit(self.query.clone(), action, self.height, self.generation)?;
                }
                PlayerKey::Up | PlayerKey::Down | PlayerKey::PageUp | PlayerKey::PageDown => {
                    let backwards = matches!(key, PlayerKey::Up | PlayerKey::PageUp);
                    let page = matches!(key, PlayerKey::PageUp | PlayerKey::PageDown);
                    self.generation += 1;
                    s.edit(self.query.clone(), Action::Move { backwards, page }, self.height, self.generation)?;
                }
                PlayerKey::Home => {
                    self.generation += 1;
                    s.edit(self.query.clone(), Action::First, self.height, self.generation)?;
                }
                PlayerKey::End => {
                    self.generation += 1;
                    s.edit(self.query.clone(), Action::Last, self.height, self.generation)?;
                }
                PlayerKey::Char(ch) if !ch.is_control() => {
                    self.query.push(ch);
                    self.generation += 1;
                    s.edit(self.query.clone(), Action::Update, self.height, self.generation)?;
                }
                _ => return Ok(Some(FilterOutcome::Redraw)),
            }
            Ok(Some(FilterOutcome::Redraw))
        }

        pub fn paint_overlay(&mut self, state: &mut State) -> Result<()> {
            let Some(ref mut s) = self.search else { return Ok(()) };
            let page = s.page();
            let (cols, rows) = state.dims();
            if cols == 0 || rows < 2 {
                return Ok(());
            }
            let b = page.info.bounds;
            let (top, left, bottom, right) = if self.region.is_some() && b[0] < rows as u16 && b[2] < rows as u16 && b[3] < cols as u16 {
                (u32::from(b[0]), u32::from(b[1]), u32::from(b[2]), u32::from(b[3]))
            } else {
                (0, 0, rows.saturating_sub(2).max(1), cols - 1)
            };

            let buf = state.active_buffer();
            for (idx, (_, ctext)) in page.rows.iter().enumerate() {
                let y = top + idx as u32;
                if y >= bottom {
                    break;
                }
                let selected = idx == page.info.selected;
                let fg = Color::indexed(if selected { 232 } else { 253 });
                let bg = Color::indexed(if selected { 39 } else { 235 });
                let line = ctext.to_string_lossy();
                write_overlay_row(state, buf, y, (left, right), &line, fg, bg)?;
            }
            let rendered = page.rows.len() as u32;
            for y in (top + rendered)..bottom {
                write_overlay_row(state, buf, y, (left, right), "", Color::indexed(253), Color::indexed(235))?;
            }

            let status = if !page.info.done || page.info.generation != self.generation {
                "Searching..."
            } else if page.info.count == 0 {
                "No matches"
            } else {
                "Ready"
            };
            let issue_txt = match page.issue {
                Some(EditIssue::NoTerms) => " [No words to exclude]",
                Some(EditIssue::ExampleLimit) => " [Limit 8 exclusions; Ctrl-Z undo]",
                Some(EditIssue::NoExamples) => " [Nothing to undo]",
                Some(EditIssue::Missing) => " [Match unavailable]",
                None => "",
            };
            let mode = if self.region.is_some() { "History" } else { "Filter" };
            let bar = format!(
                " {mode}: {}  ({} matches, {} excl) [{status}]{issue_txt}  Ins hide  Del undo  Enter seek  Ctrl-C close",
                self.query, page.info.count, page.info.examples,
            );
            write_overlay_row(state, buf, bottom, (left, right), &bar, Color::indexed(231), Color::indexed(24))?;
            Ok(())
        }
    }

    fn write_overlay_row(
        state: &mut State,
        buf: u8,
        y: u32,
        (left, right): (u32, u32),
        text: &str,
        fg: Color,
        bg: Color,
    ) -> Result<()> {
        let style = Style { fg, bg, ..Style::default() };
        let mut x = left;
        for ch in text.chars() {
            if x > right {
                break;
            }
            let mut u = [0u8; 4];
            let s = ch.encode_utf8(&mut u);
            let cell = Cell {
                role: ROLE_LEADING,
                width: 1,
                meaningful: true,
                style,
                text: s.as_bytes().to_vec(),
            };
            state.set_cell(buf, y, x, &cell)?;
            x += 1;
        }
        let blank = Cell {
            role: ROLE_LEADING,
            width: 1,
            meaningful: true,
            style,
            text: b" ".to_vec(),
        };
        while x <= right {
            state.set_cell(buf, y, x, &blank)?;
            x += 1;
        }
        Ok(())
    }
}

#[cfg(not(feature = "log-filter"))]
mod imp {
    use std::os::fd::RawFd;

    use super::super::{BackingSource, PlayerKey};
    use super::FilterOutcome;
    use crate::state::State;
    use crate::Result;

    pub struct FilterController;

    impl FilterController {
        pub fn new() -> Self { Self }
        pub fn is_open(&self) -> bool { false }
        pub fn fd(&self) -> Option<RawFd> { None }
        pub fn poll(&mut self) -> bool { false }
        #[allow(clippy::too_many_arguments)]
        pub fn open(
            &mut self,
            _backing: &BackingSource,
            _origin_ns: u64,
            _end_ns: u64,
            _center_ns: u64,
            _region: Option<(u16, u16)>,
            _height: usize,
            _cols: usize,
        ) -> Result<bool> {
            Ok(false)
        }
        pub fn handle_wheel(&mut self, _rows_up: i32) -> bool { false }
        pub fn handle_key(&mut self, _key: PlayerKey) -> Result<Option<FilterOutcome>> { Ok(None) }
        pub fn paint_overlay(&mut self, _state: &mut State) -> Result<()> { Ok(()) }
    }
}

pub(super) use imp::FilterController;
