//! Logical lines in outward order. Read a bounded index window in each
//! direction to avoid a tree descent per line. For a dense edit history,
//! fall back to the single-version reader without buffering every key.
use super::{outward, FileStorage, Hit, Reader, Scope, Sink};
use crate::{played::Cut, text::LineVersion, Error, Result};

type Key = (u64, u64, u64, u64);

#[derive(Default)]
struct Window {
    first: u64,
    last: u64,
    keys: Vec<Key>,
}

impl Window {
    fn line(&mut self, r: &Reader<FileStorage>, id: u64, back: bool) -> Result<&[Key]> {
        if id < self.first || id > self.last || self.first == 0 {
            const ROWS: u64 = 128;
            self.first = if back {
                id.saturating_sub(ROWS - 1).max(1)
            } else {
                id
            };
            self.last = if back {
                id
            } else {
                id.saturating_add(ROWS - 1)
            };
            self.keys.clear();
            r.visit_line_keys(self.first, &mut |key| {
                if key.0 > self.last {
                    return false;
                }
                if self.keys.len() == 4096 {
                    // A partial group must never look like the last version.
                    self.keys.clear();
                    return false;
                }
                self.keys.push(key);
                true
            })?;
        }
        let from = self.keys.partition_point(|k| k.0 < id);
        let to = self.keys.partition_point(|k| k.0 <= id);
        Ok(&self.keys[from..to])
    }
}

fn latest(r: &mut Reader<FileStorage>, id: u64, cut: Cut, keys: &[Key]) -> Result<LineVersion> {
    if let Some(&key) = keys.last() {
        if key.2 <= cut.time_ns {
            let v = r.line_version_at(key)?;
            if cut.holds(v.observed_ns, v.ordinal) {
                return Ok(v);
            }
        }
    }
    r.line_version_by(id, cut)
}

pub(super) fn lines(r: &mut Reader<FileStorage>, s: Scope, sink: &mut impl Sink) -> Result<()> {
    let Some((first, last)) = r.line_range()? else {
        return Ok(());
    };
    let cut = if s.row >= 0 {
        let time = r.beat_time(s.center)?;
        r.played_cut(time, s.center < s.end)?
    } else {
        crate::played::Cut::at(Some(s.end))
    };
    let first = if s.start == 0 {
        first
    } else {
        first.max(r.last_line_at(Some(s.start - 1))?.unwrap_or(first))
    };
    let last = r.last_line_by(cut)?.unwrap_or(0).min(last);
    if first > last {
        return Ok(());
    }
    let pivot = r.last_line_at(Some(s.center))?.unwrap_or(0).min(last);
    let mut backward = Window::default();
    let mut forward = Window::default();
    for i in outward(
        (last - first + 1) as usize,
        (pivot + 1).saturating_sub(first) as usize,
    ) {
        sink.checkpoint()?;
        let id = first + i as u64;
        let window = if id <= pivot {
            &mut backward
        } else {
            &mut forward
        };
        let keys = window.line(r, id, id <= pivot)?;
        let last_version = latest(r, id, cut, keys)?;
        let first_version = if s.row >= 0 { last_version.version } else { 0 };
        let mut prior: Option<(Hit, String)> = None;
        for k in first_version..=last_version.version {
            let earlier;
            let v = if k == last_version.version {
                &last_version
            } else {
                sink.checkpoint()?;
                earlier = match keys.get(k as usize) {
                    Some(&key) if key.1 == k => r.line_version_at(key)?,
                    _ => r.line_version_number(id, k)?,
                };
                &earlier
            };
            if v.observed_ns < s.start {
                continue;
            }
            let text = String::from_utf8(r.line_text(v)?).map_err(|_| Error::Corrupt)?;
            // A growing line is one occurrence. Preserve the text erased
            // by an overwrite, even when both versions share a timestamp.
            if let Some((hit, old)) = prior.take() {
                if !text.starts_with(&old) {
                    sink.add(hit, old);
                }
            }
            prior = Some((
                Hit {
                    at: v.observed_ns,
                    time: v.observed_ns,
                    op: v.ordinal,
                    line: id,
                    logical: true,
                },
                text,
            ));
        }
        if let Some((hit, text)) = prior {
            sink.add(hit, text);
        }
    }
    Ok(())
}
