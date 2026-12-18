//! SPEC.md §13 and §16.2: the indexes as copy-on-write B-trees.

use th::btree::{Entry, Tree, TreeWriter, FANOUT, LOGICAL_FANOUT, TREE_CATALOG, TREE_TEXT_TIMELINE};
use th::io::{MemStorage, Storage};
use th::record::{read_record, write_file_header, RecordWriter, KIND_INDEX_NODE};
use th::Error;

fn fresh() -> (MemStorage, RecordWriter) {
    let mut io = MemStorage::default();
    write_file_header(&mut io, &[7; 16]).unwrap();
    (io, RecordWriter::new(1))
}

fn entry(k: u64) -> Entry {
    Entry { key: (k / 7, k), target: 1000 + k, aux: k * 2 }
}

fn all(io: &MemStorage, tree: Tree) -> Vec<Entry> {
    let mut out = Vec::new();
    tree.scan(io, io.size().unwrap(), (0, 0), &mut |e| {
        out.push(*e);
        true
    })
    .unwrap();
    out
}

/// Every node of the tree: its level and how many entries it holds.
fn shape(io: &MemStorage, at: u64, out: &mut Vec<(u8, usize)>) {
    let (_, payload) = read_record(io, at, io.size().unwrap()).unwrap();
    let (level, count) = (payload[1], u16::from_le_bytes([payload[2], payload[3]]) as usize);
    out.push((level, count));
    if level > 0 {
        for e in payload[8..].chunks(32) {
            shape(io, u64::from_le_bytes(e[16..24].try_into().unwrap()), out);
        }
    }
}

/// A timeline: keys only ever grow, a little is added before each commit.
#[test]
fn appends_in_order_across_many_commits() {
    let (mut io, mut records) = fresh();
    let mut w = TreeWriter::open(TREE_TEXT_TIMELINE, 0);
    assert_eq!(w.tree().floor(&io, io.size().unwrap(), (9, 9)).unwrap(), None, "an empty tree");
    for k in 0..10_000u64 {
        let end = io.size().unwrap();
        w.insert(&io, end, entry(2 * k)).unwrap(); // even keys only
        if k % 100 == 99 {
            let root = w.flush(&mut io, &mut records).unwrap();
            w.settle(root);
        }
    }
    let tree = Tree { kind: TREE_TEXT_TIMELINE, root: w.flush(&mut io, &mut records).unwrap() };
    let end = io.size().unwrap();
    assert_eq!(all(&io, tree), (0..10_000).map(|k| entry(2 * k)).collect::<Vec<_>>());
    for k in [0u64, 1, 127, 128, 129, 5000, 9999] {
        assert_eq!(tree.get(&io, end, entry(2 * k).key).unwrap(), Some(entry(2 * k)));
        // An odd key is not there; the floor is the even key below it.
        let odd = entry(2 * k + 1).key;
        assert_eq!(tree.get(&io, end, odd).unwrap(), None);
        assert_eq!(tree.floor(&io, end, odd).unwrap(), Some(entry(2 * k)));
    }
    assert_eq!(tree.floor(&io, end, (u64::MAX, u64::MAX)).unwrap(), Some(entry(19_998)));
    // Only logical leaves use the larger capacity for runs.
    let mut nodes = Vec::new();
    shape(&io, tree.root, &mut nodes);
    for (level, count) in &nodes {
        let limit = if *level == 0 { LOGICAL_FANOUT } else { FANOUT };
        assert!((1..=limit).contains(count));
    }
    assert_eq!(nodes[1].1, LOGICAL_FANOUT);
    assert_eq!(nodes[0].0, 1, "sequential appends keep completed leaves full");
}

/// A catalog: keys arrive in any order, and one key is written again.
#[test]
fn inserts_in_any_order_and_replaces() {
    let (mut io, mut records) = fresh();
    let mut w = TreeWriter::open(TREE_CATALOG, 0);
    let n = 3000u64;
    for i in 0..n {
        let k = (i * 1009) % n; // every key once, scattered
        let end = io.size().unwrap();
        w.insert(&io, end, entry(k)).unwrap();
        if i % 250 == 249 {
            let root = w.flush(&mut io, &mut records).unwrap();
            w.settle(root);
        }
    }
    let root = w.flush(&mut io, &mut records).unwrap();
    let tree = Tree { kind: TREE_CATALOG, root };
    assert_eq!(all(&io, tree), (0..n).map(entry).collect::<Vec<_>>());
    assert_eq!(tree.floor(&io, io.size().unwrap(), (0, 0)).unwrap(), Some(entry(0)));

    let mut seen = Vec::new();
    tree.scan(&io, io.size().unwrap(), entry(1500).key, &mut |e| {
        seen.push(e.key.1);
        seen.len() < 3
    })
    .unwrap();
    assert_eq!(seen, [1500, 1501, 1502]);

    // A key written again takes the new value, and the tree before the
    // change is still whole: a reader on the old root sees the old value.
    let end = io.size().unwrap();
    let updated = Entry { target: 42, ..entry(777) };
    w.insert(&io, end, updated).unwrap();
    let new_root = w.flush(&mut io, &mut records).unwrap();
    let end = io.size().unwrap();
    assert_ne!(new_root, root);
    assert_eq!(Tree { kind: TREE_CATALOG, root: new_root }.get(&io, end, entry(777).key).unwrap(), Some(updated));
    assert_eq!(tree.get(&io, end, entry(777).key).unwrap(), Some(entry(777)));
    assert_eq!(all(&io, Tree { kind: TREE_CATALOG, root: new_root }).len() as u64, n);
    // A flush with nothing changed writes nothing.
    assert_eq!((w.flush(&mut io, &mut records).unwrap(), io.size().unwrap()), (new_root, end));
}

#[test]
fn a_forged_node_is_refused() {
    let (mut io, mut records) = fresh();
    let node = |kind: u8, level: u8, entries: &[(u64, u64, u64)]| {
        let mut out = vec![kind, level];
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for (key, target, aux) in entries {
            for v in [0, *key, *target, *aux] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    };
    let leaf = records.append(&mut io, KIND_INDEX_NODE, &node(TREE_CATALOG, 0, &[(1, 10, 0), (5, 50, 0)])).unwrap();
    let many: Vec<_> = (0..129).map(|k| (k, k, 0)).collect();
    let forged = [
        node(TREE_CATALOG, 0, &[(5, 50, 0), (1, 10, 0)]),  // keys out of order
        node(TREE_CATALOG, 0, &[(5, 50, 0), (5, 51, 0)]),  // a key twice
        node(TREE_CATALOG, 0, &[]),                        // empty
        node(TREE_CATALOG, 0, &many),                      // over 128 entries
        node(TREE_CATALOG, 17, &[(5, leaf, 0)]),           // too tall
        node(TREE_TEXT_TIMELINE, 0, &[(1, 10, 0)]),        // another tree's node
        node(TREE_CATALOG, 1, &[(5, 1 << 40, 0)]),         // a child ahead of its parent
        node(TREE_CATALOG, 2, &[(5, leaf, 0)]),            // a child at the wrong level
        node(TREE_CATALOG, 1, &[(9, leaf, 0)]),            // a child that does not end on its key
    ];
    for (i, body) in forged.iter().enumerate() {
        let root = records.append(&mut io, KIND_INDEX_NODE, body).unwrap();
        let tree = Tree { kind: TREE_CATALOG, root };
        assert_eq!(tree.floor(&io, io.size().unwrap(), (0, 5)), Err(Error::Corrupt), "forgery {i}");
    }
    let root = records.append(&mut io, KIND_INDEX_NODE, &node(TREE_CATALOG, 1, &[(5, leaf, 0)])).unwrap();
    let tree = Tree { kind: TREE_CATALOG, root };
    assert_eq!(tree.floor(&io, io.size().unwrap(), (0, 4)).unwrap().map(|e| e.target), Some(10));
}
