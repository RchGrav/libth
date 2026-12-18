//! Ordered logical changes. A slab starts with an independent text value.
//! Subsequent edits of that line XOR the changed byte range against it.
//! Glyph boundaries, styles and revision times have independent runs.
use crate::record::FILE_HEADER_LEN;
use crate::runs;
use crate::style::Style;
use crate::text::*;
use crate::wire::Reader;
use crate::{Error, Result};

pub(crate) const ITEMS: usize = 2048;
pub(crate) const GLYPHS: usize = 8192;
pub(crate) const BYTES: usize = 65536;
pub(crate) const LINK: u8 = 4;
pub(crate) const TEXT: u8 = 5;
pub(crate) const ORDER: u8 = 6;
pub(crate) const NODE: u8 = 7;
pub(crate) const EXTERNAL: u8 = 8;

fn size(n: u64, limit: usize) -> Result<usize> {
    if n > limit as u64 {
        return Err(Error::Corrupt);
    }
    Ok(n as usize)
}

fn versions(r: &mut Reader, n: usize, at: u64) -> Result<Vec<Entry>> {
    let mut column = || runs::read(r, n);
    let line = column()?;
    let version = column()?;
    let run = column()?;
    let span = column()?;
    let first = column()?;
    let observed = column()?;
    let ordinal = column()?;
    let flags = column()?;
    let cursor = column()?;
    let roots = column()?;
    let mut entries = Vec::with_capacity(n);
    for i in 0..n {
        let root = roots[i];
        if line[i] == 0
            || flags[i] > 15
            || first[i] > observed[i]
            || (root != 0 && !(FILE_HEADER_LEN..at).contains(&(root >> 16)))
            || (i > 0 && (observed[i] < observed[i - 1] || ordinal[i] <= ordinal[i - 1]))
        {
            return Err(Error::Corrupt);
        }
        entries.push(Entry::Version(LineVersion {
            line_id: line[i],
            version: version[i],
            run_id: run[i],
            span_id: span[i],
            first_ns: first[i],
            observed_ns: observed[i],
            ordinal: ordinal[i],
            source: flags[i] as u8 >> 2,
            ending: flags[i] as u8 & 3,
            cursor_glyph: cursor[i].wrapping_sub(1),
            text_root: root,
        }));
    }
    Ok(entries)
}

fn leaves(r: &mut Reader, n: usize, external: u64) -> Result<Vec<Entry>> {
    let counts = runs::read(r, n)?;
    let themes = runs::read(r, n)?;
    let mut total = 0;
    for &count in &counts {
        if count == 0 {
            return Err(Error::Corrupt);
        }
        total += size(count, MAX_LEAF_GLYPHS)?;
    }
    if total > GLYPHS {
        return Err(Error::Corrupt);
    }
    let shapes = runs::read(r, total)?;
    let mut glyphs = Vec::with_capacity(total);
    while glyphs.len() < total {
        let code = r.varint()?;
        let amount = size(code >> 1, total - glyphs.len())?;
        if amount == 0 {
            return Err(Error::Corrupt);
        }
        let style = if code & 1 == 0 {
            Style::default()
        } else {
            Style::get(r)?
        };
        for &shape in &shapes[glyphs.len()..glyphs.len() + amount] {
            let len = u16::try_from(shape >> 2).map_err(|_| Error::Corrupt)?;
            let width = (shape & 3) as u8;
            if len == 0 || width > 2 {
                return Err(Error::Corrupt);
            }
            glyphs.push(GlyphMeta { len, width, style });
        }
    }
    let starts = runs::read(r, n)?;
    let lengths = runs::read(r, n)?;
    let mut changes = vec![];
    if external == 0 {
        // The sum of old and new lengths bounds all reversible edits.
        let mut length = 0;
        for &len in &lengths {
            length += size(len, 2 * BYTES - length)?;
        }
        let period = size(r.varint()?, length)?;
        let stored = r.bytes(r.remaining())?;
        if stored.len() > length || period > stored.len() || (period == 0 && stored.len() != length)
        {
            return Err(Error::Corrupt);
        }
        changes.extend_from_slice(stored);
        for i in stored.len()..length {
            changes.push(changes[i - period]);
        }
    }
    let mut changes = Reader::new(&changes);
    let mut pos = 0;
    let mut budget = BYTES;
    let mut entries = Vec::with_capacity(n);

    for i in 0..n {
        let theme_id = u32::try_from(themes[i]).map_err(|_| Error::Corrupt)?;
        if theme_id == 0 {
            return Err(Error::Corrupt);
        }
        let hi = pos + counts[i] as usize;
        let metadata = glyphs[pos..hi].to_vec();
        pos = hi;
        let len: usize = metadata.iter().map(|g| g.len as usize).sum();
        let mut text = Vec::new();
        if external == 0 {
            budget = budget.checked_sub(len).ok_or(Error::Corrupt)?;
            // Zero starts an independent value. Otherwise the first changed byte is one-based.
            let previous: &[u8] = match (starts[i], entries.last()) {
                (0, _) => &[],
                (_, Some(Entry::Leaf(leaf))) => &leaf.text,
                _ => return Err(Error::Corrupt),
            };
            let start = size(starts[i].saturating_sub(1), previous.len().min(len))?;
            let extent = len.max(previous.len());
            let count = size(lengths[i], extent - start)?;
            let delta = changes.bytes(count)?;
            text.extend_from_slice(previous);
            text.resize(extent, 0);
            for (b, x) in text[start..].iter_mut().zip(delta) {
                *b ^= x;
            }
            if text[len..].iter().any(|&v| v != 0) || (starts[i] == 0 && count != len) {
                return Err(Error::Corrupt);
            }
            text.truncate(len);
        } else if n != 1 || starts[i] != 0 || lengths[i] != 0 {
            return Err(Error::Corrupt);
        }
        entries.push(Entry::Leaf(LeafRecord {
            text_component: external,
            byte_length: len as u32,
            theme_id,
            glyphs: metadata,
            text,
        }));
    }
    changes.finish()?;
    Ok(entries)
}

fn nodes(r: &mut Reader, n: usize, at: u64) -> Result<Vec<Entry>> {
    let mut entries = Vec::with_capacity(n);
    let mut remaining = GLYPHS;
    for _ in 0..n {
        let height = r.u8()?;
        let count = size(r.varint()?, MAX_NODE_CHILDREN)?;
        remaining = remaining.checked_sub(count).ok_or(Error::Corrupt)?;
        if count == 0 || !(1..=MAX_HEIGHT).contains(&height) {
            return Err(Error::Corrupt);
        }
        let refs = runs::read(r, count)?;
        let bytes = runs::read(r, count)?;
        let glyphs = runs::read(r, count)?;
        let mut children = Vec::with_capacity(count);
        for i in 0..count {
            if !(FILE_HEADER_LEN..at).contains(&(refs[i] >> 16)) {
                return Err(Error::Corrupt);
            }
            children.push((refs[i], bytes[i], glyphs[i]));
        }
        entries.push(Entry::Node(NodeRecord { height, children }));
    }
    Ok(entries)
}

pub(crate) fn decode(data: &[u8], at: u64) -> Result<Vec<Entry>> {
    let mut r = Reader::new(data);
    let tag = r.u8()?;
    let n = size(r.varint()?, ITEMS)?;
    if n == 0 {
        return Err(Error::Corrupt);
    }
    let entries = match tag {
        ORDER => versions(&mut r, n, at)?,
        TEXT => leaves(&mut r, n, 0)?,
        EXTERNAL => {
            let offset = r.varint()?;
            if !(FILE_HEADER_LEN..at).contains(&offset) {
                return Err(Error::Corrupt);
            }
            leaves(&mut r, n, offset)?
        }
        NODE => nodes(&mut r, n, at)?,
        LINK => {
            let mut entries = Vec::with_capacity(n);
            for _ in 0..n {
                let id = r.u32()?;
                let (id_param, uri) = (r.blob()?.to_vec(), r.blob()?.to_vec());
                if id == 0 || id_param.len() > 1024 || uri.len() > 16384 {
                    return Err(Error::Corrupt);
                }
                entries.push(Entry::Hyperlink { id, id_param, uri });
            }
            entries
        }
        _ => return Err(Error::Corrupt),
    };
    r.finish()?;
    Ok(entries)
}
