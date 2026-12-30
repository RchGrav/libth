//! Center-out search worker:
//! - Direct local Pinot searches (`Source::pinot_path().is_some()`, `row < 0`) run
//!   the zero-duplicate-text-archive `1`-bit-per-screen-row-per-beat (`16 Hz`)
//!   bitmap engine on two outward spatial XOR workers (Forward + Backward).
//! - Redacted host API (`Source::pinot_path().is_none()`) and cell-region (`row >= 0`)
//!   searches route through `HostRows` (`searchable_text`, `Exclude`, `page.rows`).
use super::candidates::{BitmapStack, KeystrokeLayer, Transition};
use super::host_rows::HostRows;
use super::outward::eval_outward_two_workers;
use super::row_bitmap::fold_query;
use super::*;
use std::{
    io::Write,
    sync::{
        mpsc::{Receiver, TryRecvError},
        Arc,
    },
};

pub(super) struct Worker {
    pub(super) rx: Receiver<Request>,
    pub(super) socket: UnixStream,
    pub(super) shared: Shared,
    pub(super) scope: Scope,
    pub(super) raw_query: String,
    pub(super) stack: BitmapStack,
    pub(super) active_layer: Arc<KeystrokeLayer>,
    pub(super) host_mode: bool,
    pub(super) host_rows: HostRows,
    pub(super) host_visible: Vec<(Hit, usize)>,
    pub(super) scans: u64,
    pub(super) previous: Option<Scope>,
    pub(super) visible: Vec<Hit>,
    pub(super) examples: Vec<Example>,
    pub(super) position: Position,
    pub(super) pending: Option<Action>,
    pub(super) issue: Option<EditIssue>,
    pub(super) height: usize,
    pub(super) info: Info,
    pub(super) steps: usize,
    pub(super) restart: bool,
    pub(super) need_eval: bool,
    pub(super) base_for_eval: Option<Arc<KeystrokeLayer>>,
}

impl Worker {
    pub(super) fn new(
        scope: Scope,
        rx: Receiver<Request>,
        socket: UnixStream,
        shared: Shared,
    ) -> Self {
        Self {
            rx,
            socket,
            shared,
            scope,
            raw_query: String::new(),
            stack: BitmapStack::default(),
            active_layer: Arc::default(),
            host_mode: false,
            host_rows: HostRows::default(),
            host_visible: Vec::new(),
            scans: 0,
            previous: None,
            visible: Vec::new(),
            examples: Vec::new(),
            position: Position::Nearest,
            pending: None,
            issue: None,
            height: 20,
            info: Info::default(),
            steps: 0,
            restart: false,
            need_eval: true,
            base_for_eval: None,
        }
    }

    pub(super) fn initialize(&mut self, query: Query) {
        self.info.generation = query.generation;
        self.height = query.height;
        self.examples = query.examples;
        self.position = query.position;
        self.raw_query = query.text.clone();
        match self.stack.plan_edit(&query.text) {
            Transition::Restored(layer) => {
                self.active_layer = layer;
                self.need_eval = false;
            }
            Transition::RefineFrom(base) => {
                self.base_for_eval = base;
                self.need_eval = true;
            }
        }
    }

    pub(super) fn sync_visible(&mut self, layer: &KeystrokeLayer) {
        if self.host_mode {
            self.host_rows
                .filter_visible(&self.raw_query, &self.examples, &mut self.host_visible);
            self.visible.clear();
            self.visible
                .extend(self.host_visible.iter().map(|&(h, _)| h));
        } else {
            layer.collect_hits(&mut self.visible);
        }
    }

    fn selected_index(&self) -> Option<usize> {
        if self.visible.is_empty() {
            return None;
        }
        let pivot = match self.position {
            Position::First => return Some(0),
            Position::Last => return Some(self.visible.len() - 1),
            Position::At(hit) => hit,
            Position::Nearest => Hit {
                at: self.scope.center,
                ..Hit::default()
            },
        };
        let next_idx = self.visible.partition_point(|h| *h < pivot);
        let prev_idx = next_idx.checked_sub(1);
        let next_opt = (next_idx < self.visible.len()).then_some(next_idx);
        if let (Some(pi), Some(ni)) = (prev_idx, next_opt) {
            if self.position == Position::Nearest
                && pivot.at.saturating_sub(self.visible[pi].at)
                    < self.visible[ni].at.saturating_sub(pivot.at)
            {
                return Some(pi);
            }
        }
        next_opt.or(prev_idx)
    }

    fn publish_layer(&mut self, layer: &KeystrokeLayer) {
        self.sync_visible(layer);
        if self.info.done {
            if let Some(action) = self.pending.take() {
                self.apply(action);
            }
        }
        let mut page = Page {
            examples: self.examples.clone(),
            issue: self.issue,
            info: self.info,
            scans: self.scans,
            retained: if self.host_mode {
                self.host_rows.entries.len()
            } else {
                layer.retained_bitmap_words()
            },
            prefix_chars: if self.host_mode {
                self.host_rows.floor_lower.chars().count()
            } else {
                self.stack.floor_chars()
            },
            ..Page::default()
        };
        page.info.count = self.visible.len();
        page.info.examples = self.examples.len();
        if !self.raw_query.is_empty() && !self.visible.is_empty() {
            page.all_hits.clone_from(&self.visible);
            page.frame_times = if self.host_mode {
                self.host_rows.build_frame_times(&self.host_visible)
            } else if !self.stack.query().is_empty() {
                layer.build_frame_times()
            } else {
                Vec::new()
            };
        }
        if let Some(sel_idx) = self.selected_index() {
            let hit = self.visible[sel_idx];
            if self.info.done && matches!(self.position, Position::Nearest | Position::At(_)) {
                self.position = Position::At(hit);
            }
            let height = self.height.max(1);
            let after = (self.visible.len() - sel_idx).min(height);
            let above = (height / 2).max(height - after);
            let start_idx = sel_idx.saturating_sub(above);
            let end_idx = (start_idx + height).min(self.visible.len());
            for row_i in start_idx..end_idx {
                let h = self.visible[row_i];
                if row_i == sel_idx {
                    page.info.selected = page.rows.len();
                }
                let text = if self.host_mode {
                    self.host_rows.entries[self.host_visible[row_i].1]
                        .text
                        .replace('\0', " ")
                } else {
                    String::new()
                };
                page.rows.push((h, CString::new(text).unwrap()));
            }
        }
        page.position = self.position;
        if self.shared.publish(page) {
            let _ = self.socket.write(&[1]);
        }
    }

    fn edit(&mut self, request: Request) {
        let Request::Edit(q, action, height, generation) = request else {
            if let Request::Source(s) = request {
                if self.previous.is_none_or(|old| {
                    old.start != s.start || old.end != s.end || old.row != s.row
                }) {
                    if !self.host_mode {
                        self.stack.clear_all();
                        self.base_for_eval = None;
                    }
                    self.need_eval = true;
                    self.restart = true;
                }
                self.scope = s;
            }
            return;
        };
        let query_changed = if self.host_mode {
            q != self.raw_query
        } else {
            fold_query(&q) != self.stack.query()
        };
        self.info.generation = generation;
        self.height = height;
        if !matches!(action, Action::Update) || query_changed || self.restart {
            self.pending = None;
            self.issue = None;
        }
        if self.host_mode {
            let is_ex = matches!(action, Action::Exclude(_) | Action::Undo | Action::Clear);
            if is_ex {
                let layer = Arc::clone(&self.active_layer);
                self.sync_visible(&layer);
                self.apply(action);
            }
            self.raw_query = q;
            if query_changed && !self.host_rows.covers_query(&self.raw_query) {
                self.previous = None;
                self.need_eval = true;
                self.restart = true;
                self.info.done = false;
            }
            if !self.need_eval {
                let layer = Arc::clone(&self.active_layer);
                self.sync_visible(&layer);
                if !is_ex {
                    self.apply(action);
                }
            } else if !matches!(action, Action::Update) && !is_ex {
                self.pending = Some(action);
            }
            return;
        }

        let folded = fold_query(&q);
        self.raw_query = q;
        if folded != self.stack.query() {
            match self.stack.plan_edit(&folded) {
                Transition::Restored(layer) => {
                    self.active_layer = layer;
                    self.need_eval = false;
                    self.info.done = true;
                }
                Transition::RefineFrom(base) => {
                    self.base_for_eval = base;
                    self.need_eval = true;
                    self.restart = true;
                    self.info.done = false;
                }
            }
        }
        if !self.need_eval {
            let layer = Arc::clone(&self.active_layer);
            self.sync_visible(&layer);
            self.apply(action);
        } else if !matches!(action, Action::Update) {
            self.pending = Some(action);
        }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::Move { backwards, page } => {
                if let Some(sel_idx) = self.selected_index() {
                    let n = if page { self.height.max(1) } else { 1 };
                    let target_idx = if backwards {
                        sel_idx.saturating_sub(n)
                    } else {
                        (sel_idx + n).min(self.visible.len() - 1)
                    };
                    self.position = Position::At(self.visible[target_idx]);
                }
            }
            Action::First => self.position = Position::First,
            Action::Last => self.position = Position::Last,
            Action::Exclude(target) => {
                let sel = self.selected_index();
                self.apply_host_exclude(target, sel);
            }
            Action::Undo => {
                if self.examples.pop().is_none() {
                    self.issue = Some(EditIssue::NoExamples);
                } else {
                    let layer = Arc::clone(&self.active_layer);
                    self.sync_visible(&layer);
                }
            }
            Action::Clear => {
                self.examples.clear();
                let layer = Arc::clone(&self.active_layer);
                self.sync_visible(&layer);
            }
            Action::Line(_) | Action::Select(_) => {
                if self.restart || !self.info.done {
                    self.pending = Some(action);
                    return;
                }
                let found = match action {
                    Action::Line(line) => self.visible.iter().find(|h| h.line == line).copied(),
                    Action::Select(hit) => {
                        let idx = self.visible.partition_point(|h| *h < hit);
                        self.visible.get(idx).filter(|&&h| h == hit).copied()
                    }
                    _ => unreachable!(),
                };
                if let Some(hit) = found {
                    self.position = Position::At(hit);
                } else {
                    self.issue = Some(EditIssue::Missing);
                }
            }
            Action::Update => {}
        }
    }

    fn poll_rx(&mut self) -> Result<bool> {
        let mut got = false;
        loop {
            match self.rx.try_recv() {
                Ok(req) => {
                    self.edit(req);
                    got = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(_) => return Err(Error::Io),
            }
        }
        if self.restart {
            return Err(Error::Cancelled);
        }
        Ok(got)
    }

    fn eval_current(
        &mut self,
        catalog: &mut super::window::Catalog,
        source: &dyn Source,
    ) -> Result<KeystrokeLayer> {
        let q = self.stack.query().to_owned();
        let s = self.scope;
        if s.row < 0 {
            if let Some(list) = catalog.list_for(source, s.start)? {
                self.host_mode = false;
                let first = list.at_time(s.start).saturating_sub(1);
                let end = list.at_time(s.end).max(first + 1);
                if q.is_empty() {
                    let center_idx = list.at_time(s.center.clamp(s.start, s.end)).clamp(first + 1, end) - 1;
                    crate::pinot::chunks::isolated::SharedChunkPool::new(list)
                        .prewarm_center(first, end, center_idx);
                    return Ok(KeystrokeLayer::new(q, list.len()));
                }
                let mut layer = KeystrokeLayer::new(q.clone(), list.len());
                let prev_arc = self.base_for_eval.clone();
                let prev_s = prev_arc.as_ref().filter(|l| l.chunks.len() == list.len()).map(|l| l.chunks.as_slice());
                let (mut completed, mut first_hit) = (0usize, false);
                eval_outward_two_workers(list, first, end, s, q.as_bytes(), prev_s, |idx, bm| {
                    let hit = !bm.is_empty();
                    layer.chunks[idx] = bm;
                    completed += 1;
                    self.poll_rx()?;
                    if (hit && !first_hit) || (completed & 3) == 0 {
                        first_hit |= hit;
                        self.publish_layer(&layer);
                    }
                    Ok(())
                })?;
                return Ok(layer);
            }
        }
        self.eval_host_rows(catalog, source)?;
        Ok(KeystrokeLayer::new(q, 0))
    }

    pub(super) fn run(&mut self, source: &dyn Source) {
        let mut catalog = super::window::Catalog::default();
        loop {
            while let Ok(req) = self.rx.try_recv() {
                self.edit(req);
            }
            self.restart = false;
            if self.need_eval {
                self.scans += 1;
                self.info.done = false;
                self.info.failed = false;
                self.info.bounds = [0, 0, u16::MAX, u16::MAX];
                let res = self.eval_current(&mut catalog, source);
                if self.restart {
                    continue;
                }
                match res {
                    Ok(layer) => {
                        self.previous = Some(self.scope);
                        if !self.host_mode && !layer.query.is_empty() {
                            self.active_layer = self.stack.commit_layer(layer);
                        } else {
                            self.active_layer = Arc::new(layer);
                        }
                        self.base_for_eval = None;
                        self.need_eval = false;
                        self.info.done = true;
                    }
                    Err(Error::Cancelled) if self.restart => continue,
                    Err(_) => {
                        self.info.failed = true;
                        self.info.done = true;
                        self.need_eval = false;
                    }
                }
            } else {
                self.info.done = true;
            }
            let layer = Arc::clone(&self.active_layer);
            self.publish_layer(&layer);

            loop {
                let Ok(req) = self.rx.recv() else { return };
                self.edit(req);
                while let Ok(req) = self.rx.try_recv() {
                    self.edit(req);
                }
                if self.restart || self.need_eval {
                    break;
                }
                let layer = Arc::clone(&self.active_layer);
                self.publish_layer(&layer);
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.close();
    }
}

#[cfg(test)]
#[path = "pinot_tests.rs"]
mod pinot_tests;
