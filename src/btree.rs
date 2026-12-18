//! §13: the four indexes, as copy-on-write B-trees.
//!
//! An archive is only ever appended to, so an index cannot be changed in
//! place. A change writes a new leaf, a new copy of each node above it, and
//! a new root; every node it did not touch is shared with the tree before.
//! The commit record names the new roots. Two things follow: a reader
//! holding an old root still sees the tree as it was, and a crash before the
//! commit leaves the old tree whole.
//!
//! A node is a list of entries in key order. In a leaf an entry is the
//! thing indexed. In a node above, an entry is a child: the largest key
//! under it, and where the child is.

use crate::io::Storage;
use crate::record::{read_record, RecordWriter, FILE_HEADER_LEN, KIND_INDEX_NODE};
use crate::wire::{put_u16, put_u32, put_u64, Reader};
use crate::{Error, Result};

// Catalog object kinds (§13.2).
pub const OBJECT_RUN: u64 = 1;
pub const OBJECT_SPAN: u64 = 2;
pub const OBJECT_HYPERLINK: u64 = 3;

pub const TREE_CATALOG: u8 = 1;
pub const TREE_SPATIAL_TIMELINE: u8 = 2;
pub const TREE_LOGICAL_LINES: u8 = 3;
pub const TREE_TEXT_TIMELINE: u8 = 4;

/// §16.2: the most entries a node holds, and the most levels above a leaf.
pub const FANOUT: usize = 128;
/// A logical leaf covers up to one block of ordered changes.
pub const LOGICAL_FANOUT: usize = crate::logical::ITEMS;

fn capacity(kind: u8, level: u8) -> usize {
    if logical_leaf(kind, level) { LOGICAL_FANOUT } else { FANOUT }
}
pub const MAX_LEVEL: u8 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    pub key: (u64, u64),
    pub target: u64,
    pub aux: u64,
}

fn logical_leaf(kind: u8, level: u8) -> bool {
    level == 0 && matches!(kind, TREE_LOGICAL_LINES | TREE_TEXT_TIMELINE)
}

fn encode(kind: u8, level: u8, entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + 32 * entries.len());
    out.push(kind);
    out.push(level);
    put_u16(&mut out, entries.len() as u16);
    let packed = logical_leaf(kind, level);
    put_u32(&mut out, u32::from(packed));
    if packed {
        let fields: [fn(&Entry) -> u64; 4] = [|e| e.key.0, |e| e.key.1, |e| e.target, |e| e.aux];
        for field in fields {
            crate::runs::put(&mut out, entries.iter().map(field));
        }
        return out;
    }
    for e in entries {
        [e.key.0, e.key.1, e.target, e.aux].iter().for_each(|v| put_u64(&mut out, *v));
    }
    out
}

/// Reads the node at `offset` and checks it (§16.2). `end` is the offset of
/// whatever named it: a node only ever points backward. `level`, when
/// given, is the level it must have: one below the node that named it.
fn read_node(io: &dyn Storage, offset: u64, end: u64, kind: u8, level: Option<u8>) -> Result<(u8, Vec<Entry>)> {
    let (header, payload) = read_record(io, offset, end)?;
    let mut r = Reader::new(&payload);
    let (tree, lvl, count, reserved) = (r.u8()?, r.u8()?, r.u16()? as usize, r.u32()?);
    let packed = logical_leaf(kind, lvl);
    let shape_ok = header.kind == KIND_INDEX_NODE
        && tree == kind
        && lvl <= MAX_LEVEL
        && level.is_none_or(|want| want == lvl)
        && (1..=capacity(kind, lvl)).contains(&count)
        && reserved == u32::from(packed)
        && (packed || r.remaining() == 32 * count);
    if !shape_ok {
        return Err(Error::Corrupt);
    }
    let mut entries = Vec::with_capacity(count);
    let columns = if packed {
        let mut column = || crate::runs::read(&mut r, count);
        Some([column()?, column()?, column()?, column()?])
    } else {
        None
    };
    for i in 0..count {
        let e = if let Some([a, b, targets, aux]) = &columns {
            Entry { key: (a[i], b[i]), target: targets[i], aux: aux[i] }
        } else {
            Entry { key: (r.u64()?, r.u64()?), target: r.u64()?, aux: r.u64()? }
        };
        let child_ok = lvl == 0 || ((FILE_HEADER_LEN..offset).contains(&e.target) && e.aux == 0);
        if entries.last().is_some_and(|l: &Entry| e.key <= l.key) || !child_ok {
            return Err(Error::Corrupt);
        }
        entries.push(e);
    }
    r.finish()?;
    Ok((lvl, entries))
}

/// A child read through its parent: at the level below, and ending on the
/// key the parent says is its largest.
fn read_child(io: &dyn Storage, parent_offset: u64, parent_level: u8, child: &Entry, kind: u8) -> Result<Vec<Entry>> {
    let (_, entries) = read_node(io, child.target, parent_offset, kind, Some(parent_level - 1))?;
    if entries.last().map(|e| e.key) != Some(child.key) {
        return Err(Error::Corrupt);
    }
    Ok(entries)
}

/// A tree as a reader sees it: one root, never changing. A root of 0 is a
/// tree with nothing in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tree {
    pub kind: u8,
    pub root: u64,
}

#[derive(Default)]
pub(crate) struct LeafCache {
    root: u64,
    lower: (u64,u64),
    upper: (u64,u64),
    entries: Vec<Entry>,
}

impl Tree {
    /// Cache a logical leaf for adjacent seeks. Its upper bound is the
    /// last key unless the search followed the rightmost path.
    pub(crate) fn line_floor(&self, io: &dyn Storage, end: u64, key: (u64,u64), cache: &mut LeafCache) -> Result<Option<Entry>> {
        if self.root == 0 { return Ok(None); }
        if cache.root != self.root || key < cache.lower || key > cache.upper {
            let (mut level, mut entries) = read_node(io, self.root, end, self.kind, None)?;
            let mut offset = self.root;
            let mut last = true;
            while level != 0 {
                let i = entries.partition_point(|e| e.key < key).min(entries.len() - 1);
                last &= i + 1 == entries.len();
                let child = entries[i];
                entries = read_child(io, offset, level, &child, self.kind)?;
                level -= 1;
                offset = child.target;
            }
            if entries[0].key > key {
                return self.floor(io, end, key);
            }
            let upper = if last { (u64::MAX, u64::MAX) } else { entries[entries.len()-1].key };
            *cache = LeafCache { root: self.root, lower: entries[0].key, upper, entries };
        }
        let i = cache.entries.partition_point(|e| e.key <= key);
        Ok(i.checked_sub(1).map(|i| cache.entries[i]))
    }

    /// The entry with the greatest key that is not above `key` (§13.3, the
    /// floor lookup). `end` is where trusted bytes stop.
    pub fn floor(&self, io: &dyn Storage, end: u64, key: (u64, u64)) -> Result<Option<Entry>> {
        if self.root == 0 {
            return Ok(None);
        }
        let (level, entries) = read_node(io, self.root, end, self.kind, None)?;
        self.floor_in(io, self.root, level, &entries, key)
    }

    fn floor_in(&self, io: &dyn Storage, at: u64, level: u8, entries: &[Entry], key: (u64, u64)) -> Result<Option<Entry>> {
        if level == 0 {
            let above = entries.partition_point(|e| e.key <= key);
            return Ok(above.checked_sub(1).map(|i| entries[i]));
        }
        // The first child that reaches `key` may hold the answer. If it
        // holds nothing that low, the answer is the last entry under the
        // child before it.
        let j = entries.partition_point(|e| e.key < key);
        if let Some(child) = entries.get(j) {
            let kids = read_child(io, at, level, child, self.kind)?;
            if let Some(found) = self.floor_in(io, child.target, level - 1, &kids, key)? {
                return Ok(Some(found));
            }
        }
        let Some(mut child) = j.checked_sub(1).map(|i| entries[i]) else { return Ok(None) };
        let (mut at, mut level) = (at, level);
        loop {
            let kids = read_child(io, at, level, &child, self.kind)?;
            (at, level) = (child.target, level - 1);
            child = *kids.last().ok_or(Error::Corrupt)?;
            if level == 0 {
                return Ok(Some(child));
            }
        }
    }

    pub fn get(&self, io: &dyn Storage, end: u64, key: (u64, u64)) -> Result<Option<Entry>> {
        Ok(self.floor(io, end, key)?.filter(|e| e.key == key))
    }

    /// Every entry from the first at or above `from`, in key order, until
    /// `each` returns false.
    pub fn scan(&self, io: &dyn Storage, end: u64, from: (u64, u64), each: &mut dyn FnMut(&Entry) -> bool) -> Result<()> {
        if self.root == 0 {
            return Ok(());
        }
        let (level, entries) = read_node(io, self.root, end, self.kind, None)?;
        self.scan_in(io, self.root, level, &entries, from, each).map(|_| ())
    }

    /// False when `each` asked to stop.
    fn scan_in(&self, io: &dyn Storage, at: u64, level: u8, entries: &[Entry], from: (u64, u64), each: &mut dyn FnMut(&Entry) -> bool) -> Result<bool> {
        let start = entries.partition_point(|e| e.key < from);
        for e in &entries[start..] {
            let go_on = if level == 0 {
                each(e)
            } else {
                let kids = read_child(io, at, level, e, self.kind)?;
                self.scan_in(io, e.target, level - 1, &kids, from, each)?
            };
            if !go_on {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// A node being changed. Its children are on disk until they are needed.
struct Node {
    level: u8,
    entries: Vec<Entry>,
    /// For a node above the leaves, one per entry: the child, once loaded.
    kids: Vec<Option<Box<Node>>>,
    /// Where the node is, while it is unchanged.
    offset: u64,
    dirty: bool,
}

impl Node {
    fn leaf() -> Node {
        Node { level: 0, entries: Vec::new(), kids: Vec::new(), offset: 0, dirty: true }
    }

    fn load(io: &dyn Storage, offset: u64, end: u64, kind: u8, level: Option<u8>) -> Result<Node> {
        let (level, entries) = read_node(io, offset, end, kind, level)?;
        let kids = if level == 0 { Vec::new() } else { entries.iter().map(|_| None).collect() };
        Ok(Node { level, entries, kids, offset, dirty: false })
    }

    /// Puts `e` in, over an entry of the same key if there is one. Returns
    /// the right half when the node had to split. Sequential appends split at
    /// capacity so finished left nodes stay full instead of half empty.
    fn insert(&mut self, io: &dyn Storage, end: u64, kind: u8, e: Entry) -> Result<Option<Node>> {
        let at_tail;
        if self.level == 0 {
            match self.entries.binary_search_by_key(&e.key, |x| x.key) {
                Ok(i) => {
                    self.entries[i] = e;
                    at_tail = false;
                }
                Err(i) => {
                    at_tail = i == self.entries.len();
                    self.entries.insert(i, e);
                }
            }
        } else {
            // The child that reaches the key, or the last one for a key
            // beyond them all.
            let j = self.entries.partition_point(|x| x.key < e.key).min(self.entries.len() - 1);
            at_tail = j + 1 == self.entries.len() && e.key > self.entries[j].key;
            if self.kids[j].is_none() {
                let child = self.entries[j];
                // A node that came from disk bounds its children; one made
                // in memory by a split is bounded by the committed end.
                let bound = if self.offset != 0 { self.offset } else { end };
                let node = Node::load(io, child.target, bound, kind, Some(self.level - 1))?;
                if node.entries.last().map(|x| x.key) != Some(child.key) {
                    return Err(Error::Corrupt);
                }
                self.kids[j] = Some(Box::new(node));
            }
            let kid = self.kids[j].as_mut().unwrap();
            let split = kid.insert(io, end, kind, e)?;
            self.entries[j].key = kid.entries.last().unwrap().key;
            if let Some(right) = split {
                let entry = Entry { key: right.entries.last().unwrap().key, target: 0, aux: 0 };
                self.entries.insert(j + 1, entry);
                self.kids.insert(j + 1, Some(Box::new(right)));
            }
        }
        self.dirty = true;
        let limit = capacity(kind, self.level);
        if self.entries.len() <= limit {
            return Ok(None);
        }
        let half = if at_tail { limit } else { self.entries.len() / 2 };
        let kids = if self.level == 0 { Vec::new() } else { self.kids.split_off(half) };
        Ok(Some(Node { level: self.level, entries: self.entries.split_off(half), kids, offset: 0, dirty: true }))
    }

    /// Writes this node and every changed node under it, children first so
    /// each is behind the node that names it (§12.4). Returns its offset.
    fn write(&mut self, io: &mut dyn Storage, records: &mut RecordWriter, kind: u8) -> Result<u64> {
        for (entry, kid) in self.entries.iter_mut().zip(&mut self.kids) {
            if let Some(kid) = kid {
                entry.target = kid.write(io, records, kind)?;
            }
        }
        if self.dirty {
            self.offset = records.append(io, KIND_INDEX_NODE, &encode(kind, self.level, &self.entries))?;
            self.dirty = false;
        }
        Ok(self.offset)
    }
}

/// A tree being changed. Changes stay in memory until `flush`.
pub struct TreeWriter {
    kind: u8,
    root_offset: u64,
    root: Option<Node>,
}

impl TreeWriter {
    /// `root` is the tree's root in the last commit, or 0 for a new tree.
    pub fn open(kind: u8, root: u64) -> TreeWriter {
        TreeWriter { kind, root_offset: root, root: None }
    }

    /// `end` is the committed end of the file: nodes are read from before it.
    pub fn insert(&mut self, io: &dyn Storage, end: u64, e: Entry) -> Result<()> {
        if self.root.is_none() {
            self.root = Some(match self.root_offset {
                0 => Node::leaf(),
                at => Node::load(io, at, end, self.kind, None)?,
            });
        }
        let root = self.root.as_mut().unwrap();
        if let Some(right) = root.insert(io, end, self.kind, e)? {
            if root.level == MAX_LEVEL {
                return Err(Error::Unsupported);
            }
            let left = std::mem::replace(root, Node::leaf());
            let key = |n: &Node| n.entries.last().unwrap().key;
            let entries = vec![Entry { key: key(&left), target: 0, aux: 0 }, Entry { key: key(&right), target: 0, aux: 0 }];
            *root = Node { level: left.level + 1, entries, kids: vec![Some(Box::new(left)), Some(Box::new(right))], offset: 0, dirty: true };
        }
        Ok(())
    }

    /// Writes changed nodes and returns the candidate root offset for the
    /// commit. Call `settle` once the commit record itself succeeds so a
    /// transient I/O error never leaves `root_offset` past `committed_end`.
    pub fn flush(&mut self, io: &mut dyn Storage, records: &mut RecordWriter) -> Result<u64> {
        if let Some(root) = self.root.as_mut() {
            if !root.entries.is_empty() {
                return root.write(io, records, self.kind);
            }
        }
        Ok(self.root_offset)
    }

    pub fn settle(&mut self, root_offset: u64) {
        self.root_offset = root_offset;
        self.root = None;
    }

    pub fn tree(&self) -> Tree {
        Tree { kind: self.kind, root: self.root_offset }
    }
}
