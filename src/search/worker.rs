//! One worker per local recording investigation.
use super::*;
use super::scan::{scan_cached, Sink};
use candidates::Candidates;
use std::{
    collections::BTreeSet,
    io::Write,
    sync::mpsc::{Receiver, TryRecvError},
};

type Key = (Hit, usize);
pub(super) struct Worker {
    rx: Receiver<Request>,
    socket: UnixStream,
    shared: Shared,
    scope: Scope,
    candidates: Candidates,
    active_beats: Vec<(u64, bool)>,
    scans: u64,
    previous: Option<Scope>,
    visible: BTreeSet<Key>,
    examples: Vec<Example>,
    position: Position,
    pending: Option<Action>,
    issue: Option<EditIssue>,
    height: usize,
    info: Info,
    steps: usize,
    restart: bool,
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
            candidates: Candidates::default(),
            active_beats: Vec::new(),
            scans: 0,
            previous: None,
            visible: BTreeSet::new(),
            examples: Vec::new(),
            position: Position::Nearest,
            pending: None,
            issue: None,
            height: 20,
            info: Info::default(),
            steps: 0,
            restart: false,
        }
    }

    pub(super) fn initialize(&mut self, query: Query) {
        self.info.generation = query.generation;
        self.height = query.height;
        self.examples = query.examples;
        self.position = query.position;
        self.candidates.refine(query.text);
    }

    fn selected(&self) -> Option<Key> {
        let pivot = match self.position {
            Position::First => return self.visible.first().copied(),
            Position::Last => return self.visible.last().copied(),
            Position::At(hit) => hit,
            Position::Nearest => Hit {
                at: self.scope.center,
                ..Hit::default()
            },
        };
        let next = self.visible.range((pivot, 0)..).next().copied();
        let prev = self.visible.range(..(pivot, 0)).next_back().copied();
        if let (Some(a), Some(b)) = (prev, next) {
            if self.position == Position::Nearest && pivot.at - a.0.at < b.0.at - pivot.at {
                return prev;
            }
        }
        next.or(prev)
    }
    fn publish(&mut self) {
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
            retained: self.candidates.retained(),
            prefix_chars: self.candidates.floor_chars(),
            ..Page::default()
        };
        page.info.count = self.visible.len();
        page.info.examples = self.examples.len();
        if !self.candidates.query().is_empty() && !self.visible.is_empty() {
            page.all_hits = self.visible.iter().map(|&(h, _)| h).collect();
            page.frame_times = self.build_frame_times();
        }
        if let Some(key) = self.selected() {
            // The old selection may lie outside the portion already read.
            // A partial page must not replace that anchor.
            if self.info.done && matches!(self.position, Position::Nearest | Position::At(_)) {
                self.position = Position::At(key.0);
            }
            let height = self.height.max(1);
            let after = self.visible.range(key..).take(height).count();
            let above = (height / 2).max(height - after);
            let start = self
                .visible
                .range(..=key)
                .rev()
                .take(above + 1)
                .last()
                .unwrap();
            for &k in self.visible.range(start..).take(height) {
                if k == key {
                    page.info.selected = page.rows.len()
                }
                let r = &self.candidates.matches()[k.1];
                let text = r.text.replace('\0', " ");
                page.rows.push((r.hit, CString::new(text).unwrap()));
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
                self.scope = s;
                self.restart = true;
            }
            return;
        };
        let q = super::candidates::fold(&q);
        self.info.generation = generation;
        self.height = height;
        if !matches!(action, Action::Update) || q != self.candidates.query() || self.restart {
            self.pending = None;
            self.issue = None;
        }
        // An exclusion refers to the row on the previous page. An explicit
        // selection refers to the new filter and may require more discovery.
        if matches!(action, Action::Exclude(_) | Action::Undo | Action::Clear) {
            self.apply(action);
        }
        if q != self.candidates.query() {
            if self.candidates.refine(q) {
                self.previous = None;
                self.restart = true;
                self.info.done = false;
            } else if self.info.done && !self.info.failed {
                self.candidates.reclaim();
            }
            self.rebuild();
        }
        if !matches!(action, Action::Exclude(_) | Action::Undo | Action::Clear) {
            self.apply(action);
        }
    }

    fn exact(&self, hit: Hit) -> Option<Key> {
        self.visible
            .range((hit, 0)..)
            .next()
            .filter(|k| k.0 == hit)
            .copied()
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::Move { backwards, page } => {
                if let Some(key) = self.selected() {
                    let n = if page { self.height.max(1) } else { 1 };
                    let k = if backwards {
                        self.visible.range(..key).rev().take(n).last()
                    } else {
                        self.visible
                            .range((std::ops::Bound::Excluded(key), std::ops::Bound::Unbounded))
                            .take(n)
                            .last()
                    };
                    self.position = Position::At(k.unwrap_or(&key).0);
                }
            }
            Action::First => self.position = Position::First,
            Action::Last => self.position = Position::Last,
            Action::Exclude(hit) => {
                let key = match hit {
                    Some(h) => self.exact(h),
                    None => self.selected(),
                };
                let Some((hit, i)) = key else {
                    self.issue = Some(EditIssue::Missing);
                    return;
                };
                let terms = profile(&self.candidates.matches()[i].text);
                if terms.is_empty() {
                    self.issue = Some(EditIssue::NoTerms);
                } else if self.examples.len() >= 8 {
                    self.issue = Some(EditIssue::ExampleLimit);
                } else {
                    self.examples.push(Example { hit, terms });
                    self.position = Position::At(hit);
                    self.rebuild();
                }
            }
            Action::Undo => {
                if self.examples.pop().is_none() {
                    self.issue = Some(EditIssue::NoExamples);
                } else {
                    self.rebuild();
                }
            }
            Action::Clear => {
                self.examples.clear();
                self.rebuild();
            }
            Action::Line(_) | Action::Select(_) => {
                if self.restart || !self.info.done {
                    self.pending = Some(action);
                    return;
                }
                let key = match action {
                    Action::Line(line) => self.visible.iter().find(|k| k.0.line == line).copied(),
                    Action::Select(hit) => self.exact(hit),
                    _ => unreachable!(),
                };
                if let Some((hit, _)) = key {
                    self.position = Position::At(hit);
                } else {
                    self.issue = Some(EditIssue::Missing);
                }
            }
            Action::Update => {}
        }
    }

    fn build_frame_times(&self) -> Vec<u64> {
        let records = self.candidates.matches();
        let mut spans: Vec<(u64, u64, bool)> = self
            .visible
            .iter()
            .filter_map(|&(h, idx)| {
                let r = records.get(idx)?;
                Some((h.at, r.end_at.max(h.at), r.alt))
            })
            .collect();
        if spans.is_empty() {
            return Vec::new();
        }
        spans.sort_unstable_by_key(|&(s, e, alt)| (alt, s, e));
        let mut merged: Vec<(u64, u64, bool)> = Vec::new();
        for (s, e, alt) in spans {
            if let Some(last) = merged.last_mut() {
                if last.2 == alt && s <= last.1.saturating_add(crate::BEAT_NS) {
                    last.1 = last.1.max(e);
                    continue;
                }
            }
            merged.push((s, e, alt));
        }
        let mut out = Vec::new();
        for (s, e, alt) in merged {
            out.push(s);
            let start_idx = self.active_beats.partition_point(|&(t, _)| t < s);
            for &(t, b_alt) in &self.active_beats[start_idx..] {
                if t > e {
                    break;
                }
                if b_alt == alt {
                    out.push(t);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn rebuild(&mut self) {
        self.visible.clear();
        for (i, r) in self.candidates.matches().iter().enumerate() {
            if !excluded(&self.examples, &r.text) {
                self.visible.insert((r.hit, i));
            }
        }
    }

    pub(super) fn run(&mut self, source: &dyn Source) {
        let mut chunks = super::window::Catalog::default();
        loop {
            self.restart = false;
            let mut scope = self.scope;
            let old = self.previous.take().filter(|old| {
                scope.row < 0 && old.row < 0 && old.start == scope.start && old.end < scope.end
            });
            let append_from = old.map(|old| {
                // A live beat can acquire more moves after an earlier scan.
                let settled = old.end.saturating_sub(scope.start) / crate::BEAT_NS;
                scope.start += settled.saturating_sub(1) * crate::BEAT_NS;
                scope.start
            });
            if let Some(at) = append_from {
                self.active_beats.retain(|&(t, _)| t < at);
            } else {
                self.active_beats.clear();
            }
            self.candidates.start(append_from);
            self.rebuild();
            self.scans += 1;
            self.info.done = false;
            self.info.failed = false;
            self.info.bounds = [0, 0, u16::MAX, u16::MAX];
            self.steps = 0;
            let result = scan_cached(
                &mut chunks,
                source,
                scope,
                &mut Filtered {
                    source,
                    worker: self,
                },
            );
            if result.is_ok() {
                self.previous = Some(self.scope);
                self.candidates.reclaim();
            }
            if self.restart {
                continue;
            }
            self.info.failed = result.is_err();
            self.info.done = true;
            self.publish();
            loop {
                let Ok(req) = self.rx.recv() else { return };
                self.edit(req);
                while let Ok(req) = self.rx.try_recv() {
                    self.edit(req)
                }
                if self.restart {
                    break;
                }
                self.publish();
            }
        }
    }
}

struct Filtered<'a> {
    source: &'a dyn Source,
    worker: &'a mut Worker,
}
impl Sink for Filtered<'_> {
    fn bounds(&mut self, b: [u16; 4]) {
        self.worker.bounds(b)
    }
    fn add(&mut self, hit: Hit, text: String) {
        self.worker.add(hit, self.source.searchable_text(text));
    }
    fn add_span(&mut self, hit: Hit, end_at: u64, alt: bool, text: String) {
        self.worker
            .add_span(hit, end_at, alt, self.source.searchable_text(text));
    }
    fn active_beat(&mut self, at: u64, alt: bool) {
        self.worker.active_beat(at, alt);
    }
    fn checkpoint(&mut self) -> Result<()> {
        self.worker.checkpoint()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.close();
    }
}

impl Sink for Worker {
    fn bounds(&mut self, b: [u16; 4]) {
        self.info.bounds = b
    }
    fn add(&mut self, hit: Hit, text: String) {
        self.add_span(hit, hit.at, false, text);
    }
    fn add_span(&mut self, hit: Hit, end_at: u64, alt: bool, text: String) {
        if text.is_empty() {
            return;
        }
        if let Some(i) = self.candidates.add_span(hit, end_at, alt, text) {
            if !excluded(&self.examples, &self.candidates.matches()[i].text) {
                self.visible.insert((hit, i));
            }
        }
    }
    fn active_beat(&mut self, at: u64, alt: bool) {
        if self.active_beats.last().copied() != Some((at, alt)) {
            self.active_beats.push((at, alt));
        }
    }
    fn checkpoint(&mut self) -> Result<()> {
        self.steps += 1;
        let mut changed = self.steps == 2
            || self
                .steps
                .is_multiple_of((self.steps / 8).clamp(128, 1024).next_power_of_two());
        loop {
            match self.rx.try_recv() {
                Ok(req) => {
                    self.edit(req);
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(_) => return Err(Error::Io),
            }
        }
        if self.restart {
            return Err(Error::Io);
        }
        if changed {
            self.publish()
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "pinot_tests.rs"]
mod pinot_tests;
