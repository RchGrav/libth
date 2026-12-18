//! §8, §13.3 and §17's line readers: a line as it was at a moment, its
//! glyphs, and a viewport of lines laid out at any width (reflow).

use crate::btree::{Tree as Index, TREE_LOGICAL_LINES};
use crate::cell::{Cell, Cursor, RowMeta, ROW_HARD_LF, ROW_OPEN, ROW_SOFT_WRAP};
use crate::component::SIDECAR_SLAB;
use crate::gop::SpanRecord;
use crate::io::Storage;
use crate::played::{Cut, LineFrame};
use crate::reader::Reader;
use crate::record::FILE_HEADER_LEN;
use crate::state::{check_geometry, State};
use crate::text::{decode_entry, row_starts, Entry, Glyph, GlyphMeta, LeafRecord, LineVersion, NO_CURSOR};
use crate::{Error, Result};

/// What a parent says of a child, checked when the child is read (§16.6).
#[derive(Clone, Copy)]
struct Expect {
    height: Option<u8>,
    glyphs: Option<u64>,
    bytes: Option<u64>,
}

/// One visual row of a viewport: glyphs `start..end` of a line.
struct RowPlan {
    line: usize,
    start: u64,
    end: u64,
    last: bool,
}

type Visit<'a, S> = dyn FnMut(&mut Reader<S>, &LeafRecord, u64, usize, usize) -> Result<()> + 'a;

impl<S: Storage> Reader<S> {
    fn logical(&self) -> Index {
        Index { kind: TREE_LOGICAL_LINES, root: self.commit.logical_line_root }
    }

    /// The sidecar entry `slab_ref` names; `bound` is where the record that
    /// named it is (§16.1).
    pub(crate) fn entry(&mut self, slab_ref: u64, bound: u64) -> Result<Entry> {
        let at = slab_ref >> 16;
        if !(FILE_HEADER_LEN..bound).contains(&at) {
            return Err(Error::Corrupt);
        }
        let slab = self.components.read(&self.io, at, bound, SIDECAR_SLAB)?;
        decode_entry(&slab, (slab_ref & 0xffff) as usize, at)
    }

    /// The first and the last line the archive holds, by id. (Filled in:
    /// §17 has no call for it, and a scrollback cannot be drawn without
    /// knowing where its lines start and end.)
    pub fn line_range(&self) -> Result<Option<(u64, u64)>> {
        let t = self.logical();
        let Some(last) = t.floor(&self.io, self.end, (u64::MAX, u64::MAX))? else { return Ok(None) };
        let mut first = last.key.0;
        t.scan(&self.io, self.end, (0, 0), &mut |e| {
            first = e.key.0;
            false
        })?;
        Ok(Some((first, last.key.0)))
    }

    /// The span a moment falls in, by the timeline (§13.3).
    pub fn span_at(&mut self, time_ns: u64) -> Result<SpanRecord> {
        let span = self.span_at_or_before(time_ns)?;
        if time_ns > span.end_ns {
            return Err(Error::NotFound);
        }
        Ok(span)
    }

    pub(crate) fn span_at_or_before(&mut self, time_ns: u64) -> Result<SpanRecord> {
        let entry = self.timeline().floor(&self.io, self.end, (time_ns, u64::MAX))?.ok_or(Error::NotFound)?;
        self.span(entry.aux)
    }

    /// §13.3: line `line_id` as it was at `at_ns`, or its latest version.
    /// The versions' times are in the index, so the search reads no slab
    /// until it has found the one.
    pub fn line_version(&mut self, line_id: u64, at_ns: Option<u64>) -> Result<LineVersion> {
        self.line_version_by(line_id, Cut::at(at_ns))
    }

    /// Line `line_id` as of `cut`: its last version the cut holds.
    pub fn line_version_by(&mut self, line_id: u64, cut: Cut) -> Result<LineVersion> {
        let t = self.logical();
        let latest = t.floor(&self.io, self.end, (line_id, u64::MAX))?.filter(|e| e.key.0 == line_id).ok_or(Error::NotFound)?;
        let when = cut.time_ns;
        let mut found = if latest.aux > when {
            let mut lo = t.get(&self.io, self.end, (line_id, 0))?.ok_or(Error::Corrupt)?;
            if lo.aux > when {
                return Err(Error::NotFound); // the line had not begun
            }
            let mut hi = latest;
            // Versions are numbered without gaps, and their times never
            // go back: the last one at or before the moment is found by
            // halving.
            while hi.key.1 - lo.key.1 > 1 {
                let mid = t.get(&self.io, self.end, (line_id, lo.key.1 + (hi.key.1 - lo.key.1) / 2))?.ok_or(Error::Corrupt)?;
                if mid.aux <= when {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            lo
        } else {
            latest
        };
        loop {
            let v = match self.entry(found.target, self.end)? {
                Entry::Version(v) if v.line_id == line_id && v.version == found.key.1 && v.observed_ns == found.aux => v,
                _ => return Err(Error::Corrupt),
            };
            if cut.holds(v.observed_ns, v.ordinal) {
                return Ok(v);
            }
            // Written at the cut's time, after the cut: the version before.
            if found.key.1 == 0 {
                return Err(Error::NotFound);
            }
            found = t.get(&self.io, self.end, (line_id, found.key.1 - 1))?.ok_or(Error::Corrupt)?;
        }
    }

    /// Line versions between `first` and `last`, by the index alone, in
    /// order: (line, version, observed_ns, where it is), for
    /// `line_version_at`. One walk of the index in place of a search for
    /// each version: an export reads hundreds of thousands.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn line_version_keys(&self, first: u64, last: u64) -> Result<Vec<(u64, u64, u64, u64)>> {
        let mut out = Vec::new();
        self.visit_line_keys(first, &mut |key| {
            if key.0 > last { return false; }
            out.push(key);
            true
        })?;
        Ok(out)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn visit_line_keys(&self, first: u64, visit: &mut dyn FnMut((u64, u64, u64, u64)) -> bool) -> Result<()> {
        self.logical().scan(&self.io, self.end, (first, 0), &mut |e| {
            visit((e.key.0, e.key.1, e.aux, e.target))
        })
    }

    /// The version a key of `line_version_keys` names.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn line_version_at(&mut self, key: (u64, u64, u64, u64)) -> Result<LineVersion> {
        let (line_id, version, observed_ns, target) = key;
        match self.entry(target, self.end)? {
            Entry::Version(v) if v.line_id == line_id && v.version == version && v.observed_ns == observed_ns => Ok(v),
            _ => Err(Error::Corrupt),
        }
    }

    /// A specific version of a line.
    pub fn line_version_number(&mut self, line_id: u64, version: u64) -> Result<LineVersion> {
        let found = self.logical().get(&self.io, self.end, (line_id, version))?.ok_or(Error::NotFound)?;
        match self.entry(found.target, self.end)? {
            Entry::Version(v) if v.line_id == line_id && v.version == version && v.observed_ns == found.aux => Ok(v),
            _ => Err(Error::Corrupt),
        }
    }

    /// Visits the leaves holding glyphs `lo..hi` of the tree at `r`.
    fn visit(&mut self, r: u64, bound: u64, expect: Expect, lo: u64, hi: u64, f: &mut Visit<S>) -> Result<()> {
        match self.entry(r, bound)? {
            Entry::Leaf(l) => {
                let n = l.glyphs.len() as u64;
                if expect.height.is_some_and(|h| h != 0) || expect.glyphs.is_some_and(|g| g != n) || expect.bytes.is_some_and(|b| b != l.byte_length as u64) {
                    return Err(Error::Corrupt);
                }
                if lo < n {
                    f(self, &l, r >> 16, lo as usize, hi.min(n) as usize)?;
                }
                Ok(())
            }
            Entry::Node(n) => {
                let (glyphs, bytes) = n.children.iter().try_fold((0u64, 0u64), |(g, b), c| Some((g.checked_add(c.2)?, b.checked_add(c.1)?))).ok_or(Error::Corrupt)?;
                if expect.height.is_some_and(|h| h != n.height) || expect.glyphs.is_some_and(|g| g != glyphs) || expect.bytes.is_some_and(|b| b != bytes) {
                    return Err(Error::Corrupt);
                }
                let mut pos = 0u64;
                for (child, b, g) in n.children {
                    if pos >= hi {
                        break;
                    }
                    if pos + g > lo {
                        let want = Expect { height: Some(n.height - 1), glyphs: Some(g), bytes: Some(b) };
                        self.visit(child, r >> 16, want, lo.saturating_sub(pos), hi - pos, f)?;
                    }
                    pos += g;
                }
                Ok(())
            }
            _ => Err(Error::Corrupt),
        }
    }

    /// The width and style of every glyph of a version. No text is read:
    /// a leaf's slab entry holds them (§7.3).
    pub fn line_metas(&mut self, v: &LineVersion) -> Result<Vec<GlyphMeta>> {
        let mut out = Vec::new();
        if v.text_root != 0 {
            let any = Expect { height: None, glyphs: None, bytes: None };
            self.visit(v.text_root, self.end, any, 0, u64::MAX, &mut |_, l, _, a, b| {
                out.extend_from_slice(&l.glyphs[a..b]);
                Ok(())
            })?;
        }
        Ok(out)
    }

    /// Glyphs `start..start + max` of a version, with their text.
    pub fn line_glyphs(&mut self, v: &LineVersion, start: u64, max: usize) -> Result<Vec<Glyph>> {
        let mut out = Vec::new();
        if v.text_root == 0 || max == 0 {
            return Ok(out);
        }
        let any = Expect { height: None, glyphs: None, bytes: None };
        let end = self.end;
        self.visit(v.text_root, end, any, start, start.saturating_add(max as u64), &mut |me, l, slab_at, a, b| {
            let skip: u64 = l.glyphs[..a].iter().map(|g| g.len as u64).sum();
            let len: u64 = l.glyphs[a..b].iter().map(|g| g.len as u64).sum();
            let from = l.byte_offset.checked_add(skip).ok_or(Error::Corrupt)?;
            let text = me.components.read_range(&me.io, l.text_component, slab_at, from, len)?;
            let mut at = 0;
            for g in &l.glyphs[a..b] {
                let slice = text.get(at..at + g.len as usize).ok_or(Error::Corrupt)?;
                if std::str::from_utf8(slice).is_err() {
                    return Err(Error::Corrupt);
                }
                out.push(Glyph { text: slice.to_vec(), width: g.width, style: g.style });
                at += g.len as usize;
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Plain text without constructing a glyph object for every character.
    pub fn line_text(&mut self, v: &LineVersion) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if v.text_root != 0 {
            let root = Expect { height: None, glyphs: None, bytes: None };
            self.visit(v.text_root, self.end, root, 0, u64::MAX, &mut |me, leaf, slab, _, _| {
                let bytes = me.components.read_range(&me.io, leaf.text_component, slab, leaf.byte_offset, leaf.byte_length as u64)?;
                std::str::from_utf8(&bytes).map_err(|_| Error::Corrupt)?;
                out.extend(bytes);
                Ok(())
            })?;
        }
        Ok(out)
    }

    /// The newest line that had begun by `at_ns`. Lines are numbered in the
    /// order they begin, so it is found by halving.
    pub fn last_line_at(&mut self, at_ns: Option<u64>) -> Result<Option<u64>> {
        self.last_line_by(Cut::at(at_ns))
    }

    /// The newest line whose beginning `cut` holds.
    pub fn last_line_by(&mut self, cut: Cut) -> Result<Option<u64>> {
        let Some((first, last)) = self.line_range()? else { return Ok(None) };
        if cut == Cut::ALL {
            return Ok(Some(last));
        }
        let when = cut.time_ns;
        let t = self.logical();
        let mut id = {
            let begun = |id: u64| -> Result<bool> { Ok(t.get(&self.io, self.end, (id, 0))?.is_some_and(|e| e.aux <= when)) };
            if !begun(first)? {
                return Ok(None);
            }
            let (mut lo, mut hi) = (first, last);
            if begun(last)? {
                lo = last;
            }
            while hi - lo > 1 {
                let mid = lo + (hi - lo) / 2;
                if begun(mid)? {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            lo
        };
        if cut.ordinal == u64::MAX {
            return Ok(Some(id));
        }
        // Lines begun at the cut's time after the cut have not begun.
        loop {
            let e = t.get(&self.io, self.end, (id, 0))?.ok_or(Error::Corrupt)?;
            if e.aux < when {
                return Ok(Some(id));
            }
            match self.entry(e.target, self.end)? {
                Entry::Version(v) if cut.holds(v.observed_ns, v.ordinal) => return Ok(Some(id)),
                Entry::Version(_) if id > first => id -= 1,
                Entry::Version(_) => return Ok(None),
                _ => return Err(Error::Corrupt),
            }
        }
    }

    /// The start of each visual row of a line at `width` (§8.2).
    pub fn line_rows(&mut self, v: &LineVersion, width: u32) -> Result<Vec<u64>> {
        Ok(row_starts(&self.line_metas(v)?, width.max(1)))
    }

    /// §8: lines laid out at `width` by `height`, as they were at `at_ns`.
    /// With an anchor line, the row holding `anchor_glyph` of it is the top
    /// row and the lines after it follow. With anchor 0 the newest line's
    /// last row is the bottom row, as a console shows its end; when there
    /// are fewer rows than that, they start at the top. (Filled in: §17
    /// does not say where the anchor goes, and a player needs both.)
    pub fn layout_viewport(&mut self, anchor_line: u64, anchor_glyph: u64, width: u32, height: u32, at_ns: Option<u64>) -> Result<State> {
        self.layout_by(anchor_line, anchor_glyph, width, height, Cut::at(at_ns))
    }

    /// `layout_viewport` as of `cut`, a place in the order the versions
    /// were written.
    pub fn layout_by(&mut self, anchor_line: u64, anchor_glyph: u64, width: u32, height: u32, cut: Cut) -> Result<State> {
        self.layout_scoped(anchor_line, anchor_glyph, width, height, &cut.into(), None)
    }

    /// Reflow a single run without filling spare rows from earlier runs.
    pub fn layout_run_by(&mut self, run: u64, width: u32, height: u32, cut: Cut) -> Result<State> {
        self.layout_scoped(0, 0, width, height, &cut.into(), Some(run))
    }

    pub(crate) fn layout_scoped(&mut self, anchor_line: u64, anchor_glyph: u64, width: u32, height: u32,
                     frame: &LineFrame, run: Option<u64>) -> Result<State> {
        let cut = frame.cut;
        check_geometry(width, height)?;
        let mut lines: Vec<(LineVersion, Vec<u64>)> = Vec::new();
        let mut plan: Vec<RowPlan> = Vec::new();
        let rows_of = |index: usize, starts: &[u64], glyphs: u64| -> Vec<RowPlan> {
            (0..starts.len()).map(|i| RowPlan { line: index, start: starts[i], end: starts.get(i + 1).copied().unwrap_or(glyphs), last: i + 1 == starts.len() }).collect()
        };
        if anchor_line == 0 {
            let Some(mut id) = self.last_line_by(cut)? else { return State::new(width, height) };
            let mut back: Vec<Vec<RowPlan>> = Vec::new();
            let mut count = 0usize;
            while count < height as usize && id > 0 {
                let mut v = match self.line_version_by(id, cut) {
                    Ok(v) => v,
                    Err(Error::NotFound) => break,
                    Err(e) => return Err(e),
                };
                if run.is_some_and(|id| v.run_id != id) {
                    break;
                }
                let metas = frame.metas(self, &mut v)?;
                let starts = row_starts(&metas, width);
                let rows = rows_of(lines.len(), &starts, metas.len() as u64);
                count += rows.len();
                back.push(rows);
                lines.push((v, starts));
                id -= 1;
            }
            plan = back.into_iter().rev().flatten().collect();
            if plan.len() > height as usize {
                plan.drain(..plan.len() - height as usize);
            }
        } else {
            let mut id = anchor_line;
            while plan.len() < height as usize {
                let mut v = match self.line_version_by(id, cut) {
                    Ok(v) => v,
                    Err(Error::NotFound) if id == anchor_line => return Err(Error::NotFound),
                    Err(Error::NotFound) => break,
                    Err(e) => return Err(e),
                };
                if run.is_some_and(|id| v.run_id != id) {
                    break;
                }
                let metas = frame.metas(self, &mut v)?;
                let starts = row_starts(&metas, width);
                let mut rows = rows_of(lines.len(), &starts, metas.len() as u64);
                if id == anchor_line {
                    rows.retain(|r| r.end > anchor_glyph || r.last);
                }
                plan.extend(rows);
                lines.push((v, starts));
                id += 1;
            }
            plan.truncate(height as usize);
        }
        self.render(&lines, &plan, width, height, frame)
    }

    fn render(&mut self, lines: &[(LineVersion, Vec<u64>)], plan: &[RowPlan], width: u32, height: u32, frame: &LineFrame) -> Result<State> {
        let mut state = State::new(width, height)?;
        let mut cursor = Cursor::default();
        for (index, (v, _)) in lines.iter().enumerate() {
            let rows: Vec<(usize, &RowPlan)> = plan.iter().enumerate().filter(|(_, r)| r.line == index).collect();
            let (Some(first), Some(last)) = (rows.first(), rows.last()) else { continue };
            let glyphs = frame.glyphs(self, v, first.1.start, last.1.end)?;
            for (row, r) in &rows {
                let mut col = 0u32;
                let mut prev_col: Option<u32> = None;
                for g in &glyphs[(r.start - first.1.start) as usize..(r.end - first.1.start) as usize] {
                    let text = std::str::from_utf8(&g.text).map_err(|_| Error::Corrupt)?;
                    if g.width == 0 {
                        if let Some(pc) = prev_col {
                            let mut prev = state.cell(0, *row as u32, pc)?;
                            if prev.text.len() + text.len() <= crate::cell::MAX_TEXT {
                                prev.text.extend_from_slice(text.as_bytes());
                                let _ = state.set_cell(0, *row as u32, pc, &prev);
                            }
                        }
                        continue;
                    }
                    if col >= width {
                        continue; // clipped (§8.2)
                    }
                    if g.style.hyperlink_id != 0 && state.get(&crate::key::Key::hyperlink(g.style.hyperlink_id)).is_none() {
                        if let Some(e) = self.catalog_entry(crate::btree::OBJECT_HYPERLINK, g.style.hyperlink_id as u64)? {
                            if let Entry::Hyperlink { id_param, uri, .. } = self.entry(e.target, self.end)? {
                                state.set_hyperlink(g.style.hyperlink_id, &id_param, &uri)?;
                            }
                        }
                    }
                    let wide = g.width == 2 && col + 1 < width;
                    let cell = Cell::glyph(text, if wide { 2 } else { 1 }, g.style);
                    if state.set_cell(0, *row as u32, col, &cell).is_err() {
                        state.set_cell(0, *row as u32, col, &Cell::empty())?;
                    }
                    if wide {
                        state.set_cell(0, *row as u32, col + 1, &Cell::continuation(g.style))?;
                    }
                    prev_col = Some(col);
                    col += if wide { 2 } else { 1 };
                }
                let ending = if !r.last { ROW_SOFT_WRAP } else if v.ending == 1 { ROW_HARD_LF } else { ROW_OPEN };
                state.set_row_meta(0, *row as u32, &RowMeta { logical_line_id: v.line_id, start_glyph: r.start, used_columns: col, ending })?;
                // The cursor is where the line that has it says, when that
                // place is on screen.
                if v.cursor_glyph != NO_CURSOR && v.cursor_glyph >= r.start && (v.cursor_glyph < r.end || (r.last && v.cursor_glyph == r.end)) {
                    let before: u32 = glyphs[(r.start - first.1.start) as usize..(v.cursor_glyph - first.1.start) as usize].iter().map(|g| g.width as u32).sum();
                    cursor = Cursor { row: *row as u32, column: before.min(width - 1), shape: 0, blink: true, visible: true, wrap_pending: before >= width };
                }
            }
        }
        state.set_cursor(0, &cursor)?;
        Ok(state)
    }
}
