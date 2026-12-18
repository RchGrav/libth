//! Native Rust terminal player engine for Format 5/6 recordings (`THK5` / `THK6`).
//!
//! Drives forward and reverse playback, shuttle speeds (`-64x .. +64x`), single-beat
//! stepping, per-region spatial mouse-wheel scrollback (`Regions`), and optional
//! embedded interactive log filtering (`th::search`, gated by Cargo feature
//! `log-filter` and runtime `BundleOptions::filter_enabled`).

mod ansi;
mod filter;
mod lines;

use lines::{Archive, Frame, Lines};
use crate::io::{FileStorage, MemStorage};

use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::bundle::{BundleOptions, BundlePayload};
use super::file::Recording;
use super::viewport::Viewport;
use crate::state::State;
use crate::{Error, Result, BEAT_NS};

pub use ansi::StateAnsiRenderer;

/// Input keys accepted by `NativePlayer::handle_key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerKey {
    Char(char),
    Ctrl(char),
    Enter,
    Backspace,
    Insert,
    Delete,
    Escape,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

/// Action requested by `NativePlayer` after handling an input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerAction {
    None,
    Redraw,
    Quit,
}

/// Configuration when opening a `NativePlayer`.
#[derive(Clone, Debug)]
pub struct PlayerConfig {
    pub title: String,
    pub initial_speed: f64,
    pub loop_playback: bool,
    pub autoplay: bool,
    pub show_hud: bool,
    pub filter_enabled: bool,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            title: String::new(),
            initial_speed: 1.0,
            loop_playback: false,
            autoplay: true,
            show_hud: true,
            filter_enabled: true,
        }
    }
}

impl From<&BundleOptions> for PlayerConfig {
    fn from(b: &BundleOptions) -> Self {
        Self {
            title: b.title.clone(),
            initial_speed: b.initial_speed,
            loop_playback: b.loop_playback,
            autoplay: true,
            show_hud: true,
            filter_enabled: b.filter_enabled,
        }
    }
}

#[cfg_attr(not(feature = "log-filter"), allow(dead_code))]
pub(super) enum BackingSource {
    Files { th5: PathBuf, thst: Option<PathBuf> },
    Memory { th5: Arc<Vec<u8>> },
}

/// Stateful native Rust Format 5/6 player engine.
pub struct NativePlayer {
    viewport: Viewport,
    lines: Option<Box<dyn Archive>>,
    line_size: (u32, u32),
    state: State,
    backing: BackingSource,
    origin_ns: u64,
    end_ns: u64,
    pos_ns: u64,
    speed: f64,
    playing: bool,
    loop_playback: bool,
    show_hud: bool,
    filter_allowed: bool,
    exact_frame_locked: bool,
    title: String,
    filter: filter::FilterController,
}

impl NativePlayer {
    /// Opens a recording from disk (`.th5`, plus optional `.thst` logical archive).
    pub fn open_files(th5: &Path, thst: Option<&Path>, cfg: PlayerConfig) -> Result<Self> {
        let rec = Recording::open(th5)?;
        let inferred_thst = match thst {
            Some(p) if p.exists() => Some(p.to_path_buf()),
            _ => {
                let cand = th5.with_extension("thst");
                cand.exists().then_some(cand)
            }
        };
        let lines = inferred_thst.as_ref().map(|path| {
            let file = std::fs::File::open(path).map_err(|_| Error::Io)?;
            Lines::open(FileStorage::new(file))
        }).transpose()?;
        let backing = BackingSource::Files {
            th5: th5.to_path_buf(),
            thst: inferred_thst,
        };
        Self::new_inner(rec, backing, lines, cfg)
    }

    /// Opens a recording directly from an appended standalone executable `BundlePayload`.
    pub fn from_bundle(bundle: BundlePayload, override_cfg: Option<PlayerConfig>) -> Result<Self> {
        let cfg = override_cfg.unwrap_or_else(|| PlayerConfig::from(&bundle.options));
        let rec = Recording::from_bytes(bundle.th5.clone())?;
        let lines = bundle.thst.map(|bytes| Lines::open(MemStorage { bytes })).transpose()?;
        let backing = BackingSource::Memory {
            th5: Arc::new(bundle.th5),
        };
        Self::new_inner(rec, backing, lines, cfg)
    }

    fn new_inner(mut rec: Recording, backing: BackingSource, lines: Option<Box<dyn Archive>>, cfg: PlayerConfig) -> Result<Self> {
        let origin_ns = rec.origin_ns();
        let end_ns = rec.end_ns()?.max(origin_ns).max(lines.as_ref().map_or(0, |l| l.end()));
        let speed = if cfg.initial_speed.is_finite() && cfg.initial_speed != 0.0 {
            cfg.initial_speed.clamp(-64.0, 64.0)
        } else {
            1.0
        };
        let pos_ns = if speed < 0.0 { end_ns } else { origin_ns };
        let viewport = Viewport::new(rec);
        let state = State::new(80, 24)?;
        let filter_allowed = cfg.filter_enabled && filter::COMPILED_IN;
        let mut player = Self {
            viewport,
            lines,
            line_size: state.dims(),
            state,
            backing,
            origin_ns,
            end_ns,
            pos_ns,
            speed,
            playing: cfg.autoplay && end_ns > origin_ns,
            loop_playback: cfg.loop_playback,
            show_hud: cfg.show_hud,
            filter_allowed,
            exact_frame_locked: false,
            title: cfg.title,
            filter: filter::FilterController::new(),
        };
        player.refresh_state()?;
        Ok(player)
    }

    pub fn origin_ns(&self) -> u64 { self.origin_ns }
    pub fn end_ns(&self) -> u64 { self.end_ns }
    pub fn position_ns(&self) -> u64 { self.pos_ns }
    pub fn duration_sec(&self) -> f64 { (self.end_ns - self.origin_ns) as f64 / 1e9 }
    pub fn elapsed_sec(&self) -> f64 { (self.pos_ns.saturating_sub(self.origin_ns)) as f64 / 1e9 }
    pub fn speed(&self) -> f64 { self.speed }
    pub fn is_playing(&self) -> bool { self.playing }
    pub fn is_filter_available(&self) -> bool { self.filter_allowed }
    pub fn is_filter_open(&self) -> bool { self.filter.is_open() }
    pub fn state(&self) -> &State { &self.state }

    /// Optional pollable file descriptor signaled whenever the background log filter
    /// worker publishes a new page of matches.
    pub fn filter_fd(&self) -> Option<RawFd> {
        self.filter.fd()
    }

    /// Pulls any newly published page from the background log filter worker.
    pub fn poll_filter(&mut self) -> bool {
        self.filter.poll()
    }

    /// Seeks to `time_ns` (clamped within `[origin_ns, end_ns]`) and updates `State`.
    pub fn seek_ns(&mut self, time_ns: u64) -> Result<()> {
        self.exact_frame_locked = false;
        self.pos_ns = time_ns.clamp(self.origin_ns, self.end_ns);
        self.refresh_state()
    }

    /// Advances playback by `dt_ns` wall-clock nanoseconds when `is_playing()` is true.
    /// Returns `Ok(true)` if the playback clock moved or stopped.
    pub fn tick(&mut self, dt_ns: u64) -> Result<bool> {
        if !self.playing || self.end_ns <= self.origin_ns {
            return Ok(false);
        }
        self.exact_frame_locked = false;
        let delta = (dt_ns as f64) * self.speed.abs();
        let step = (delta as u64).max(1);
        if self.speed > 0.0 {
            let next = self.pos_ns.saturating_add(step);
            if next >= self.end_ns {
                if self.loop_playback {
                    self.pos_ns = self.origin_ns;
                } else {
                    self.pos_ns = self.end_ns;
                    self.playing = false;
                }
            } else {
                self.pos_ns = next;
            }
        } else {
            let next = self.pos_ns.saturating_sub(step);
            if next <= self.origin_ns {
                if self.loop_playback {
                    self.pos_ns = self.end_ns;
                } else {
                    self.pos_ns = self.origin_ns;
                    self.playing = false;
                }
            } else {
                self.pos_ns = next;
            }
        }
        self.refresh_state()?;
        Ok(true)
    }

    fn refresh_state(&mut self) -> Result<()> {
        if self.exact_frame_locked {
            return Ok(());
        }
        let spread = self.pos_ns < self.end_ns;
        let frame = match &mut self.lines {
            Some(lines) => lines.frame(self.pos_ns, spread, self.line_size)?,
            None => Frame::Unmapped,
        };
        let v = &mut self.viewport;
        let seek = match frame {
            Frame::Lines(state) => {
                v.filled = None;
                self.state = state;
                return Ok(());
            }
            Frame::Screen(at) => v.playhead.seek_beat(&mut v.recording, at, spread),
            Frame::Unmapped => v.playhead.seek(&mut v.recording, self.pos_ns, spread),
        };
        match seek {
            Ok(_) => self.viewport.fill(&mut self.state, Some(1)),
            Err(Error::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Scrolls the logical lines or the spatial region containing `(row, col)`.
    pub fn handle_wheel(&mut self, row: u16, col: u16, rows_up: i32) -> Result<bool> {
        if self.filter.is_open() {
            return Ok(self.filter.handle_wheel(rows_up));
        }
        let changed = if let Some(changed) = self.lines.as_mut().and_then(|l| l.wheel(rows_up)) {
            changed
        } else {
            self.viewport.regions.wheel(
                &mut self.viewport.recording, &self.viewport.playhead, row, col, rows_up,
            )?
        };
        if changed {
            self.exact_frame_locked = false;
            self.refresh_state()?;
        }
        Ok(changed)
    }

    /// Opens the interactive log filter scoped to the region at `(row, col)` (or whole
    /// recording when `region` is `None`), if the log filter is compiled in and enabled.
    pub fn open_filter(&mut self, region: Option<(u16, u16)>) -> Result<bool> {
        if !self.filter_allowed {
            return Ok(false);
        }
        self.playing = false;
        let (cols, rows) = self.state.dims();
        let height = (rows as usize).saturating_sub(3).max(4);
        self.filter.open(
            &self.backing,
            self.origin_ns,
            self.end_ns,
            self.pos_ns,
            region,
            height,
            cols as usize,
        )
    }

    /// Processes one keyboard command, returning whether to redraw or quit.
    pub fn handle_key(&mut self, key: PlayerKey) -> Result<PlayerAction> {
        if self.filter.is_open() {
            if let Some(outcome) = self.filter.handle_key(key)? {
                match outcome {
                    filter::FilterOutcome::Redraw => return Ok(PlayerAction::Redraw),
                    filter::FilterOutcome::Closed => {
                        self.refresh_state()?;
                        return Ok(PlayerAction::Redraw);
                    }
                    filter::FilterOutcome::Jump(hit) => {
                        self.playing = false;
                        self.pos_ns = hit.at.clamp(self.origin_ns, self.end_ns);
                        if hit.logical {
                            let lines = self.lines.as_mut().ok_or(Error::NotFound)?;
                            let (at, state) = lines.jump(hit, self.line_size)?;
                            self.pos_ns = at.clamp(self.origin_ns, self.end_ns);
                            self.viewport.filled = None;
                            self.state = state;
                        } else {
                            crate::search::landing::spatial_frame(hit, &mut self.viewport, &mut self.state)?;
                        }
                        self.exact_frame_locked = true;
                        return Ok(PlayerAction::Redraw);
                    }
                }
            }
        }

        match key {
            PlayerKey::Char('q') | PlayerKey::Char('Q') | PlayerKey::Escape | PlayerKey::Ctrl('c') => {
                return Ok(PlayerAction::Quit);
            }
            PlayerKey::Char(' ') => {
                if self.playing {
                    self.playing = false;
                } else if self.end_ns > self.origin_ns {
                    if self.speed > 0.0 && self.pos_ns >= self.end_ns {
                        self.pos_ns = self.origin_ns;
                    } else if self.speed < 0.0 && self.pos_ns <= self.origin_ns {
                        self.pos_ns = self.end_ns;
                    }
                    self.exact_frame_locked = false;
                    self.playing = true;
                }
            }
            PlayerKey::Right | PlayerKey::Char('.') => {
                self.playing = false;
                self.seek_ns(self.pos_ns.saturating_add(BEAT_NS))?;
            }
            PlayerKey::Left | PlayerKey::Char(',') => {
                self.playing = false;
                self.seek_ns(self.pos_ns.saturating_sub(BEAT_NS))?;
            }
            PlayerKey::Char(']') | PlayerKey::Char('+') | PlayerKey::Char('=') => {
                let sign = self.speed.signum();
                self.speed = sign * (self.speed.abs() * 2.0).min(64.0);
            }
            PlayerKey::Char('[') | PlayerKey::Char('-') => {
                let sign = self.speed.signum();
                self.speed = sign * (self.speed.abs() * 0.5).max(0.001);
            }
            PlayerKey::Char('r') | PlayerKey::Char('R') => {
                self.speed = -self.speed;
            }
            PlayerKey::Char('0') | PlayerKey::Home => {
                self.playing = false;
                self.seek_ns(self.origin_ns)?;
            }
            PlayerKey::Char('G') | PlayerKey::End => {
                self.playing = false;
                self.seek_ns(self.end_ns)?;
            }
            PlayerKey::Char('l') | PlayerKey::Char('L') => {
                self.loop_playback = !self.loop_playback;
            }
            PlayerKey::Char('h') | PlayerKey::Char('?') => {
                self.show_hud = !self.show_hud;
            }
            PlayerKey::Up | PlayerKey::PageUp => {
                let step = if key == PlayerKey::PageUp { 10 } else { 3 };
                let (cols, rows) = self.state.dims();
                let _ = self.handle_wheel((rows / 2) as u16, (cols / 2) as u16, step)?;
            }
            PlayerKey::Down | PlayerKey::PageDown => {
                let step = if key == PlayerKey::PageDown { -10 } else { -3 };
                let (cols, rows) = self.state.dims();
                let _ = self.handle_wheel((rows / 2) as u16, (cols / 2) as u16, step)?;
            }
            PlayerKey::Char('f') | PlayerKey::Char('/') if self.filter_allowed => {
                let _ = self.open_filter(None)?;
            }
            _ => return Ok(PlayerAction::None),
        }
        self.refresh_state()?;
        Ok(PlayerAction::Redraw)
    }

    /// Renders the current viewport (+ optional log filter overlay + optional HUD bar)
    /// into minimal ANSI escape sequences for a terminal of `(term_rows, term_cols)`.
    pub fn render_ansi(
        &mut self,
        term_rows: u16,
        term_cols: u16,
        renderer: &mut StateAnsiRenderer,
    ) -> Result<Vec<u8>> {
        let rows = term_rows.saturating_sub(u16::from(self.show_hud)).max(1);
        self.line_size = (u32::from(term_cols.max(1)), u32::from(rows));
        self.refresh_state()?;
        let mut composed = self.state.clone();
        if self.filter.is_open() {
            self.filter.paint_overlay(&mut composed)?;
        }
        let hud = self.show_hud.then(|| self.format_hud(term_cols as usize));
        renderer.render(&composed, term_rows, term_cols, hud.as_deref())
    }

    /// Extracts plain-text lines of the current screen (useful for `--dump` and tests).
    pub fn plain_lines(&self) -> Vec<String> {
        ansi::extract_plain_lines(&self.state)
    }

    fn format_hud(&self, width: usize) -> String {
        let icon = if self.playing { "PLAY" } else { "PAUS" };
        let loop_tag = if self.loop_playback { " LOOP" } else { "" };
        let filt_tag = if self.filter_allowed { "  f:filter" } else { "" };
        let title_part = if self.title.is_empty() {
            String::new()
        } else {
            format!(" | {}", self.title)
        };
        let mut s = format!(
            " [{icon}] {:05.2}/{:05.2}s {:+.3}x{loop_tag}  Space:play ,/.:step [/]:spd r:rev{filt_tag} q:quit{title_part}",
            self.elapsed_sec(),
            self.duration_sec(),
            self.speed,
        );
        if s.chars().count() > width {
            s = s.chars().take(width).collect();
        }
        s
    }
}
