//! Follow a growing local or linked recording at the last complete record.
//! A partial varint, beat or bitmap stays unread until its suffix arrives.
use super::*;
use crate::pinot::player::PinotPlayer;
use crate::{Error, Result};

pub(crate) struct Tail {
    start: u64,
    next: u64,
    header: Header,
    footer: Footer,
    full: (usize, usize),
    spatial: (usize, usize),
}
impl Tail {
    pub(super) fn new(chunk: Chunk, start: u64, size: u64, a: &PinotArchive) -> Self {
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
            start,
            next: if chunk.dirty {
                start + 8 + chunk.complete as u64
            } else {
                size
            },
            header: chunk.h,
            footer: chunk.footer,
            full,
            spatial,
        }
    }

    fn append(&mut self, p: &mut PinotPlayer, f: Frame) -> io::Result<()> {
        let a = &mut p.archive;
        let hold = f.record.holds_picture();
        recover::apply(a, &f, true, false)?;
        let b = a.blocks.len() - 1;
        let idx = a.blocks[b].records.len() - 1;
        if f.record.is_keyframe() {
            let ord = a.kf_newcomers.len().saturating_sub(1);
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
        Ok(())
    }

    pub(crate) fn refresh(
        &mut self,
        p: &mut PinotPlayer,
        size: u64,
        read: impl Fn(u64, &mut [u8]) -> Result<()>,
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
            read(offset, &mut buf)?;
            let mut src = &buf[..];
            if first {
                if src.len() < HEADER {
                    break;
                }
                let h = Header::read(src).map_err(|_| Error::Corrupt)?;
                if h.index != self.header.index + 1 || h.session != self.header.session {
                    return Err(Error::Corrupt);
                }
                if (h.flags & FLAG_CHUNK_ZSTD) != 0 {
                    let chunk = Chunk::parse(PathBuf::from(h.name()), &buf)
                        .map_err(|_| Error::Corrupt)?;
                    if !chunk.prior_newcomers.is_empty() {
                        if let Some(last_list) = p.archive.kf_newcomers.last_mut() {
                            if last_list.len() < chunk.prior_newcomers.len() {
                                *last_list = chunk.prior_newcomers.clone();
                            }
                        }
                    }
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
                    self.next = end;
                    break;
                }
                let last = (self.footer.frames > 0)
                    .then_some(p.archive.total_beats.saturating_sub(1));
                let f = Frame::parse(payload, &self.header, last, &mut self.footer)
                    .map_err(|_| Error::Corrupt)?;
                if f.beat < p.archive.total_beats {
                    return Err(Error::Corrupt);
                }
                self.append(p, f).map_err(|_| Error::Corrupt)?;
                self.next = end - src.len() as u64;
            }
        }
        Ok(())
    }
}
