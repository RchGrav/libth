//! The lines of an archive, for a page. A page shows a moment the archive
//! holds as lines of text (a logical span, §1.1) from these lines, laid out
//! by `web/lines.js` at a terminal size the viewer chooses, and a moment it
//! holds as a screen from the format 5 chunks.
//!
//! The block, before it is compressed. Numbers are LEB128 (`put_var`);
//! times are nanoseconds from the page's first moment.
//!
//! ```text
//! spans   count, then for each span: start, length, and 0 for lines of
//!         text or 1 for a screen
//! runs    count, then for each run, in order: where its beats count from,
//!         its start (A19)
//! glyphs  count, then for each: width (one byte), length, UTF-8 bytes
//! styles  count, then for each: fg, bg, attr, underline colour, as in a
//!         format 5 cell (`color_indexed`, `L_ATTR`)
//! lines   count; the block's lines are numbered from 0 in the order they
//!         began
//! edits   count, then for each, in the order they happened: line, time
//!         since the edit before, cursor glyph + 1 (0 for none), start,
//!         glyphs removed, glyphs inserted, then each inserted glyph's
//!         number and its style's number
//! ```
//!
//! An edit replaces glyphs `start..start + removed` of its line with the
//! inserted glyphs. A line's first edit begins it.

use std::collections::HashMap;

use super::{color_indexed, put_var};
use crate::gop::{REPR_LOGICAL, STILL_OPEN};
use crate::io::Storage;
use crate::reader::Reader;
use crate::style::{Color, Style, COLOR_INDEXED, COLOR_RGB};
use crate::text::{LineVersion, NO_CURSOR};
use crate::{Error, Result, BEAT_NS};

/// The most rows a page lays lines out at (132 by 43, `web/player.html`).
/// A line takes a row at least, so the moment a page begins needs no more
/// lines than this.
pub const PAGE_ROWS: u64 = 43;

struct Edit {
    at: u64,
    ordinal: u64,
    line: u64,
    cursor: u64,
    start: u64,
    removed: u64,
    inserted: Vec<(u32, u32)>,
}

#[derive(Default)]
struct Tables {
    glyph_ids: HashMap<(u8, Vec<u8>), u32>,
    glyphs: Vec<(u8, Vec<u8>)>,
    style_ids: HashMap<[u32; 4], u32>,
    styles: Vec<[u32; 4]>,
}

fn page_color(c: Color) -> u32 {
    match c.kind {
        COLOR_INDEXED => color_indexed(c.value as u8),
        COLOR_RGB => 257 + c.value,
        _ => 0,
    }
}

impl Tables {
    fn glyph(&mut self, width: u8, text: Vec<u8>) -> u32 {
        let next = self.glyphs.len() as u32;
        *self.glyph_ids.entry((width, text)).or_insert_with_key(|key| {
            self.glyphs.push(key.clone());
            next
        })
    }

    fn style(&mut self, width: u8, s: &Style) -> u32 {
        let attr = (s.flags & 255) | u32::from(s.underline.min(7)) << 8 | u32::from(width.min(2)) << 12;
        let key = [page_color(s.fg), page_color(s.bg), attr, page_color(s.underline_color)];
        let next = self.styles.len() as u32;
        *self.style_ids.entry(key).or_insert_with(|| {
            self.styles.push(key);
            next
        })
    }
}

/// Of one line's versions (keys of `line_version_keys`), those up to
/// `to_ns`, with the versions up to `from_ns` reduced to the last of them.
fn in_range(keys: &[(u64, u64, u64, u64)], from_ns: u64, to_ns: u64) -> &[(u64, u64, u64, u64)] {
    let end = keys.iter().take_while(|k| k.2 <= to_ns).count();
    let start = keys[..end].iter().rposition(|k| k.2 <= from_ns).unwrap_or(0);
    &keys[start..end]
}

/// The block for the moments `from_ns..=to_ns`, times on the archive's
/// clock; `origin_ns` is the page's first moment. `step(done, total)`
/// after each line read: a busy terminal has hundreds of thousands.
pub fn page_lines<S: Storage>(r: &mut Reader<S>, origin_ns: u64, from_ns: u64, to_ns: u64, window: Option<crate::run::RunWindow>, step: &mut dyn FnMut(u64, u64)) -> Result<Vec<u8>> {
    let rel = |ns: u64| ns.saturating_sub(origin_ns);
    let mut spans = Vec::new();
    for id in 1.. {
        let s = match r.span(id) {
            Ok(s) => s,
            Err(Error::NotFound) => break,
            Err(e) => return Err(e),
        };
        if s.start_ns > to_ns { break; }
        if window.is_some_and(|w| w.id != s.run_id) { continue; }
        // A clip boundary does not shorten the beat of a spatial move.
        let end = if s.representation == REPR_LOGICAL {
            s.end_ns.min(to_ns)
        } else if s.end_ns == STILL_OPEN {
            to_ns.saturating_add(crate::BEAT_NS)
        } else { s.end_ns };
        if s.start_ns <= to_ns && end >= from_ns {
            spans.push((rel(s.start_ns), rel(end).saturating_sub(rel(s.start_ns)), u8::from(s.representation != REPR_LOGICAL)));
        }
    }

    // A run that began before the page's first moment: the first of its
    // beats to begin since, so its beats keep their place.
    let grid = |start: u64| start.checked_sub(origin_ns).unwrap_or_else(|| (BEAT_NS - (origin_ns - start) % BEAT_NS) % BEAT_NS);
    let mut runs = Vec::new();
    if let Some(w) = window {
        runs.push(grid(w.start_ns));
    } else {
        for id in 1..=r.committed_run_count()? {
            let start = r.run(id)?.start_ns;
            if start > to_ns { break; }
            runs.push(grid(start));
        }
    }

    let mut tables = Tables::default();
    let mut edits = Vec::new();
    let mut count = 0;
    let first = match window {
        Some(run) => r.first_line_in(run)?,
        None => r.line_range()?.map(|p| p.0),
    };
    if let (Some(first), Some(last)) = (first, r.last_line_at(Some(to_ns))?) {
        let start = match r.last_line_at(Some(from_ns))? {
            Some(id) => id.saturating_sub(PAGE_ROWS - 1).max(first),
            None => first,
        };
        let keys = r.line_version_keys(start, last)?;
        let mut at = 0;
        for id in start..=last {
            let begin = at;
            while at < keys.len() && keys[at].0 == id {
                at += 1;
            }
            let versions: Vec<LineVersion> = in_range(&keys[begin..at], from_ns, to_ns).iter().map(|&k| r.line_version_at(k)).collect::<Result<_>>()?;
            if versions.is_empty() || window.is_some_and(|w| versions[0].run_id != w.id) {
                break; // this line and every line after it began after the range
            }
            let mut before: Vec<(u32, u32)> = Vec::new();
            for v in &versions {
                let now: Vec<(u32, u32)> = r.line_glyphs(v, 0, usize::MAX)?.into_iter().map(|g| (tables.glyph(g.width, g.text), tables.style(g.width, &g.style))).collect();
                let prefix = before.iter().zip(&now).take_while(|(a, b)| a == b).count();
                let suffix = before[prefix..].iter().rev().zip(now[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
                let cursor = if v.cursor_glyph == NO_CURSOR { 0 } else { v.cursor_glyph + 1 };
                edits.push(Edit { at: v.observed_ns, ordinal: v.ordinal, line: id - start, cursor, start: prefix as u64, removed: (before.len() - prefix - suffix) as u64, inserted: now[prefix..now.len() - suffix].to_vec() });
                before = now;
            }
            count = id - start + 1;
            step(id - start + 1, last - start + 1);
        }
    }
    edits.sort_by_key(|e| (e.at, e.ordinal));

    let mut out = Vec::new();
    put_var(&mut out, spans.len() as u64);
    for (start, length, screen) in spans {
        put_var(&mut out, start);
        put_var(&mut out, length);
        out.push(screen);
    }
    put_var(&mut out, runs.len() as u64);
    runs.iter().for_each(|&start| put_var(&mut out, start));
    put_var(&mut out, tables.glyphs.len() as u64);
    for (width, text) in &tables.glyphs {
        out.push(*width);
        put_var(&mut out, text.len() as u64);
        out.extend_from_slice(text);
    }
    put_var(&mut out, tables.styles.len() as u64);
    for style in &tables.styles {
        style.iter().for_each(|&n| put_var(&mut out, n.into()));
    }
    put_var(&mut out, count);
    put_var(&mut out, edits.len() as u64);
    let mut time = 0;
    for e in &edits {
        let at = rel(e.at).max(time);
        for n in [e.line, at - time, e.cursor, e.start, e.removed, e.inserted.len() as u64] {
            put_var(&mut out, n);
        }
        for &(glyph, style) in &e.inserted {
            put_var(&mut out, glyph.into());
            put_var(&mut out, style.into());
        }
        time = at;
    }
    Ok(out)
}
