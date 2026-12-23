use super::*;
pub(super) struct Source<'a> {
    pub beat: u64,
    pub initial: (u16, u16, u16),
    pub stored: &'a BeatRecord,
    pub transport: &'a BeatRecord,
    pub stream: usize,
    pub undo: &'a [u8],
    pub links: &'a crate::pinot::logical::Osc8Table,
    pub newcomers: &'a [String],
}
struct Active {
    file: File,
    header: Header,
    footer: Footer,
    size: usize,
}
pub struct ChunkWriter {
    _exclusive: File,

    root: PathBuf,
    session: u64,
    active: Option<Active>,
    index: u32,
    base: u32,
    last: Option<u64>,
    undo: usize,
    links: usize,
    ack_files: Option<Vec<PathBuf>>,
}
impl ChunkWriter {
    pub fn create(path: &Path) -> io::Result<Self> {
        fs::DirBuilder::new().mode(0o700).create(path)?;
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Self::new(path, start.as_nanos() as u64)
    }
    pub fn new(root: &Path, session: u64) -> io::Result<Self> {
        let exclusive = lock(root)?;
        if fs::read_dir(root)?.next().is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        Ok(Self {
            _exclusive: exclusive,
            root: root.to_owned(),
            session,
            active: None,
            index: 0,
            base: 0,
            last: None,
            undo: 0,
            links: 0,
            ack_files: None,
        })
    }
    pub(super) fn will_open_new_chunk(&self, beat: u64) -> bool {
        match (self.last, self.active.as_ref()) {
            (Some(prev), Some(a)) => rotate_before(prev, beat, a.size + 7 + a.footer.bitmap.len()),
            _ => self.index > 0,
        }
    }
    pub fn append(&mut self, r: &PinotRecorder, f: &BeatRecord) -> io::Result<()> {
        // The sender may have promoted a disk picture independently
        // of the live step. Take spatial bytes from that exact stored
        // record and logical text from the original operation list.
        let stored = r.current_block().records.last().ok_or_else(invalid)?;
        if stored.beat_in_block != f.beat_in_block {
            return Err(invalid());
        }
        let mut anchored: Option<BeatRecord> = None;
        if self.will_open_new_chunk(r.beat)
            && !stored.is_keyframe()
            && (stored.flags & crate::pinot::block::flags::LIVE_STEP) != 0
            && r.spatial_curr.h_spatial > 0
        {
            if let Some(&(_, kb, ki)) = r.full_locations.last() {
                let blk = r.sealed_blocks().get(kb).unwrap_or(r.current_block());
                if let Some(kf) = blk.records.get(ki).and_then(|rec| rec.keyframe.as_ref()) {
                    let mut kf_grid = crate::pinot::layers::Screen::new(kf.spatial_h, kf.term_cols);
                    crate::pinot::rle::read_full(&mut kf_grid, &kf.spatial_snapshot)
                        .map_err(|_| invalid())?;
                    let direct = crate::pinot::rotation::direct(
                        &mut kf_grid,
                        &r.spatial_curr.grid,
                        None,
                        false,
                        None,
                    );
                    let mut copy = stored.clone();
                    copy.flags &= !crate::pinot::block::flags::LIVE_STEP;
                    copy.ops.retain(|op| {
                        !matches!(
                            op,
                            crate::pinot::block::BeatOp::SpatialXor(_)
                                | crate::pinot::block::BeatOp::SpatialRotate { .. }
                        )
                    });
                    if let Some(d) = copy.differential.as_mut() {
                        d.diff_from_kf = direct;
                    }
                    anchored = Some(copy);
                }
            }
        }
        self.write(Source {
            beat: r.beat,
            initial: (r.initial_rows(), r.initial_cols(), r.logical.inherited_rows),
            stored: anchored.as_ref().unwrap_or(stored),
            transport: f,
            stream: if anchored.is_some() { 0 } else { r.stream_bytes },
            undo: r.undo.bytes(),
            links: &r.logical.osc8,
            newcomers: r.glyphs.newcomers(),
        })
    }
    pub(super) fn write(&mut self, source: Source<'_>) -> io::Result<()> {
        let Source {
            beat,
            initial: (rows, cols, inherited),
            stored,
            transport: f,
            stream,
            undo,
            links,
            newcomers,
        } = source;
        if self.last.is_some_and(|last| beat <= last)
            || (self.last.is_none() && !stored.is_keyframe())
            || beat % u64::from(BLOCK_BEATS) != u64::from(f.beat_in_block)
        {
            return Err(invalid());
        }
        if let (Some(prev), Some(a)) = (self.last, self.active.as_ref()) {
            if rotate_before(prev, beat, a.size + 7 + a.footer.bitmap.len()) {
                self.rotate()?;
            }
        }
        if stored.is_keyframe() {
            self.base = self.index
        }
        let mut chunk_prefix = Vec::new();
        if self.active.is_none() {
            let carry_newcomers = !stored.is_keyframe() && !newcomers.is_empty();
            if carry_newcomers {
                // Exclude any newcomers minted on this very beat so they aren't duplicated.
                let prior_len = newcomers.len().saturating_sub(stored.glyph_adds.len());
                if prior_len > 0 {
                    encode_string_list(&newcomers[..prior_len], &mut chunk_prefix);
                }
            }
            let header = Header {
                session: self.session,
                index: self.index,
                base: self.base,
                window: beat / WINDOW,
                ns: beat.checked_mul(BEAT_NS).ok_or_else(invalid)?,
                rows,
                cols,
                inherited,
                flags: if chunk_prefix.is_empty() { 0 } else { FLAG_KF_NEWCOMERS },
            };
            let file = unique(&self.root.join(header.name()))?;
            self.active = Some(Active {
                file,
                header,
                size: HEADER,
                footer: Footer::default(),
            });
        }
        let a = self.active.as_mut().unwrap();
        let delta = beat - a.header.ns / BEAT_NS;
        let mut body = Vec::new();
        put_varint(&mut body, delta);

        bytes(&mut body, &undo[self.undo..]);

        put_varint(&mut body, (links.len() - self.links) as u64);
        for i in self.links..links.len() {
            bytes(&mut body, links.resolve(i as u32 + 1).as_bytes())
        }
        stored.encode_chunk(&mut body, &f.ops, stream);
        let mut len = Vec::new();
        put_varint(&mut len, body.len() as u64);
        let written = chunk_prefix.len() + len.len() + body.len();
        if a.size == HEADER {
            a.header.write(&mut a.file)?;
            if !chunk_prefix.is_empty() {
                a.file.write_all(&chunk_prefix)?;
            }
        }
        a.file.write_all(&len)?;
        a.file.write_all(&body)?;
        a.footer.mark_frame(stored.is_keyframe());
        a.size += written;
        self.last = Some(beat);
        self.undo = undo.len();
        self.links = links.len();
        if split_after(beat, a.size + 7 + a.footer.bitmap.len()) {
            self.rotate()?
        }
        Ok(())
    }
    // Only the receiving relay publishes a durable ACK. Rotations stay
    // buffered. Save file names until its next batch checkpoint.
    pub(super) fn track_ack(&mut self) {
        self.ack_files.get_or_insert_with(Vec::new);
    }
    pub(super) fn checkpoint(&mut self) -> io::Result<()> {
        let Some(paths) = &mut self.ack_files else {
            return Ok(());
        };
        for path in paths.iter() {
            OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?
                .sync_all()?;
        }
        if let Some(a) = &self.active {
            a.file.sync_all()?;
        }
        self._exclusive.sync_all()?;
        if let Some(parent) = self.root.parent() {
            File::open(parent)?.sync_all()?;
        }
        paths.clear();
        Ok(())
    }
    pub fn seal(&mut self) -> io::Result<()> {
        self.rotate()
    }
    fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut a) = self.active.take() {
            a.footer.write(&mut a.file)?;
            if let Some(files) = &mut self.ack_files {
                files.push(self.root.join(a.header.name()));
            }
            self.index = self.index.checked_add(1).ok_or_else(invalid)?;
        }
        Ok(())
    }
}

impl ChunkWriter {
    // A replacement relay resumes the writer at the last whole beat.
    // Only a torn, unsealed suffix can be discarded.
    pub(super) fn resume(root: &Path, session: u64) -> io::Result<(Self, PinotArchive, u64)> {
        let exclusive = lock(root)?;
        let mut files = load(root)?;
        let archive = assemble(&mut files, false)?;
        let last = files.pop().ok_or_else(invalid)?;
        if last.h.session != session {
            return Err(invalid());
        }
        let beat = last.frames.last().ok_or_else(invalid)?.beat;
        let mut index = last.h.index;
        let base = if last.frames.iter().any(|f| f.record.is_keyframe()) {
            index
        } else {
            last.h.base
        };
        let active = if last.dirty {
            let file = OpenOptions::new()
                .append(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&last.path)?;
            if file.metadata()?.len() != last.complete as u64 {
                file.set_len(last.complete as u64)?;
            }
            Some(Active {
                file,
                header: last.h,
                footer: last.footer,
                size: last.complete,
            })
        } else {
            index = index.checked_add(1).ok_or_else(invalid)?;
            None
        };
        Ok((
            Self {
                _exclusive: exclusive,
                root: root.to_owned(),
                session,
                active,
                index,
                base,
                last: Some(beat),
                undo: archive.undo.byte_len() as usize,
                links: archive.logical.osc8.len(),
                ack_files: None,
            },
            archive,
            beat,
        ))
    }
}
