//! Write independent, bounded blocks. A reference names the component
//! and the slot in its decoded sequence, so lookup never scans older blocks.
use crate::component::{write_component, PAGE_SIZE, SIDECAR_SLAB, TEXT_BYTES};
use crate::io::Storage;
use crate::logical::*;
use crate::record::RecordWriter;
use crate::runs;
use crate::style::Style;
use crate::text::{Leaf, LineVersion, Node, Tree};
use crate::wire::{put_blob, put_u32, put_varint};
use crate::{Error, Result};
use std::sync::Arc;

pub(crate) struct Blocks<'a> {
    pub io: &'a mut dyn Storage,
    pub records: &'a mut RecordWriter,
    pub level: i32,
}

pub(crate) type Link = (u32, Vec<u8>, Vec<u8>);

fn header(tag: u8, n: usize) -> Vec<u8> {
    let mut out = vec![tag];
    put_varint(&mut out, n as u64);
    out
}

fn versions(items: &[LineVersion]) -> Vec<u8> {
    let mut out = header(ORDER, items.len());
    let fields: [fn(&LineVersion) -> u64; 10] = [
        |v| v.line_id,
        |v| v.version,
        |v| v.run_id,
        |v| v.span_id,
        |v| v.first_ns,
        |v| v.observed_ns,
        |v| v.ordinal,
        |v| u64::from(v.source << 2 | v.ending),
        |v| v.cursor_glyph.wrapping_add(1),
        |v| v.text_root,
    ];
    for field in fields {
        runs::put(&mut out, items.iter().map(field));
    }
    out
}

fn nodes(items: &[Arc<Node>]) -> Vec<u8> {
    let mut out = header(NODE, items.len());
    for node in items {
        out.push(node.height);
        put_varint(&mut out, node.children.len() as u64);
        runs::put(&mut out, node.children.iter().map(Tree::slab_ref));
        runs::put(&mut out, node.children.iter().map(Tree::bytes));
        runs::put(&mut out, node.children.iter().map(Tree::glyphs));
    }
    out
}

fn links(items: &[Link]) -> Vec<u8> {
    let mut out = header(LINK, items.len());
    for (id, param, uri) in items {
        put_u32(&mut out, *id);
        put_blob(&mut out, param);
        put_blob(&mut out, uri);
    }
    out
}

fn style_run(out: &mut Vec<u8>, count: u64, style: Style) {
    let styled = style != Style::default();
    put_varint(out, count * 2 + u64::from(styled));
    if styled {
        style.put(out);
    }
}

type Part = (u64, Arc<Leaf>);

fn leaves(items: &[Part], external: u64) -> Vec<u8> {
    let mut out = header(if external == 0 { TEXT } else { EXTERNAL }, items.len());
    if external != 0 {
        put_varint(&mut out, external);
    }
    runs::put(&mut out, items.iter().map(|(_, l)| l.glyphs.len() as u64));
    runs::put(&mut out, items.iter().map(|(_, l)| u64::from(l.theme_id)));
    let glyphs = items.iter().flat_map(|(_, l)| &l.glyphs);
    runs::put(
        &mut out,
        glyphs
            .clone()
            .map(|g| u64::from(g.len) << 2 | u64::from(g.width)),
    );
    let mut style = Style::default();
    let mut count = 0;
    for g in glyphs {
        if g.style != style {
            if count > 0 {
                style_run(&mut out, count, style);
            }
            style = g.style;
            count = 0;
        }
        count += 1;
    }
    style_run(&mut out, count, style);
    if external != 0 {
        out.extend([0, 0]);
        return out;
    }

    let mut starts = vec![];
    let mut lengths = vec![];
    let mut changes = vec![];
    let mut previous: &[u8] = &[];
    let mut line = 0;
    for (id, leaf) in items {
        let text = &leaf.text;
        let start = previous
            .iter()
            .zip(text)
            .take_while(|(a, b)| a == b)
            .count();
        let mut end = text.len().max(previous.len());
        while end > start && text.get(end - 1) == previous.get(end - 1) {
            end -= 1;
        }
        // A neighboring log row can also supply unchanged bytes. Predict
        // across lines only when it saves space and preserves row length.
        if previous.is_empty()
            || ((line == 0 || line != *id)
                && (text.len() != previous.len() || end - start + 2 >= text.len()))
        {
            starts.push(0);
            lengths.push(text.len() as u64);
            changes.extend_from_slice(text);
        } else {
            starts.push((start + 1) as u64);
            lengths.push((end - start) as u64);
            for i in start..end {
                changes.push(
                    previous.get(i).copied().unwrap_or(0) ^ text.get(i).copied().unwrap_or(0),
                );
            }
        }
        previous = text;
        line = *id;
    }
    runs::put(&mut out, starts);
    runs::put(&mut out, lengths);
    put_changes(&mut out, &changes);
    out
}

/// A repeating suffix of the XOR stream needs one period, even if the
/// last cycle is partial. Compute prefix lengths in reverse in linear time.
fn put_changes(out: &mut Vec<u8>, data: &[u8]) {
    let mut best = (data.len(), 0usize);
    if data.len() >= 12 {
        let mut prefix = vec![0; data.len()];
        let byte = |i: usize| data[data.len() - 1 - i];
        for i in 1..data.len() {
            let mut matched = prefix[i - 1];
            while matched != 0 && byte(matched) != byte(i) {
                matched = prefix[matched - 1];
            }
            if byte(matched) == byte(i) {
                matched += 1;
            }
            prefix[i] = matched;
            let period = i + 1 - matched;
            if matched >= period && matched > 8 && data.len() - matched < best.0 {
                best = (data.len() - matched, period);
            }
        }
    }
    put_varint(out, best.1 as u64);
    out.extend_from_slice(&data[..best.0]);
}

impl Blocks<'_> {
    fn write(&mut self, bytes: &[u8]) -> Result<u64> {
        let at = write_component(self.io, self.records, SIDECAR_SLAB, bytes, self.level)?;
        if at >= 1 << 48 {
            return Err(Error::BudgetExceeded);
        }
        Ok(at << 16)
    }

    fn pack<T>(
        &mut self,
        items: &[T],
        encode: fn(&[T]) -> Vec<u8>,
        mut weight: impl FnMut(&T) -> usize,
    ) -> Result<Vec<u64>> {
        let mut refs = Vec::with_capacity(items.len());
        while refs.len() < items.len() {
            let rest = &items[refs.len()..];
            let mut left = GLYPHS;
            let mut n = rest
                .iter()
                .take(ITEMS)
                .take_while(|item| {
                    let k = weight(item);
                    if k > left {
                        return false;
                    }
                    left -= k;
                    true
                })
                .count();
            loop {
                if n == 0 {
                    return Err(Error::BudgetExceeded);
                }
                let bytes = encode(&rest[..n]);
                if bytes.len() <= PAGE_SIZE {
                    let base = self.write(&bytes)?;
                    refs.extend((0..n).map(|slot| base | slot as u64));
                    break;
                }
                n /= 2;
            }
        }
        Ok(refs)
    }

    pub fn versions(&mut self, items: &[LineVersion]) -> Result<Vec<u64>> {
        self.pack(items, versions, |_| 1)
    }

    pub fn nodes(&mut self, items: &[Arc<Node>]) -> Result<()> {
        let refs = self.pack(items, nodes, |n| n.children.len())?;
        for (item, reference) in items.iter().zip(refs) {
            item.slab_ref.store(reference);
        }
        Ok(())
    }

    pub fn links(&mut self, items: &[Link]) -> Result<Vec<u64>> {
        self.pack(items, links, |_| 1)
    }

    pub fn leaves(&mut self, mut items: &[Part]) -> Result<()> {
        while !items.is_empty() {
            let mut glyphs = 0;
            let mut bytes = 0;
            let mut n = items
                .iter()
                .take(ITEMS)
                .take_while(|(_, leaf)| {
                    glyphs += leaf.glyphs.len();
                    bytes += leaf.text.len();
                    glyphs <= GLYPHS && bytes <= BYTES
                })
                .count()
                .max(1);
            let mut data = leaves(&items[..n], 0);
            while data.len() > PAGE_SIZE && n > 1 {
                n /= 2;
                data = leaves(&items[..n], 0);
            }
            if data.len() > PAGE_SIZE {
                // A single grapheme may occupy almost a page.
                let at = write_component(
                    self.io,
                    self.records,
                    TEXT_BYTES,
                    &items[0].1.text,
                    self.level,
                )?;
                data = leaves(&items[..1], at);
            }
            let base = self.write(&data)?;
            for (i, (_, l)) in items[..n].iter().enumerate() {
                l.slab_ref.store(base | i as u64);
            }
            items = &items[n..];
        }
        Ok(())
    }
}
