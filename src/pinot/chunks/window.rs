//! Local PNCH008 windows. File names index beat starts; the first requested
//! chunk's dependency header identifies the preceding spatial anchor. Absolute
//! beat numbers survive a cut, but a window never allocates placeholders for
//! the logical lines or undo bytes before it.
use super::{linked::ChunkList, *};
use crate::pinot::{block::BeatOp, undo::UndoEntry, Codec};
use crate::Error;
use std::sync::Arc;

// Retain the active window and its two immediate neighbours in either
// direction. Assembled player data is independent of these immutable inputs.
pub(super) const CACHE_CHUNKS: usize = 6;
#[path = "isolated.rs"]
pub(crate) mod isolated;

#[derive(Clone, Copy, Default)]
pub(super) struct Base {
    pub(super) lines: u64,
    pub(super) undo: u64,
}

impl Base {
    pub(super) fn before(frame: &Frame) -> io::Result<Self> {
        let r = &frame.record;
        let (head, off) = if let Some(k) = &r.keyframe {
            (k.logical_line_head, k.undo_arena_offset)
        } else {
            let d = r.differential.as_ref().ok_or_else(invalid)?;
            (d.logical_line_head, d.undo_arena_offset)
        };
        let mut lines = head;
        for op in r.ops.iter().rev() {
            lines = match op {
                BeatOp::LogicalAppend(ls) => lines.checked_sub(ls.len() as u64),
                BeatOp::LogicalReflow { op, .. } => lines
                    .checked_sub(op.new_lines.into())
                    .and_then(|n| n.checked_add(op.old_lines.into())),
                _ => Some(lines),
            }
            .ok_or_else(invalid)?;
        }
        Ok(Self {
            lines,
            undo: off
                .checked_sub(1 + frame.undo.len() as u64)
                .ok_or_else(invalid)?,
        })
    }

    // Keep the byte length of each *in-memory* PNUN reference, even if the
    // new value would fit in fewer bytes. Every subsequent watermark and
    // undo pointer can then subtract the same prefix without a remap table.
    fn shift_varint(src: &mut [u8], by: u64) -> io::Result<usize> {
        let (v, n) = get_varint(src).ok_or_else(invalid)?;
        let mut value = v.saturating_sub(by);
        for b in &mut src[..n] {
            *b = (value & 127) as u8 | 128;
            value >>= 7;
        }
        src[n - 1] &= 127;
        Ok(n)
    }

    pub(super) fn append_undo(self, a: &mut PinotArchive, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() || (self.lines == 0 && self.undo == 0) {
            a.undo.append_bytes(bytes);
            return Ok(());
        }
        let mut data = bytes.to_owned();
        metrics::allocated(data.len());
        metrics::copied(data.len());
        let mut rest = data.as_mut_slice();
        while !rest.is_empty() {
            let (entry, len) = UndoEntry::decode(rest).map_err(|_| invalid())?;
            let args = &mut rest[1..len];
            match entry {
                UndoEntry::SpatialResize { .. } => {}
                UndoEntry::LogicalTruncate { .. } => {
                    let n = Self::shift_varint(args, self.lines)?;
                    Self::shift_varint(&mut args[n..], self.lines)?;
                }
                UndoEntry::LogicalPatch { .. } => {
                    let n = Self::shift_varint(args, self.lines)?;
                    let (_, m) = get_varint(&args[n..]).ok_or_else(invalid)?;
                    Self::shift_varint(&mut args[n + m..], self.undo)?;
                }
                UndoEntry::LogicalSplice { .. } | UndoEntry::LogicalReflow(_) => {
                    Self::shift_varint(args, self.lines)?;
                }
                UndoEntry::ThaltSwitch { .. } => return Err(invalid()),
            }
            rest = &mut rest[len..];
        }
        a.undo.append_bytes(&data);
        Ok(())
    }

    pub(super) fn id(self, line: u64) -> io::Result<u64> {
        line.checked_sub(self.lines).ok_or_else(invalid)
    }

    pub(super) fn archived(self, r: &BeatRecord) -> io::Result<BeatRecord> {
        let mut copy = r.archived_copy();
        if self.lines == 0 && self.undo == 0 {
            return Ok(copy);
        }
        let (head, off) = if let Some(k) = &mut copy.keyframe {
            (&mut k.logical_line_head, &mut k.undo_arena_offset)
        } else {
            let d = copy.differential.as_mut().ok_or_else(invalid)?;
            (&mut d.logical_line_head, &mut d.undo_arena_offset)
        };
        *head = head.checked_sub(self.lines).ok_or_else(invalid)?;
        *off = off.checked_sub(self.undo).ok_or_else(invalid)?;
        for op in &mut copy.ops {
            let offset = match op {
                BeatOp::LogicalPatch {
                    target_line_id,
                    prev_undo_off,
                    ..
                }
                | BeatOp::LogicalSplice {
                    target_line_id,
                    undo_off: prev_undo_off,
                    ..
                } => {
                    *target_line_id = self.id(*target_line_id)?;
                    prev_undo_off
                }
                BeatOp::LogicalReflow { op, undo_off } => {
                    op.start_line = self.id(op.start_line)?;
                    undo_off
                }
                BeatOp::LogicalTruncate {
                    old_count,
                    new_count,
                    undo_off,
                } => {
                    *old_count = old_count.saturating_sub(self.lines);
                    *new_count = new_count.saturating_sub(self.lines);
                    undo_off
                }
                BeatOp::SpatialResize {
                    prev_spatial_undo_off,
                    ..
                } => prev_spatial_undo_off,
                BeatOp::ThaltSwitch { .. } => return Err(invalid()),
                _ => continue,
            };
            if *offset != 0 {
                *offset = offset.checked_sub(self.undo).ok_or_else(invalid)?;
            }
        }
        Ok(copy)
    }
}

fn failure(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::Interrupted => Error::Cancelled,
        io::ErrorKind::Unsupported => Error::Unsupported,
        _ => Error::Corrupt,
    }
}

impl ChunkList {
    pub(crate) fn len(&self) -> usize {
        self.files.len()
    }

    fn origin(&self) -> u64 {
        if let Some(&ns) = self.origin.get() {
            return ns;
        }
        let mut bytes = [0; HEADER];
        if self.read(8, &mut bytes).is_ok() {
            if let Ok(h) = Header::read(&bytes) {
                return *self.origin.get_or_init(|| h.session);
            }
        }
        0
    }

    pub(crate) fn first_ns(&self, ordinal: usize) -> u64 {
        self.files
            .get(ordinal)
            .map_or(u64::MAX, |f| self.origin().saturating_add(f.ns))
    }

    /// Exclusive right edge of the window containing an absolute timestamp.
    pub(crate) fn at_time(&self, ns: u64) -> usize {
        if ns <= self.first_ns(0) {
            return 1;
        }
        let relative = ns.saturating_sub(self.origin());
        self.files.partition_point(|f| f.ns <= relative).max(1)
    }

    fn load_chunk(&self, i: usize, cancel: &AtomicBool) -> crate::Result<Arc<Chunk>> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        {
            let mut cache = self.decoded.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = cache.iter().position(|(index, _)| *index == i) {
                let (_, c) = cache.remove(pos).unwrap();
                cache.push_front((i, Arc::clone(&c)));
                return Ok(c);
            }
        }
        let file = &self.files[i];
        if file.len > crate::MAX_PAYLOAD {
            return Err(Error::Corrupt);
        }
        let mut bytes = vec![0; file.len as usize];
        metrics::allocated(bytes.len());
        self.read(file.start + 8, &mut bytes)
            .map_err(|_| Error::Io)?;
        let c =
            Arc::new(Chunk::parse_with_cancel(file.path.clone(), &bytes, cancel).map_err(failure)?);
        if *self.origin.get_or_init(|| c.h.session) != c.h.session {
            return Err(Error::Corrupt);
        }
        let mut cache = self.decoded.lock().unwrap_or_else(|e| e.into_inner());
        cache.push_front((i, Arc::clone(&c)));
        cache.truncate(CACHE_CHUNKS);
        Ok(c)
    }

    /// Decode the requested suffix [end - min_chunks, end), extending left
    /// only for dependencies. Replay before an anchor contributes PNLG text
    /// but can't supply a spatial picture. A real gap uses normal v8 recovery.
    #[cfg(test)]
    pub(crate) fn window(
        &self,
        end: usize,
        min_chunks: usize,
        cancel: &AtomicBool,
    ) -> crate::Result<(PinotArchive, u64, tail::Tail, usize)> {
        self.window_for_line(end, min_chunks, u64::MAX, cancel)
    }

    /// Include the zero-based logical line at `line_floor`. Walk the chunk
    /// boundaries before assembly, so a distant hit builds the arena once.
    pub(crate) fn window_for_line(
        &self,
        end: usize,
        min_chunks: usize,
        line_floor: u64,
        cancel: &AtomicBool,
    ) -> crate::Result<(PinotArchive, u64, tail::Tail, usize)> {
        let (archive, origin, tail, first, _) =
            self.window_for_view(end, min_chunks, line_floor, 0, cancel)?;
        Ok((archive, origin, tail, first))
    }

    /// The final return value bounds the height of a future projection for
    /// all requested frames, regardless of its width or soft wrapping.
    pub(crate) fn window_for_view(
        &self,
        end: usize,
        min_chunks: usize,
        line_floor: u64,
        rows: u16,
        cancel: &AtomicBool,
    ) -> crate::Result<(PinotArchive, u64, tail::Tail, usize, u16)> {
        if end == 0 || end > self.len() {
            return Err(Error::InvalidArg);
        }
        metrics::total(self.len());
        let mut first = end.saturating_sub(min_chunks.max(1));
        let mut chunks = std::collections::VecDeque::new();
        // Fetch newest first so prepending one older chunk reuses the newer
        // neighbour even when the outstanding request exceeds cache capacity.
        for i in (first..end).rev() {
            chunks.push_front(self.load_chunk(i, cancel)?);
        }
        let earliest = &chunks[0];
        let anchor = if earliest.frames[0].record.is_keyframe() {
            earliest.h.index
        } else {
            earliest.h.base
        };
        // A differential inherits terminal height from its last keyframe.
        // The file header only carries the initial size of the session.
        let requested = first;
        while first > 0 && chunks[0].h.index > anchor {
            first -= 1;
            chunks.push_front(self.load_chunk(first, cancel)?);
        }
        let mut floor = line_floor;
        let mut capacity = u64::MAX;
        if first > 0 {
            let mut height = chunks[0].h.rows;
            for (i, chunk) in chunks.iter().enumerate() {
                // Anchor-only chunks supply geometry and edit dependencies.
                // Do not recursively load their own preceding pictures.
                for (j, frame) in chunk.frames.iter().enumerate() {
                    if j & 63 == 0 && cancel.load(Ordering::Relaxed) {
                        return Err(Error::Cancelled);
                    }
                    let r = &frame.record;
                    let (head, band, flags) = if let Some(k) = &r.keyframe {
                        height = k.term_rows;
                        (k.logical_line_head, k.spatial_h, k.spatial_flags)
                    } else {
                        let d = r.differential.as_ref().ok_or(Error::Corrupt)?;
                        (d.logical_line_head, d.spatial_h, d.spatial_flags)
                    };
                    if i + first < requested
                        || flags & crate::pinot::layers::spatial_flags::ALT_SCREEN != 0
                    {
                        continue;
                    }
                    // One full logical line per visible text row is safe even
                    // when a wider viewport collapses all soft wraps.
                    let need = height.max(rows).saturating_sub(band);
                    floor = floor.min(head.saturating_sub(u64::from(need)));
                    capacity = capacity.min(head.saturating_add(u64::from(band)));
                }
            }
        }
        let mut erased = false;
        if first > 0 {
            for chunk in chunks.iter().rev() {
                dependencies(chunk, &mut floor, &mut erased);
            }
        }
        while first > 0 && Base::before(&chunks[0].frames[0]).is_ok_and(|b| b.lines > floor) {
            first -= 1;
            let chunk = self.load_chunk(first, cancel)?;
            dependencies(&chunk, &mut floor, &mut erased);
            chunks.push_front(chunk);
        }
        let mut extend = 1;
        let (archive, base) = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let input = chunks.make_contiguous();
            if first == 0
                && (input[0].h.index != 0
                    || input
                        .windows(2)
                        .any(|p| p[0].h.index.checked_add(1) != Some(p[1].h.index)))
            {
                let mut owned: Vec<_> = input.iter().map(|c| (**c).clone()).collect();
                validate(&owned).map_err(failure)?;
                let archive = assemble_with_cancel(&mut owned, false, cancel).map_err(failure)?;
                break (archive, Base::default());
            }
            match assemble_window(input, cancel) {
                Ok(pair) => break pair,
                Err(e) if first == 0 || e.kind() == io::ErrorKind::Interrupted => {
                    return Err(failure(e))
                }
                Err(_) => {
                    // An implicit dependency (e.g. a thalt switch) can
                    // reach farther back. Grow geometrically to avoid
                    // rebuilding each successive prefix one chunk at a time.
                    let start = first.saturating_sub(extend);
                    for i in (start..first).rev() {
                        chunks.push_front(self.load_chunk(i, cancel)?);
                    }
                    first = start;
                    extend = chunks.len();
                }
            }
        };
        let file = &self.files[end - 1];
        let last = chunks.pop_back().unwrap();
        let origin = last.h.session;
        let tail =
            tail::Tail::from_chunk(last, file.start, file.start + 8 + file.len, &archive, base);
        let rows = if base.lines == 0 {
            u16::MAX
        } else if erased {
            // Gaps make head minus base an overestimate. Only claim the
            // height explicitly covered by the dependency walk.
            rows
        } else {
            capacity.saturating_sub(base.lines).min(u64::from(u16::MAX)) as u16
        };
        Ok((archive, origin, tail, first, rows))
    }
}

// A patch can address an arbitrarily old line. Include its source before
// assembly so the first edit does not discard a nearly complete arena.
fn dependencies(chunk: &Chunk, floor: &mut u64, erased: &mut bool) {
    for op in chunk.frames.iter().flat_map(|f| &f.record.ops).rev() {
        match *op {
            BeatOp::LogicalPatch { target_line_id, .. }
            | BeatOp::LogicalSplice { target_line_id, .. } => *floor = (*floor).min(target_line_id),
            BeatOp::LogicalReflow { ref op, .. } => *floor = (*floor).min(op.start_line),
            // Erasure leaves the absolute head unchanged. Walk backwards
            // past any hole intersecting the required suffix.
            BeatOp::LogicalTruncate {
                old_count,
                new_count,
                ..
            } => {
                *erased = true;
                if old_count > *floor {
                    *floor = floor.saturating_sub(old_count.saturating_sub(new_count));
                }
            }
            _ => {}
        }
    }
}

fn assemble_window(chunks: &[Arc<Chunk>], cancel: &AtomicBool) -> io::Result<(PinotArchive, Base)> {
    let first = &chunks[0];
    let base = if first.h.index == 0 {
        Base::default()
    } else {
        Base::before(&first.frames[0])?
    };
    let mut archive = PinotArchive::new(first.h.rows, first.h.cols, Codec::Stored);
    archive.active_thalt = u32::from(first.h.active_thalt);
    archive.logical.inherited_rows = first
        .h
        .inherited
        .saturating_sub(base.lines.min(u16::MAX as u64) as u16);
    let mut anchor = None;
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0
            && (chunks[i - 1].h.index.checked_add(1) != Some(chunk.h.index)
                || chunks[i - 1].frames.last().unwrap().beat >= chunk.frames[0].beat
                || (!chunk.frames[0].record.is_keyframe() && anchor != Some(chunk.h.base)))
        {
            return Err(invalid());
        }
        if !chunk.frames[0].record.is_keyframe() {
            if let Some(list) = archive.kf_newcomers.last_mut() {
                if list.len() < chunk.prior_newcomers.len() {
                    list.clone_from(&chunk.prior_newcomers);
                }
            }
        }
        for (j, frame) in chunk.frames.iter().enumerate() {
            if j & 63 == 0 && cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            if frame.record.is_keyframe() {
                anchor = Some(chunk.h.index);
            }
            recover::apply(&mut archive, frame, anchor.is_some(), false, base)?;
        }
    }
    if archive.blocks.is_empty() {
        return Err(invalid());
    }
    Ok((archive, base))
}

#[cfg(test)]
#[path = "window_tests.rs"]
mod tests;
