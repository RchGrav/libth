//! §7 in the writer: logical spans, lines and their versions, themes,
//! hyperlinks, and the flush that writes them (§7.3, §12.4, §13.2).
//!
//! A version is held in memory until the next commit, then written: the
//! text bytes first, then slabs of leaves, of nodes by height, and of
//! versions, so that every reference points back to something already in
//! the file (§12.4, §16.1); then each version goes into both line indexes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::btree::{Entry, Tree as Index, TreeWriter, TREE_CATALOG, TREE_LOGICAL_LINES, TREE_TEXT_TIMELINE};
use crate::commit::Commit;
use crate::component::{write_component, ComponentReader, PAGE_SIZE, SIDECAR_SLAB, TEXT_BYTES, THEME};
use crate::gop::{SpanRecord, REPR_LOGICAL, STILL_OPEN};
use crate::io::Storage;
use crate::record::{RecordWriter, KIND_SPAN};
use crate::text::{decode_entry, edit, encode_hyperlink, encode_leaf, encode_node, GlyphRef, Leaf, LineVersion, Node, Tree, ENDING_LAYOUT_BREAK, ENDING_OPEN, ENDING_RUN_EOF, MAX_HEIGHT, NO_CURSOR, SOURCE_PTY};
use crate::writer::{Writer, OBJECT_SPAN};
use crate::{Error, Result};

pub use crate::btree::OBJECT_HYPERLINK;
pub const OBJECT_THEME: u64 = 4;
pub const THEME_LEN: usize = 777;

/// How many ended lines stay in memory, still editable. Why: a program can
/// go back up its screen and rewrite a line it already ended (a list redrawn
/// in place, a prompt redrawn after a resize); a screen holds far fewer lines
/// than this, and a line older than all of them is history.
const KEEP_ENDED: usize = 4096;

struct Line {
    run_id: u64,
    span_id: u64,
    first_ns: u64,
    source: u8,
    ending: u8,
    cursor_glyph: u64,
    root: Option<Tree>,
    next_version: u64,
    /// Its newest version not yet written, as an index into `pending`.
    pending: Option<usize>,
    /// The host keeps that version: a change at the same moment makes a
    /// new one (`keep_line`).
    kept: bool,
}

struct Pending {
    v: LineVersion,
    root: Option<Tree>,
}

/// The writer's logical-text state.
pub struct LineBook {
    next_line: u64,
    lines: HashMap<u64, Line>,
    ended: VecDeque<u64>,
    pending: Vec<Pending>,
    pub(crate) logical: TreeWriter,
    pub(crate) text: TreeWriter,
    themes: HashMap<Vec<u8>, u32>,
    next_theme: u32,
    links: HashMap<(Vec<u8>, Vec<u8>), u32>,
    next_link: u32,
    pending_links: Vec<(u32, Vec<u8>, Vec<u8>)>,
}

impl LineBook {
    /// Picks up where an archive left off: the next line id, and the themes
    /// and hyperlinks already registered, so that a relaunch reuses them.
    pub(crate) fn open(io: &dyn Storage, end: u64, commit: &Commit) -> Result<LineBook> {
        let logical = TreeWriter::open(TREE_LOGICAL_LINES, commit.logical_line_root);
        let next_line = logical.tree().floor(io, end, (u64::MAX, u64::MAX))?.map_or(1, |e| e.key.0 + 1);
        let catalog = Index { kind: TREE_CATALOG, root: commit.catalog_root };
        let mut found = Vec::new();
        catalog.scan(io, end, (OBJECT_HYPERLINK, 0), &mut |e| {
            let more = e.key.0 <= OBJECT_THEME;
            if more {
                found.push(*e);
            }
            more
        })?;
        let mut book = LineBook {
            next_line,
            lines: HashMap::new(),
            ended: VecDeque::new(),
            pending: Vec::new(),
            logical,
            text: TreeWriter::open(TREE_TEXT_TIMELINE, commit.text_timeline_root),
            themes: HashMap::new(),
            next_theme: 1,
            links: HashMap::new(),
            next_link: 1,
            pending_links: Vec::new(),
        };
        let mut components = ComponentReader::default();
        for e in found {
            let id = u32::try_from(e.key.1).map_err(|_| Error::Corrupt)?;
            if e.key.0 == OBJECT_THEME {
                let bytes = components.read(io, e.target, end, THEME)?;
                book.themes.insert(bytes.to_vec(), id);
                book.next_theme = book.next_theme.max(id + 1);
            } else {
                let slab = components.read(io, e.target >> 16, end, SIDECAR_SLAB)?;
                if let crate::text::Entry::Hyperlink { id_param, uri, .. } = decode_entry(&slab, (e.target & 0xffff) as usize, e.target >> 16)? {
                    book.links.insert((id_param, uri), id);
                    book.next_link = book.next_link.max(id + 1);
                }
            }
        }
        Ok(book)
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.pending_links.is_empty()
    }
}

/// Entries packed into one slab, and what each one is, so that its
/// reference can be handed out once the slab is written.
#[derive(Default)]
struct Slab {
    buf: Vec<u8>,
    items: Vec<(usize, Item)>,
}

enum Item {
    Leaf(Arc<Leaf>),
    Node(Arc<Node>),
    Version(usize),
    Link(u32),
}

struct Packer<'a> {
    io: &'a mut dyn Storage,
    records: &'a mut RecordWriter,
    level: i32,
    slab: Slab,
    version_refs: Vec<u64>,
    link_refs: Vec<(u32, u64)>,
}

impl Packer<'_> {
    fn put(&mut self, entry: Vec<u8>, item: Item) -> Result<()> {
        if self.slab.buf.len() + entry.len() > PAGE_SIZE {
            self.close()?;
        }
        self.slab.items.push((self.slab.buf.len(), item));
        self.slab.buf.extend_from_slice(&entry);
        Ok(())
    }

    /// Writes the slab and gives each entry in it its `slab_ref` (§5.1).
    fn close(&mut self) -> Result<()> {
        if self.slab.buf.is_empty() {
            return Ok(());
        }
        let at = write_component(self.io, self.records, SIDECAR_SLAB, &self.slab.buf, self.level)?;
        if at >= 1 << 48 {
            return Err(Error::BudgetExceeded); // a slab_ref holds 48 bits of offset
        }
        for (intra, item) in std::mem::take(&mut self.slab).items {
            let r = (at << 16) | intra as u64;
            match item {
                Item::Leaf(l) => l.slab_ref.store(r),
                Item::Node(n) => n.slab_ref.store(r),
                Item::Version(i) => self.version_refs[i] = r,
                Item::Link(id) => self.link_refs.push((id, r)),
            }
        }
        Ok(())
    }
}

/// The parts of `t` not yet written, leaves and nodes, each once.
fn collect(t: &Tree, seen: &mut HashSet<usize>, leaves: &mut Vec<Arc<Leaf>>, nodes: &mut [Vec<Arc<Node>>]) {
    if t.slab_ref() != 0 {
        return; // written before, with all below it
    }
    match t {
        Tree::Leaf(l) => {
            if seen.insert(Arc::as_ptr(l) as usize) {
                leaves.push(l.clone());
            }
        }
        Tree::Node(n) => {
            if seen.insert(Arc::as_ptr(n) as usize) {
                n.children.iter().for_each(|c| collect(c, seen, leaves, nodes));
                nodes[n.height as usize].push(n.clone());
            }
        }
    }
}

impl<S: Storage> Writer<S> {
    /// The open span's run and id, when it is a logical one.
    fn logical_span(&self) -> Result<(u64, u64)> {
        match self.span.as_ref() {
            Some(s) if s.representation == REPR_LOGICAL => Ok((s.run_id, s.span_id)),
            _ => Err(Error::InvalidArg),
        }
    }

    /// A stretch recorded as lines of text begins (§3.3). Its record goes in
    /// the timeline as a spatial span's does, so a seek to a moment inside it
    /// finds it and learns it holds lines.
    pub fn begin_logical_span(&mut self, time_ns: u64) -> Result<u64> {
        let run_id = self.run.as_ref().ok_or(Error::InvalidArg)?.run_id;
        if self.span.is_some() {
            return Err(Error::InvalidArg);
        }
        self.at(time_ns)?;
        let record = SpanRecord { span_id: self.next_span, run_id, start_ns: time_ns, end_ns: STILL_OPEN, representation: REPR_LOGICAL, initial_state_offset: 0 };
        let sequence = self.records.next_sequence;
        let at = self.records.append(&mut self.io, KIND_SPAN, &record.encode())?;
        self.catalog.insert(&self.io, self.committed_end, Entry { key: (OBJECT_SPAN, record.span_id), target: at, aux: 0 })?;
        self.timeline.insert(&self.io, self.committed_end, Entry { key: (time_ns, sequence), target: at, aux: record.span_id })?;
        self.next_span += 1;
        self.span = Some(record);
        Ok(record.span_id)
    }

    /// §7.2: a theme is written once and named by its id from then on.
    pub fn register_theme(&mut self, theme: &[u8; THEME_LEN]) -> Result<u32> {
        if let Some(id) = self.book.themes.get(&theme[..]) {
            return Ok(*id);
        }
        let id = self.book.next_theme;
        let at = write_component(&mut self.io, &mut self.records, THEME, theme, self.cfg.zstd_level)?;
        self.catalog.insert(&self.io, self.committed_end, Entry { key: (OBJECT_THEME, id as u64), target: at, aux: 0 })?;
        self.book.themes.insert(theme.to_vec(), id);
        self.book.next_theme += 1;
        Ok(id)
    }

    /// §7.3: an OSC 8 target, deduplicated; written with the next lines.
    pub fn register_hyperlink(&mut self, id_param: &[u8], uri: &[u8]) -> Result<u32> {
        if id_param.len() > 1024 || uri.len() > 16384 {
            return Err(Error::InvalidArg);
        }
        let key = (id_param.to_vec(), uri.to_vec());
        if let Some(id) = self.book.links.get(&key) {
            return Ok(*id);
        }
        let id = self.book.next_link;
        self.book.next_link += 1;
        self.book.pending_links.push((id, key.0.clone(), key.1.clone()));
        self.book.links.insert(key, id);
        Ok(id)
    }

    /// Holds the line's state as a version to write. Two versions of a line
    /// at one instant are one: a reader that asks for a line as of a moment
    /// gets only the second (amendment A9). A version the host keeps stays
    /// its own: a page plays every version in order (amendment A18).
    fn push_version(&mut self, line_id: u64, time_ns: u64) {
        let book = &mut self.book;
        let l = book.lines.get_mut(&line_id).expect("a line pushed is held");
        let mut v = LineVersion {
            line_id,
            version: l.next_version,
            run_id: l.run_id,
            span_id: l.span_id,
            first_ns: l.first_ns,
            observed_ns: time_ns,
            ordinal: 0,
            source: l.source,
            ending: l.ending,
            cursor_glyph: l.cursor_glyph,
            text_root: 0,
        };
        if let Some(i) = l.pending.filter(|_| !l.kept) {
            if book.pending[i].v.observed_ns == time_ns {
                v.version = book.pending[i].v.version;
                book.pending[i] = Pending { v, root: l.root.clone() };
                return;
            }
        }
        l.kept = false;
        l.next_version += 1;
        l.pending = Some(book.pending.len());
        book.pending.push(Pending { v, root: l.root.clone() });
    }

    /// §7.1: a new line, empty and open. `source` is 0 to 3.
    pub fn begin_line(&mut self, time_ns: u64, source: u8) -> Result<u64> {
        let (run_id, span_id) = self.logical_span()?;
        if source > SOURCE_PTY {
            return Err(Error::InvalidArg);
        }
        self.at(time_ns)?;
        let id = self.book.next_line;
        self.book.next_line += 1;
        let line = Line { run_id, span_id, first_ns: time_ns, source, ending: ENDING_OPEN, cursor_glyph: NO_CURSOR, root: None, next_version: 0, pending: None, kept: false };
        self.book.lines.insert(id, line);
        self.push_version(id, time_ns);
        Ok(id)
    }

    /// §7.1: `removed` glyphs at `start` give way to `inserted`.
    /// `TH_ERR_NOT_FOUND` for a line ended so long ago that it is no longer
    /// held (see `KEEP_ENDED`).
    #[allow(clippy::too_many_arguments)]
    pub fn edit_line(&mut self, time_ns: u64, line_id: u64, start: u64, removed: u64, inserted: &[GlyphRef], theme_id: u32, cursor_glyph: u64) -> Result<()> {
        let (_, span_id) = self.logical_span()?;
        if theme_id == 0 || theme_id >= self.book.next_theme || inserted.iter().any(|g| g.style.hyperlink_id >= self.book.next_link) {
            return Err(Error::InvalidArg);
        }
        let line = self.book.lines.get(&line_id).ok_or(Error::NotFound)?;
        let root = edit(line.root.as_ref(), start, removed, inserted, theme_id)?;
        let glyphs = root.as_ref().map_or(0, Tree::glyphs);
        if cursor_glyph != NO_CURSOR && cursor_glyph > glyphs {
            return Err(Error::InvalidArg);
        }
        let unchanged = removed == 0 && inserted.is_empty() && cursor_glyph == line.cursor_glyph && span_id == line.span_id;
        self.at(time_ns)?;
        if unchanged {
            return Ok(());
        }
        let line = self.book.lines.get_mut(&line_id).unwrap();
        (line.root, line.cursor_glyph, line.span_id) = (root, cursor_glyph, span_id);
        self.push_version(line_id, time_ns);
        Ok(())
    }

    /// The line's newest version stays a version of its own: a later change
    /// at the same moment makes a new version instead of replacing it. A
    /// host calls this before a change that overwrites what the version
    /// shows, such as a spinner's next step in the same read. (Amendment
    /// A18.)
    pub fn keep_line(&mut self, line_id: u64) -> Result<()> {
        self.book.lines.get_mut(&line_id).ok_or(Error::NotFound)?.kept = true;
        Ok(())
    }

    /// §7.1: the line ends, by a newline (1), the run's end (2), or a break
    /// the layout made (3). Its text stays as it is.
    pub fn end_line(&mut self, time_ns: u64, line_id: u64, ending: u8) -> Result<()> {
        let (_, span_id) = self.logical_span()?;
        if ending == ENDING_OPEN || ending > ENDING_LAYOUT_BREAK {
            return Err(Error::InvalidArg);
        }
        if !self.book.lines.contains_key(&line_id) {
            return Err(Error::NotFound);
        }
        self.at(time_ns)?;
        let line = self.book.lines.get_mut(&line_id).unwrap();
        if line.ending == ending && line.cursor_glyph == NO_CURSOR {
            return Ok(());
        }
        let was_open = line.ending == ENDING_OPEN;
        (line.ending, line.cursor_glyph, line.span_id) = (ending, NO_CURSOR, span_id);
        self.push_version(line_id, time_ns);
        if was_open {
            self.book.ended.push_back(line_id);
            while self.book.ended.len() > KEEP_ENDED {
                let oldest = *self.book.ended.front().unwrap();
                if self.book.lines.get(&oldest).is_some_and(|l| l.pending.is_some()) {
                    break;
                }
                self.book.ended.pop_front();
                self.book.lines.remove(&oldest);
            }
        }
        Ok(())
    }

    /// At the run's end every line still open ends with it (ending 2).
    pub(crate) fn end_open_lines(&mut self, time_ns: u64) {
        let mut open: Vec<u64> = self.book.lines.iter().filter(|(_, l)| l.ending == ENDING_OPEN).map(|(id, _)| *id).collect();
        open.sort_unstable();
        for id in open {
            let line = self.book.lines.get_mut(&id).unwrap();
            line.ending = ENDING_RUN_EOF;
            line.cursor_glyph = NO_CURSOR;
            self.push_version(id, time_ns);
            self.book.ended.push_back(id);
        }
    }

    /// Writes the versions held, and the hyperlinks registered, since the
    /// last flush. They are reachable once the next commit is written.
    pub fn flush_lines(&mut self) -> Result<()> {
        if !self.book.has_pending() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.book.pending);
        let (mut seen, mut leaves, mut nodes) = (HashSet::new(), Vec::new(), vec![Vec::new(); MAX_HEIGHT as usize + 1]);
        for p in &pending {
            if let Some(root) = &p.root {
                collect(root, &mut seen, &mut leaves, &mut nodes);
            }
        }
        let level = self.cfg.zstd_level;
        let mut bytes = Vec::new();
        let mut starts = Vec::with_capacity(leaves.len());
        for l in &leaves {
            starts.push(bytes.len() as u64);
            bytes.extend_from_slice(&l.text);
        }
        let text_at = if bytes.is_empty() { 0 } else { write_component(&mut self.io, &mut self.records, TEXT_BYTES, &bytes, level)? };
        let mut p = Packer { io: &mut self.io, records: &mut self.records, level, slab: Slab::default(), version_refs: vec![0; pending.len()], link_refs: Vec::new() };
        for (id, id_param, uri) in std::mem::take(&mut self.book.pending_links) {
            let mut e = Vec::new();
            encode_hyperlink(id, &id_param, &uri, &mut e);
            p.put(e, Item::Link(id))?;
        }
        for (l, start) in leaves.iter().zip(starts) {
            let mut e = Vec::new();
            encode_leaf(l, text_at, start, &mut e);
            p.put(e, Item::Leaf(l.clone()))?;
        }
        // Every entry names only records written before its own slab (§16.1),
        // so leaves close first, then each non-empty node height, then versions.
        p.close()?;
        for height in nodes.iter().skip(1) {
            if height.is_empty() {
                continue;
            }
            for n in height {
                let mut e = Vec::new();
                encode_node(n, &mut e);
                p.put(e, Item::Node(n.clone()))?;
            }
            p.close()?;
        }
        let mut versions = Vec::with_capacity(pending.len());
        for (i, mut item) in pending.into_iter().enumerate() {
            self.ordinal += 1;
            item.v.ordinal = self.ordinal;
            item.v.text_root = item.root.as_ref().map_or(0, Tree::slab_ref);
            let mut e = Vec::with_capacity(crate::text::LINE_VERSION_LEN);
            item.v.encode(&mut e);
            p.put(e, Item::Version(i))?;
            versions.push(item.v);
        }
        p.close()?;
        let (version_refs, link_refs) = (p.version_refs, p.link_refs);
        let end = self.committed_end;
        for (v, r) in versions.iter().zip(version_refs) {
            self.book.logical.insert(&self.io, end, Entry { key: (v.line_id, v.version), target: r, aux: v.observed_ns })?;
            self.book.text.insert(&self.io, end, Entry { key: (v.observed_ns, v.ordinal), target: r, aux: v.line_id })?;
        }
        for (id, r) in link_refs {
            self.catalog.insert(&self.io, end, Entry { key: (OBJECT_HYPERLINK, id as u64), target: r, aux: 0 })?;
        }
        self.book.lines.values_mut().for_each(|l| l.pending = None);
        while self.book.ended.len() > KEEP_ENDED {
            let id = self.book.ended.pop_front().unwrap();
            self.book.lines.remove(&id);
        }
        Ok(())
    }
}
