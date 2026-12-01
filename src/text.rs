//! §7: a logical line's text and the sidecar records that hold it.
//!
//! A line's text is an immutable balanced piece-tree: `TEXT_NODE`s over
//! `TEXT_LEAF`s, every leaf at the same depth. An edit builds a new tree
//! that shares every subtree the edit did not touch. Why: a line edited
//! thousands of times (a progress line rewritten after `\r`) then costs, per
//! version, the leaf that changed and the path above it, not the whole line.
//!
//! A leaf's bytes are rebuilt whole when an edit touches it. Why: a leaf is
//! at most 256 glyphs, and rebuilding it keeps leaves full, where splitting
//! it at every edit would leave a line typed one key at a time as hundreds
//! of one-glyph leaves.

#[cfg(target_has_atomic = "64")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_has_atomic = "64"))]
use std::sync::Mutex;
use std::sync::Arc;

use crate::style::Style;
use crate::wire::{put_u16, put_u32, put_u64, Reader};
use crate::{Error, Result};

pub const MAX_LEAF_GLYPHS: usize = 256;
pub const MAX_NODE_CHILDREN: usize = 128;
pub const MAX_HEIGHT: u8 = 16;

pub const TAG_LINE_VERSION: u8 = 1;
pub const TAG_TEXT_LEAF: u8 = 2;
pub const TAG_TEXT_NODE: u8 = 3;
pub const TAG_HYPERLINK: u8 = 4;

pub const LINE_VERSION_LEN: usize = 75;
pub const LEAF_HEADER_LEN: usize = 27;
pub const LEAF_GLYPH_LEN: usize = 27;
pub const NODE_HEADER_LEN: usize = 4;
pub const NODE_CHILD_LEN: usize = 24;

pub const SOURCE_PTY: u8 = 3;
pub const ENDING_OPEN: u8 = 0;
pub const ENDING_LAYOUT_BREAK: u8 = 3;
pub const ENDING_RUN_EOF: u8 = 2;
pub const NO_CURSOR: u64 = u64::MAX;

/// What a leaf keeps of a glyph beside its bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GlyphMeta {
    pub len: u16,
    pub width: u8,
    pub style: Style,
}

/// A glyph as the host gives it and a reader gets it back.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Glyph {
    pub text: Vec<u8>,
    pub width: u8,
    pub style: Style,
}

/// A glyph whose bytes are the caller's: what an edit takes, so that a line
/// of eighty glyphs is not eighty allocations on its way into a leaf.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GlyphRef<'a> {
    pub text: &'a [u8],
    pub width: u8,
    pub style: Style,
}

impl Glyph {
    pub fn as_ref(&self) -> GlyphRef<'_> {
        GlyphRef { text: &self.text, width: self.width, style: self.style }
    }
}

impl GlyphRef<'_> {
    /// §7.3: a glyph is some UTF-8, never none, and 0 to 2 columns wide.
    pub fn check(&self) -> Result<()> {
        if self.text.is_empty() || self.text.len() > u16::MAX as usize || self.width > 2 || std::str::from_utf8(self.text).is_err() {
            return Err(Error::InvalidArg);
        }
        self.style.check().map_err(|_| Error::InvalidArg)
    }
}

// The recording format uses 64-bit offsets even on targets without AtomicU64.
#[cfg(target_has_atomic = "64")]
type SlabOffset = AtomicU64;
#[cfg(not(target_has_atomic = "64"))]
type SlabOffset = Mutex<u64>;

pub(crate) struct SlabRef(SlabOffset);

impl SlabRef {
    fn new() -> Self {
        Self(SlabOffset::new(0))
    }

    fn load(&self) -> u64 {
        #[cfg(target_has_atomic = "64")]
        { self.0.load(Ordering::Relaxed) }
        #[cfg(not(target_has_atomic = "64"))]
        { *self.0.lock().unwrap() }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn store(&self, offset: u64) {
        #[cfg(target_has_atomic = "64")]
        self.0.store(offset, Ordering::Relaxed);
        #[cfg(not(target_has_atomic = "64"))]
        { *self.0.lock().unwrap() = offset; }
    }
}

pub struct Leaf {
    pub text: Vec<u8>,
    pub glyphs: Vec<GlyphMeta>,
    pub theme_id: u32,
    /// Where it was written; 0 until then.
    pub(crate) slab_ref: SlabRef,
}

pub struct Node {
    pub height: u8,
    pub children: Vec<Tree>,
    pub bytes: u64,
    pub glyphs: u64,
    pub(crate) slab_ref: SlabRef,
}

#[derive(Clone)]
pub enum Tree {
    Leaf(Arc<Leaf>),
    Node(Arc<Node>),
}

impl Tree {
    pub fn glyphs(&self) -> u64 {
        match self {
            Tree::Leaf(l) => l.glyphs.len() as u64,
            Tree::Node(n) => n.glyphs,
        }
    }

    pub fn bytes(&self) -> u64 {
        match self {
            Tree::Leaf(l) => l.text.len() as u64,
            Tree::Node(n) => n.bytes,
        }
    }

    /// 0 for a leaf: §7.3 gives height 1 to a node over leaves.
    pub fn height(&self) -> u8 {
        match self {
            Tree::Leaf(_) => 0,
            Tree::Node(n) => n.height,
        }
    }

    pub fn slab_ref(&self) -> u64 {
        match self {
            Tree::Leaf(l) => l.slab_ref.load(),
            Tree::Node(n) => n.slab_ref.load(),
        }
    }
}

/// Glyphs on their way into leaves: bytes and metadata, with a theme.
struct Run<'a> {
    theme: u32,
    glyphs: Vec<(GlyphMeta, &'a [u8])>,
}

fn pack(runs: Vec<Run>) -> Vec<Tree> {
    let mut out = Vec::new();
    // Neighbouring runs with one theme share leaves.
    let mut merged: Vec<Run> = Vec::new();
    for run in runs.into_iter().filter(|r| !r.glyphs.is_empty()) {
        match merged.last_mut() {
            Some(last) if last.theme == run.theme => last.glyphs.extend(run.glyphs),
            _ => merged.push(run),
        }
    }
    for run in merged {
        // Evenly sized leaves, none over the limit.
        let count = run.glyphs.len().div_ceil(MAX_LEAF_GLYPHS);
        let size = run.glyphs.len().div_ceil(count);
        for chunk in run.glyphs.chunks(size) {
            let mut text = Vec::new();
            chunk.iter().for_each(|(_, b)| text.extend_from_slice(b));
            let glyphs = chunk.iter().map(|(m, _)| *m).collect();
            out.push(Tree::Leaf(Arc::new(Leaf { text, glyphs, theme_id: run.theme, slab_ref: SlabRef::new() })));
        }
    }
    out
}

fn leaf_runs(l: &Leaf, from: usize, to: usize) -> Run<'_> {
    let mut at: usize = l.glyphs[..from].iter().map(|g| g.len as usize).sum();
    let mut glyphs = Vec::with_capacity(to - from);
    for g in &l.glyphs[from..to] {
        glyphs.push((*g, &l.text[at..at + g.len as usize]));
        at += g.len as usize;
    }
    Run { theme: l.theme_id, glyphs }
}

fn node(height: u8, children: Vec<Tree>) -> Tree {
    let (bytes, glyphs) = children.iter().fold((0, 0), |(b, g), c| (b + c.bytes(), g + c.glyphs()));
    Tree::Node(Arc::new(Node { height, children, bytes, glyphs, slab_ref: SlabRef::new() }))
}

/// Nodes of `height` over `children`, as few as the fan-out allows and
/// evenly filled.
fn chunk(children: Vec<Tree>, height: u8) -> Vec<Tree> {
    if children.is_empty() {
        return Vec::new();
    }
    let count = children.len().div_ceil(MAX_NODE_CHILDREN);
    let size = children.len().div_ceil(count);
    children.chunks(size).map(|c| node(height, c.to_vec())).collect()
}

/// Replaces glyphs `start..end` of `t` with `ins`; returns the trees of the
/// same height that take its place (none, one, or more after a split).
fn replace(t: &Tree, start: u64, end: u64, ins: &[GlyphRef], theme: u32) -> Vec<Tree> {
    match t {
        Tree::Leaf(l) => {
            let new = Run { theme, glyphs: ins.iter().map(|g| (GlyphMeta { len: g.text.len() as u16, width: g.width, style: g.style }, g.text)).collect() };
            pack(vec![leaf_runs(l, 0, start as usize), new, leaf_runs(l, end as usize, l.glyphs.len())])
        }
        Tree::Node(n) => {
            let mut out = Vec::with_capacity(n.children.len() + 2);
            let (mut pos, mut placed) = (0, false);
            for child in &n.children {
                let (cs, ce) = (pos, pos + child.glyphs());
                pos = ce;
                // An insertion goes into the first child it touches; a
                // removal touches every child it overlaps.
                let touches = if start == end { !placed && (cs..=ce).contains(&start) } else { ce > start && cs < end };
                if !touches {
                    out.push(child.clone());
                    continue;
                }
                let give = if placed { &[][..] } else { ins };
                placed = true;
                out.extend(replace(child, start.max(cs) - cs, end.min(ce) - cs, give, theme));
            }
            chunk(out, n.height)
        }
    }
}

/// One tree over `level`, all of one height; `None` when it is empty.
fn build_up(mut level: Vec<Tree>) -> Result<Option<Tree>> {
    while level.len() > 1 {
        let height = level[0].height() + 1;
        level = chunk(level, height);
    }
    let Some(mut root) = level.pop() else { return Ok(None) };
    // A root over a single child is that child.
    while let Tree::Node(n) = &root {
        if n.children.len() != 1 {
            break;
        }
        root = n.children[0].clone();
    }
    if root.height() > MAX_HEIGHT {
        return Err(Error::BudgetExceeded);
    }
    Ok(Some(root))
}

/// §7.1: the text of a line after removing `removed` glyphs at `start` and
/// putting `inserted` there, as a new tree sharing what did not change.
pub fn edit(root: Option<&Tree>, start: u64, removed: u64, inserted: &[GlyphRef], theme: u32) -> Result<Option<Tree>> {
    inserted.iter().try_for_each(GlyphRef::check)?;
    let len = root.map_or(0, Tree::glyphs);
    let end = start.checked_add(removed).ok_or(Error::InvalidArg)?;
    if end > len {
        return Err(Error::InvalidArg);
    }
    if removed == 0 && inserted.is_empty() {
        return Ok(root.cloned()); // the text is as it was: a cursor move
    }
    match root {
        None => build_up(pack(vec![Run { theme, glyphs: inserted.iter().map(|g| (GlyphMeta { len: g.text.len() as u16, width: g.width, style: g.style }, g.text)).collect() }])),
        Some(t) => build_up(replace(t, start, end, inserted, theme)),
    }
}

// ---- the records -------------------------------------------------------

/// §7.3 `LINE_VERSION`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LineVersion {
    pub line_id: u64,
    pub version: u64,
    pub run_id: u64,
    pub span_id: u64,
    pub first_ns: u64,
    pub observed_ns: u64,
    pub ordinal: u64,
    pub source: u8,
    pub ending: u8,
    pub cursor_glyph: u64,
    pub text_root: u64,
}

impl LineVersion {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(TAG_LINE_VERSION);
        for v in [self.line_id, self.version, self.run_id, self.span_id, self.first_ns, self.observed_ns, self.ordinal] {
            put_u64(out, v);
        }
        out.push(self.source);
        out.push(self.ending);
        put_u64(out, self.cursor_glyph);
        put_u64(out, self.text_root);
    }

    fn decode(r: &mut Reader) -> Result<LineVersion> {
        let v = LineVersion {
            line_id: r.u64()?,
            version: r.u64()?,
            run_id: r.u64()?,
            span_id: r.u64()?,
            first_ns: r.u64()?,
            observed_ns: r.u64()?,
            ordinal: r.u64()?,
            source: r.u8()?,
            ending: r.u8()?,
            cursor_glyph: r.u64()?,
            text_root: r.u64()?,
        };
        if v.line_id == 0 || v.source > SOURCE_PTY || v.ending > ENDING_LAYOUT_BREAK || v.observed_ns < v.first_ns {
            return Err(Error::Corrupt);
        }
        Ok(v)
    }
}

/// A `TEXT_LEAF` as read back: where its bytes are, and its glyphs.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LeafRecord {
    pub text_component: u64,
    pub byte_offset: u64,
    pub byte_length: u32,
    pub theme_id: u32,
    pub glyphs: Vec<GlyphMeta>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NodeRecord {
    pub height: u8,
    /// `(child_ref, subtree_bytes, subtree_glyphs)`.
    pub children: Vec<(u64, u64, u64)>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Entry {
    Version(LineVersion),
    Leaf(LeafRecord),
    Node(NodeRecord),
    Hyperlink { id: u32, id_param: Vec<u8>, uri: Vec<u8> },
}

pub fn encode_leaf(l: &Leaf, text_component: u64, byte_offset: u64, out: &mut Vec<u8>) {
    out.push(TAG_TEXT_LEAF);
    put_u64(out, text_component);
    put_u64(out, byte_offset);
    put_u32(out, l.text.len() as u32);
    put_u32(out, l.theme_id);
    put_u16(out, l.glyphs.len() as u16);
    for g in &l.glyphs {
        put_u16(out, g.len);
        out.push(g.width);
        g.style.put(out);
    }
}

pub fn encode_node(n: &Node, out: &mut Vec<u8>) {
    out.push(TAG_TEXT_NODE);
    out.push(n.height);
    put_u16(out, n.children.len() as u16);
    for c in &n.children {
        put_u64(out, c.slab_ref());
        put_u64(out, c.bytes());
        put_u64(out, c.glyphs());
    }
}

pub fn encode_hyperlink(id: u32, id_param: &[u8], uri: &[u8], out: &mut Vec<u8>) {
    out.push(TAG_HYPERLINK);
    put_u32(out, id);
    crate::wire::put_blob(out, id_param);
    crate::wire::put_blob(out, uri);
}

/// The entry at byte `at` of a slab. `slab_offset` is where the slab is in
/// the file: everything an entry names lies before it (§16.1).
pub fn decode_entry(slab: &[u8], at: usize, slab_offset: u64) -> Result<Entry> {
    let mut r = Reader::new(slab.get(at..).ok_or(Error::Corrupt)?);
    let behind = |o: u64| (crate::record::FILE_HEADER_LEN..slab_offset).contains(&o);
    let entry = match r.u8()? {
        TAG_LINE_VERSION => {
            let v = LineVersion::decode(&mut r)?;
            if v.text_root != 0 && !behind(v.text_root >> 16) {
                return Err(Error::Corrupt);
            }
            Entry::Version(v)
        }
        TAG_TEXT_LEAF => {
            let (text_component, byte_offset, byte_length, theme_id, count) = (r.u64()?, r.u64()?, r.u32()?, r.u32()?, r.u16()? as usize);
            if !(1..=MAX_LEAF_GLYPHS).contains(&count) || !behind(text_component) || theme_id == 0 {
                return Err(Error::Corrupt);
            }
            let mut glyphs = Vec::with_capacity(count);
            let mut sum = 0u64;
            for _ in 0..count {
                let g = GlyphMeta { len: r.u16()?, width: r.u8()?, style: Style::get(&mut r)? };
                if g.len == 0 || g.width > 2 {
                    return Err(Error::Corrupt);
                }
                sum += g.len as u64;
                glyphs.push(g);
            }
            if sum != byte_length as u64 {
                return Err(Error::Corrupt);
            }
            Entry::Leaf(LeafRecord { text_component, byte_offset, byte_length, theme_id, glyphs })
        }
        TAG_TEXT_NODE => {
            let (height, count) = (r.u8()?, r.u16()? as usize);
            if !(1..=MAX_HEIGHT).contains(&height) || !(1..=MAX_NODE_CHILDREN).contains(&count) {
                return Err(Error::Corrupt);
            }
            let mut children = Vec::with_capacity(count);
            for _ in 0..count {
                let c = (r.u64()?, r.u64()?, r.u64()?);
                if !behind(c.0 >> 16) {
                    return Err(Error::Corrupt);
                }
                children.push(c);
            }
            Entry::Node(NodeRecord { height, children })
        }
        TAG_HYPERLINK => {
            let id = r.u32()?;
            let (id_param, uri) = (r.blob()?.to_vec(), r.blob()?.to_vec());
            if id == 0 || id_param.len() > 1024 || uri.len() > 16384 {
                return Err(Error::Corrupt);
            }
            Entry::Hyperlink { id, id_param, uri }
        }
        _ => return Err(Error::Corrupt),
    };
    Ok(entry)
}

/// §8.2: where each visual row of a line starts at `width` columns. Glyphs
/// wrap greedily by width; one wider than the row has a row to itself.
pub fn row_starts(glyphs: &[GlyphMeta], width: u32) -> Vec<u64> {
    let mut starts = vec![0];
    let mut col = 0u32;
    for (i, g) in glyphs.iter().enumerate() {
        let w = g.width as u32;
        if w == 0 {
            continue;
        }
        if col > 0 && col + w > width {
            starts.push(i as u64);
            col = 0;
        }
        col += w;
    }
    starts
}
