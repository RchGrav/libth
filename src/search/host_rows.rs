//! Redacted host-API (`Source::pinot_path() == None`) and cell-region (`row >= 0`)
//! row store supporting `SecretMasker` (`searchable_text`), `Action::Exclude`
//! similarity examples, intra-beat `SubBeat` occurrences, and `page.rows`.
//! Local Pinot TUI Direct Frame Search uses `BitmapStack` + `ChunkRowBitmap` instead.
use super::scan::{scan_cached, Sink};
use super::*;

pub(super) struct HostRowEntry {
    pub hit: Hit,
    pub end_at: u64,
    pub alt: bool,
    pub text: String,
    pub lower: String,
}

#[derive(Default)]
pub(super) struct HostRows {
    pub floor_lower: String,
    pub entries: Vec<HostRowEntry>,
    pub active_beats: Vec<(u64, bool)>,
    pub bounds: [u16; 4],
}

impl HostRows {
    pub fn reset(&mut self, floor_lower: String) {
        self.floor_lower = floor_lower;
        self.entries.clear();
        self.active_beats.clear();
        self.bounds = [0, 0, u16::MAX, u16::MAX];
    }

    pub fn retain_before(&mut self, cutoff: u64) {
        self.entries.retain(|e| e.hit.at < cutoff);
        self.active_beats.retain(|&(t, _)| t < cutoff);
    }

    pub fn covers_query(&self, raw_query: &str) -> bool {
        self.floor_lower.is_empty() || raw_query.to_lowercase().starts_with(&self.floor_lower)
    }

    pub fn filter_visible(
        &self,
        raw_query: &str,
        examples: &[Example],
        out: &mut Vec<(Hit, usize)>,
    ) {
        out.clear();
        let q_lower = raw_query.to_lowercase();
        for (i, e) in self.entries.iter().enumerate() {
            if !examples.is_empty() && excluded(examples, &e.text) {
                continue;
            }
            if q_lower.is_empty() || e.lower.contains(&q_lower) {
                out.push((e.hit, i));
            }
        }
        out.sort_unstable();
    }

    pub fn build_frame_times(&self, visible: &[(Hit, usize)]) -> Vec<u64> {
        let mut spans: Vec<(u64, u64, bool)> = visible
            .iter()
            .filter_map(|&(h, idx)| {
                let r = self.entries.get(idx)?;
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
        let mut beats = self.active_beats.clone();
        beats.sort_unstable_by_key(|&(t, _)| t);
        beats.dedup();
        let mut out = Vec::new();
        for (s, e, alt) in merged {
            out.push(s);
            let start_idx = beats.partition_point(|&(t, _)| t < s);
            for &(t, b_alt) in &beats[start_idx..] {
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
}

pub(super) fn scan_into_host_rows(
    catalog: &mut super::window::Catalog,
    source: &dyn Source,
    scope: Scope,
    host: &mut HostRows,
    mut on_step: impl FnMut(&HostRows) -> Result<()>,
) -> Result<()> {
    struct Collector<'a, F> {
        source: &'a dyn Source,
        host: &'a mut HostRows,
        on_step: F,
    }
    impl<F: FnMut(&HostRows) -> Result<()>> Sink for Collector<'_, F> {
        fn bounds(&mut self, rect: [u16; 4]) {
            self.host.bounds = rect;
        }
        fn add(&mut self, hit: Hit, text: String) {
            self.add_span(hit, hit.at, false, text);
        }
        fn add_span(&mut self, hit: Hit, end_at: u64, alt: bool, text: String) {
            let masked = self.source.searchable_text(text);
            if masked.is_empty() {
                return;
            }
            let lower = masked.to_lowercase();
            if !self.host.floor_lower.is_empty() && !lower.contains(&self.host.floor_lower) {
                return;
            }
            self.host.entries.push(HostRowEntry {
                hit,
                end_at: end_at.max(hit.at),
                alt,
                text: masked,
                lower,
            });
        }
        fn active_beat(&mut self, at: u64, alt: bool) {
            if self.host.active_beats.last().copied() != Some((at, alt)) {
                self.host.active_beats.push((at, alt));
            }
        }
        fn checkpoint(&mut self) -> Result<()> {
            (self.on_step)(self.host)
        }
    }
    let mut col = Collector {
        source,
        host,
        on_step: &mut on_step,
    };
    scan_cached(catalog, source, scope, &mut col)
}

impl super::worker::Worker {
    pub(super) fn apply_host_exclude(&mut self, target: Option<Hit>, sel: Option<usize>) {
        if !self.host_mode {
            self.issue = Some(EditIssue::NoTerms);
            return;
        }
        let found = match target {
            Some(h) => {
                let idx = self.host_visible.partition_point(|k| k.0 < h);
                self.host_visible.get(idx).filter(|k| k.0 == h).copied()
            }
            None => sel.map(|i| self.host_visible[i]),
        };
        let Some((hit, entry_idx)) = found else {
            self.issue = Some(EditIssue::Missing);
            return;
        };
        let terms = profile(&self.host_rows.entries[entry_idx].text);
        if terms.is_empty() {
            self.issue = Some(EditIssue::NoTerms);
        } else if self.examples.len() >= 8 {
            self.issue = Some(EditIssue::ExampleLimit);
        } else {
            self.examples.push(Example { hit, terms });
            self.position = Position::At(hit);
            let layer = std::sync::Arc::clone(&self.active_layer);
            self.sync_visible(&layer);
        }
    }

    pub(super) fn eval_host_rows(
        &mut self,
        catalog: &mut super::window::Catalog,
        source: &dyn Source,
    ) -> Result<()> {
        use std::io::Write;
        self.host_mode = true;
        let s = self.scope;
        let mut scan_scope = s;
        let old = self.previous.take().filter(|old| {
            s.row < 0
                && old.row < 0
                && old.start == s.start
                && old.end < s.end
                && self.host_rows.covers_query(&self.raw_query)
        });
        if let Some(old_s) = old {
            let settled = old_s.end.saturating_sub(s.start) / crate::BEAT_NS;
            scan_scope.start += settled.saturating_sub(1) * crate::BEAT_NS;
            self.host_rows.retain_before(scan_scope.start);
        } else {
            self.host_rows.reset(self.raw_query.to_lowercase());
        }
        self.steps = 0;
        let mut host = std::mem::take(&mut self.host_rows);
        let res = scan_into_host_rows(catalog, source, scan_scope, &mut host, |cur_host| {
            self.steps += 1;
            let periodic = self.steps == 2
                || self
                    .steps
                    .is_multiple_of((self.steps / 8).clamp(128, 1024).next_power_of_two());
            while let Ok(req) = self.rx.try_recv() {
                match req {
                    Request::Source(ns) => {
                        self.scope = ns;
                        self.restart = true;
                    }
                    Request::Edit(nq, act, h, g) => {
                        if !cur_host.covers_query(&nq) {
                            self.previous = None;
                            self.restart = true;
                        }
                        self.raw_query = nq;
                        self.info.generation = g;
                        self.height = h;
                        self.pending = (!matches!(act, Action::Update)).then_some(act);
                    }
                }
            }
            if self.restart {
                return Err(Error::Cancelled);
            }
            if periodic {
                let mut vis = Vec::new();
                cur_host.filter_visible(&self.raw_query, &self.examples, &mut vis);
                let mut page = Page {
                    info: self.info,
                    scans: self.scans,
                    retained: cur_host.entries.len(),
                    ..Page::default()
                };
                page.info.bounds = cur_host.bounds;
                page.info.count = vis.len();
                if self.shared.publish(page) {
                    let _ = self.socket.write(&[1]);
                }
            }
            Ok(())
        });
        self.info.bounds = host.bounds;
        self.host_rows = host;
        res
    }
}
