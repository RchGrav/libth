//! Follow a growing local or linked recording at the last complete record.
//! A partial varint, beat or bitmap stays unread until its suffix arrives.
use super::*;
use crate::pinot::player::PinotPlayer;
use crate::{Error, Result};
use std::sync::Arc;

pub(crate) struct Tail {
    base: window::Base,
    start: u64,
    next: u64,
    header: Header,
    footer: Footer,
    // Only the unsealed chunk can be rewritten by the writer. Its original
    // frame payloads let us distinguish compression from a replacement.
    // Share the immutable initial decode with the chunk cache. Keep only
    // subsequent complete records in the mutable append buffer.
    observed: Option<Arc<Chunk>>,
    open: Option<Vec<Frame>>,
    full: (usize, usize),
    spatial: (usize, usize),
}
impl Tail {
    #[cfg(test)]
    pub(super) fn new(chunk: Chunk, start: u64, size: u64, a: &PinotArchive) -> Self {
        Self::from_chunk(Arc::new(chunk), start, size, a, window::Base::default())
    }

    pub(crate) fn line_base(&self) -> u64 {
        self.base.lines
    }

    pub(super) fn from_chunk(
        chunk: Arc<Chunk>,
        start: u64,
        size: u64,
        a: &PinotArchive,
        base: window::Base,
    ) -> Self {
        let mut coords = a.blocks.iter().enumerate().rev().flat_map(|(b, blk)| {
            blk.records
                .iter()
                .enumerate()
                .rev()
                .map(move |(i, r)| ((b, i), r))
        });
        let spatial = coords.find(|(_, r)| !r.holds_picture()).unwrap().0;
        let full = if a.blocks[spatial.0].records[spatial.1].is_keyframe() {
            spatial
        } else {
            coords.find(|(_, r)| r.is_keyframe()).unwrap().0
        };
        Self {
            base,
            start,
            next: if chunk.dirty {
                start + 8 + chunk.complete as u64
            } else {
                size
            },
            header: chunk.h.clone(),
            footer: chunk.footer.clone(),
            open: chunk.dirty.then(Vec::new),
            observed: chunk.dirty.then_some(chunk),
            full,
            spatial,
        }
    }

    fn append(&mut self, p: &mut PinotPlayer, f: Frame) -> io::Result<()> {
        let a = &mut p.archive;
        let hold = f.record.holds_picture();
        recover::apply(a, &f, true, false, self.base)?;
        let b = a.blocks.len() - 1;
        let idx = a.blocks[b].records.len() - 1;
        if f.record.is_keyframe() {
            let ord = p.kf_ordinals.len();
            p.kf_ordinals.insert((b, f.record.beat_in_block), ord);
            self.full = (b, idx);
        }
        if hold {
            let prior = a.blocks[self.spatial.0].records[self.spatial.1].beat_in_block;
            p.held
                .insert((b, f.record.beat_in_block), (self.spatial.0, prior));
        } else {
            self.spatial = (b, idx);
        }
        p.at_beat = false;
        if let Some(frames) = &mut self.open {
            frames.push(f);
        }
        Ok(())
    }

    // Sealing can shrink the chunk and move every later byte offset. Decode
    // only that chunk, check the already consumed prefix and append its unseen
    // suffix before moving to the next file in the new transport framing.
    pub(crate) fn accept_seal(
        &mut self,
        p: &mut PinotPlayer,
        len: u64,
        read: impl Fn(u64, &mut [u8]) -> Result<()>,
    ) -> Result<()> {
        let appended = self.open.as_ref().ok_or(Error::Corrupt)?;
        let prefix = self.observed.as_ref().map_or(&[][..], |c| &c.frames);
        let skip = prefix.len() + appended.len();
        if len > crate::MAX_PAYLOAD {
            return Err(Error::Corrupt);
        }
        let mut buf = vec![0; len as usize];
        metrics::allocated(buf.len());
        read(self.start + 8, &mut buf)?;
        let mut sealed =
            Chunk::parse(self.header.name().into(), &buf).map_err(|_| Error::Corrupt)?;
        sealed.h.flags &= !FLAG_CHUNK_ZSTD;
        if sealed.dirty || sealed.h != self.header || sealed.frames.len() < skip {
            return Err(Error::Corrupt);
        }
        let old = prefix.iter().chain(appended);
        for (i, (before, after)) in old.zip(&sealed.frames).enumerate() {
            if before.prefix != after.prefix {
                return Err(Error::Corrupt);
            }
            if before.record != after.record {
                if i + 1 != sealed.frames.len()
                    || !after.record.is_spare_keyframe()
                    || !before.record.is_differential()
                    || before.record.ops != after.record.ops
                    || before.record.cursor != after.record.cursor
                {
                    return Err(Error::Corrupt);
                }
                // The final diff became a spare keyframe. Replace its anchor
                // without applying the same logical changes or undo twice.
                let b = p.archive.blocks.len() - 1;
                let block = &mut p.archive.blocks[b];
                let key = (b, after.record.beat_in_block);
                block.records.pop();
                block.push(
                    self.base
                        .archived(&after.record)
                        .map_err(|_| Error::Corrupt)?,
                );
                p.held.remove(&key);
                p.kf_ordinals.insert(key, p.kf_ordinals.len());
                self.full = (b, block.records.len() - 1);
                self.spatial = self.full;
                p.at_beat = false;
            }
        }
        self.observed = None;
        self.open = None;
        for f in sealed.frames.into_iter().skip(skip) {
            self.append(p, f).map_err(|_| Error::Corrupt)?;
        }
        self.footer = sealed.footer;
        self.next = self.start + 8 + len;
        Ok(())
    }

    pub(crate) fn refresh(
        &mut self,
        p: &mut PinotPlayer,
        size: u64,
        mut read: impl FnMut(u64, &mut [u8]) -> Result<()>,
    ) -> Result<()> {
        while self.next < size {
            if size - self.start < 8 {
                break;
            }
            let mut len = [0; 8];
            read(self.start, &mut len)?;
            let n = u64::from_le_bytes(len);
            if n > crate::MAX_PAYLOAD || n > size - self.start - 8 {
                return Err(Error::Corrupt);
            }
            let end = self.start + 8 + n;
            if self.next == end {
                if size - end < 8 + HEADER as u64 {
                    break;
                }
                self.start = end;
                continue;
            }
            if self.next > end {
                return Err(Error::Corrupt);
            }
            let first = self.next == self.start;
            let offset = if first { self.start + 8 } else { self.next };
            let mut buf = vec![0; (end - offset) as usize];
            metrics::allocated(buf.len());
            read(offset, &mut buf)?;
            let mut src = &buf[..];
            if first {
                if src.len() < HEADER {
                    break;
                }
                let h = Header::read(src).map_err(|_| Error::Corrupt)?;
                if Some(h.index) != self.header.index.checked_add(1)
                    || h.session != self.header.session
                {
                    return Err(Error::Corrupt);
                }
                self.observed = None;
                if (h.flags & FLAG_CHUNK_ZSTD) != 0 {
                    let chunk =
                        Chunk::parse(PathBuf::from(h.name()), &buf).map_err(|_| Error::Corrupt)?;
                    if !chunk.prior_newcomers.is_empty() {
                        if let Some(last_list) = p.archive.kf_newcomers.last_mut() {
                            if last_list.len() < chunk.prior_newcomers.len() {
                                *last_list = chunk.prior_newcomers.clone();
                            }
                        }
                    }
                    self.open = None;
                    self.header = chunk.h;
                    self.footer = chunk.footer;
                    for f in chunk.frames {
                        if f.beat < p.archive.total_beats {
                            return Err(Error::Corrupt);
                        }
                        self.append(p, f).map_err(|_| Error::Corrupt)?;
                    }
                    self.next = end;
                    continue;
                }
                let mut header_end = HEADER;
                if (h.flags & FLAG_KF_NEWCOMERS) != 0 {
                    let Some((list, n)) = decode_string_list(&src[HEADER..]) else {
                        break;
                    };
                    header_end += n;
                    if let Some(last_list) = p.archive.kf_newcomers.last_mut() {
                        if last_list.len() < list.len() {
                            *last_list = list;
                        }
                    }
                }
                self.open = Some(Vec::new());
                self.header = h;
                self.footer = Footer::default();
                src = &src[header_end..];
                self.next = offset + header_end as u64;
            }
            while !src.is_empty() {
                let Ok(payload) = counted(&mut src) else {
                    return Ok(());
                };
                if payload.is_empty() {
                    let mut expected = Vec::new();
                    self.footer.write(&mut expected).map_err(|_| Error::Io)?;
                    if !expected[1..].starts_with(src) {
                        return Err(Error::Corrupt);
                    }
                    if src.len() + 1 != expected.len() {
                        return Ok(());
                    }
                    self.observed = None;
                    self.open = None;
                    self.next = end;
                    break;
                }
                let last =
                    (self.footer.frames > 0).then_some(p.archive.total_beats.saturating_sub(1));
                let f = Frame::parse(payload, &self.header, last, &mut self.footer)
                    .map_err(|_| Error::Corrupt)?;
                if f.beat < p.archive.total_beats {
                    return Err(Error::Corrupt);
                }
                metrics::visited(1);
                self.append(p, f).map_err(|_| Error::Corrupt)?;
                self.next = end - src.len() as u64;
            }
        }
        Ok(())
    }
}
