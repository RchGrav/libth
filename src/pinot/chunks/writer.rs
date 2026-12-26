use super::*;
use crate::pinot::{
    block::{flags, KeyframeHeader},
    glyphs::GlyphSnapshot,
    layers::Screen,
    rle::encode_spatial_keyframe,
};

pub(super) struct SpareState {
    pub active_thalt: u32,
    pub term_rows: u16,
    pub term_cols: u16,
    pub spatial_h: u16,
    pub spatial_flags: u8,
    pub mouse_mode: u8,
    pub grid: Screen,
    pub glyphs: GlyphSnapshot,
}

impl SpareState {
    pub(super) fn capture(
        sp: &crate::pinot::layers::SpatialState,
        glyphs: &crate::pinot::glyphs::GlyphTable,
        active_thalt: u32,
        mouse_mode: u8,
    ) -> Self {
        Self {
            active_thalt,
            term_rows: sp.term_rows,
            term_cols: sp.term_cols,
            spatial_h: sp.h_spatial,
            spatial_flags: sp.flags,
            mouse_mode,
            grid: sp.grid.clone(),
            glyphs: glyphs.snapshot(),
        }
    }
}

pub(super) struct Source<'a> {
    pub beat: u64,
    pub initial: (u16, u16, u16),
    pub active_thalt: u32,
    pub stored: &'a BeatRecord,
    pub transport: &'a BeatRecord,
    pub stream: usize,
    pub undo: &'a [u8],
    pub links: &'a crate::pinot::logical::Osc8Table,
    pub newcomers: &'a [String],
    pub spare: Option<SpareState>,
}

struct Active {
    file: File,
    path: PathBuf,
    header: Header,
    chunk_prefix: Vec<u8>,
    raw_body: Vec<u8>,
    footer: Footer,
    size: usize,
    has_keyframe: bool,
    last_frame_start: usize,
    last_frame_prefix: Vec<u8>,
    last_frame_record: Option<(BeatRecord, Vec<crate::pinot::block::BeatOp>, usize)>,
    last_spare: Option<SpareState>,
}

pub struct ChunkWriter {
    _exclusive: File,
    root: PathBuf,
    session: u64,
    active: Option<Active>,
    index: u32,
    base: u32,
    kf_major: u32,
    spare_minor: u16,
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
            kf_major: 0,
            spare_minor: 0,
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
        // record and keep all reversible logical and step operations intact.
        let stored = r.current_block().records.last().ok_or_else(invalid)?;
        if stored.beat_in_block != f.beat_in_block {
            return Err(invalid());
        }
        let mut anchored: Option<BeatRecord> = None;
        if self.will_open_new_chunk(r.beat)
            && !stored.is_keyframe()
            && (stored.flags & flags::LIVE_STEP) != 0
            && r.spatial_curr.h_spatial > 0
        {
            if let Some(&(_, kb, ki)) = r.full_locations.last() {
                let blk = r.sealed_blocks().get(kb).unwrap_or(r.current_block());
                if let Some(kf) = blk.records.get(ki).and_then(|rec| rec.keyframe.as_ref()) {
                    let mut kf_grid = Screen::new(kf.spatial_h, kf.term_cols);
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
                    copy.flags &= !flags::LIVE_STEP;
                    if let Some(d) = copy.differential.as_mut() {
                        d.diff_from_kf = direct;
                    }
                    anchored = Some(copy);
                }
            }
        }
        let has_kf = self.active.as_ref().is_some_and(|a| a.has_keyframe);
        let need_spare = !stored.is_keyframe() && (!has_kf || self.will_open_new_chunk(r.beat));
        let spare = need_spare.then(|| {
            SpareState::capture(&r.spatial_curr, &r.glyphs, r.active_thalt, r.mouse_mode)
        });
        self.write(Source {
            beat: r.beat,
            initial: (r.initial_rows(), r.initial_cols(), r.logical.inherited_rows),
            active_thalt: r.active_thalt,
            stored: anchored.as_ref().unwrap_or(stored),
            transport: f,
            stream: if anchored.is_some() { 0 } else { r.stream_bytes },
            undo: r.undo.bytes(),
            links: &r.logical.osc8,
            newcomers: r.glyphs.newcomers(),
            spare,
        })
    }

    pub(super) fn write(&mut self, source: Source<'_>) -> io::Result<()> {
        let Source {
            beat,
            initial: (rows, cols, inherited),
            active_thalt,
            stored,
            transport: f,
            stream,
            undo,
            links,
            newcomers,
            spare,
        } = source;
        if self.last.is_some_and(|last| beat <= last)
            || (self.last.is_none() && !stored.is_keyframe())
            || beat % u64::from(BLOCK_BEATS) != u64::from(f.beat_in_block)
        {
            return Err(invalid());
        }
        if let (Some(prev), Some(a)) = (self.last, self.active.as_ref()) {
            if rotate_before(prev, beat, a.size + 7 + a.footer.bitmap.len()) {
                self.rotate(true)?;
            }
        }
        if stored.is_keyframe() {
            self.base = self.index;
            if let Some(kf) = stored.keyframe.as_ref() {
                if !stored.is_spare_keyframe() {
                    self.kf_major = kf.kf_major;
                    self.spare_minor = 0;
                }
            }
        }
        let mut chunk_prefix = Vec::new();
        if self.active.is_none() {
            let carry_newcomers = !stored.is_keyframe() && !newcomers.is_empty();
            if carry_newcomers {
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
                active_thalt: active_thalt.min(u16::MAX as u32) as u16,
                flags: if chunk_prefix.is_empty() { 0 } else { FLAG_KF_NEWCOMERS },
            };
            let path = self.root.join(header.name());
            let file = unique(&path)?;
            self.active = Some(Active {
                file,
                path,
                header,
                chunk_prefix: chunk_prefix.clone(),
                raw_body: Vec::new(),
                footer: Footer::default(),
                size: HEADER,
                has_keyframe: false,
                last_frame_start: 0,
                last_frame_prefix: Vec::new(),
                last_frame_record: None,
                last_spare: None,
            });
        }
        let a = self.active.as_mut().unwrap();
        let delta = beat - a.header.ns / BEAT_NS;
        let mut prefix = Vec::new();
        put_varint(&mut prefix, delta);
        bytes(&mut prefix, &undo[self.undo..]);
        put_varint(&mut prefix, (links.len() - self.links) as u64);
        for i in self.links..links.len() {
            bytes(&mut prefix, links.resolve(i as u32 + 1).as_bytes());
        }
        let mut body = prefix.clone();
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
        a.last_frame_start = a.raw_body.len();
        a.raw_body.extend_from_slice(&len);
        a.raw_body.extend_from_slice(&body);
        a.footer.mark_frame(stored.is_keyframe());
        a.size += written;
        if stored.is_keyframe() {
            a.has_keyframe = true;
            a.last_frame_prefix.clear();
            a.last_frame_record = None;
            a.last_spare = None;
        } else if !a.has_keyframe {
            a.last_frame_prefix = prefix;
            a.last_frame_record = Some((stored.clone(), f.ops.clone(), stream));
            a.last_spare = spare;
        }
        self.last = Some(beat);
        self.undo = undo.len();
        self.links = links.len();
        if split_after(beat, a.size + 7 + a.footer.bitmap.len()) {
            self.rotate(true)?;
        }
        Ok(())
    }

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
        let emit_spare = self
            .active
            .as_ref()
            .is_some_and(|a| !a.has_keyframe && a.size + 7 + a.footer.bitmap.len() >= MIN_ROTATE_BYTES);
        self.rotate(emit_spare)
    }

    fn rotate(&mut self, allow_spare: bool) -> io::Result<()> {
        let Some(mut a) = self.active.take() else {
            return Ok(());
        };
        if allow_spare && !a.has_keyframe {
            if let (Some((mut rec, ops, _)), Some(st)) = (a.last_frame_record.take(), a.last_spare.take()) {
                self.spare_minor = self.spare_minor.saturating_add(1);
                let (head, tail_b, undo_off) = rec
                    .differential
                    .take()
                    .map_or((0, 0, 1), |d| (d.logical_line_head, d.logical_tail_bytes, d.undo_arena_offset));
                rec.keyframe = Some(KeyframeHeader {
                    kf_major: self.kf_major,
                    kf_minor: self.spare_minor,
                    logical_line_head: head,
                    logical_tail_bytes: tail_b,
                    undo_arena_offset: undo_off,
                    active_thalt: st.active_thalt,
                    term_rows: st.term_rows,
                    term_cols: st.term_cols,
                    spatial_h: st.spatial_h,
                    spatial_flags: st.spatial_flags,
                    mouse_mode: st.mouse_mode,
                    spatial_snapshot: encode_spatial_keyframe(&st.grid),
                });
                rec.flags = (rec.flags & !(flags::DIFFERENTIAL | flags::LIVE_STEP))
                    | flags::KEYFRAME
                    | flags::SPARE_KEYFRAME;
                rec.glyphs = (!st.glyphs.entries.is_empty()).then_some(st.glyphs);
                rec.glyph_adds.clear();
                rec.mouse_mode = None;
                let mut body = a.last_frame_prefix.clone();
                rec.encode_chunk(&mut body, &ops, 0);
                let mut len = Vec::new();
                put_varint(&mut len, body.len() as u64);
                a.raw_body.truncate(a.last_frame_start);
                a.raw_body.extend_from_slice(&len);
                a.raw_body.extend_from_slice(&body);
                if a.footer.frames > 0 {
                    let idx = a.footer.frames - 1;
                    a.footer.bitmap[idx / 8] |= 1 << (idx % 8);
                }
                self.base = a.header.index;
            }
        }
        let mut h = a.header.clone();
        let body = match crate::zstd_native::compress(&a.raw_body, crate::pinot::archive::PINOT_ZSTD_LEVEL).map_err(|_| invalid())? {
            Some(comp) => {
                h.flags |= FLAG_CHUNK_ZSTD;
                comp
            }
            None => {
                h.flags &= !FLAG_CHUNK_ZSTD;
                a.raw_body
            }
        };
        drop(a.file);
        let temp = a.path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = unique(&temp)?;
        let res = (|| {
            h.write(&mut file)?;
            if !a.chunk_prefix.is_empty() { file.write_all(&a.chunk_prefix)?; }
            file.write_all(&body)?;
            a.footer.write(&mut file)?;
            file.sync_all()?;
            fs::rename(&temp, &a.path)
        })();
        if res.is_err() { let _ = fs::remove_file(&temp); }
        res?;
        if let Some(files) = &mut self.ack_files { files.push(a.path); }
        self.index = self.index.checked_add(1).ok_or_else(invalid)?;
        Ok(())
    }
}

impl ChunkWriter {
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
        let (mut kf_major, mut spare_minor) = (0u32, 0u16);
        for c in files.iter().chain(std::iter::once(&last)) {
            for f in &c.frames {
                if let Some(kf) = &f.record.keyframe {
                    if f.record.is_spare_keyframe() { spare_minor = spare_minor.max(kf.kf_minor); }
                    else { kf_major = kf.kf_major; spare_minor = 0; }
                }
            }
        }
        let has_kf = last.frames.iter().any(|f| f.record.is_keyframe());
        let base = if has_kf { index } else { last.h.base };
        let active = if last.dirty {
            let mut chunk_prefix = Vec::new();
            if (last.h.flags & FLAG_KF_NEWCOMERS) != 0 {
                encode_string_list(&last.prior_newcomers, &mut chunk_prefix);
            }
            let mut raw_body = Vec::new();
            let mut last_frame_start = 0;
            let mut last_frame_prefix = Vec::new();
            let mut last_frame_record = None;
            for (fi, f) in last.frames.iter().enumerate() {
                last_frame_start = raw_body.len();
                let mut payload = f.prefix.clone();
                f.record.encode(&mut payload);
                put_varint(&mut raw_body, payload.len() as u64);
                raw_body.extend_from_slice(&payload);
                if fi + 1 == last.frames.len() && !has_kf {
                    last_frame_prefix = f.prefix.clone();
                    last_frame_record = Some((f.record.clone(), f.record.ops.clone(), 0));
                }
            }
            let file = OpenOptions::new().append(true).custom_flags(libc::O_NOFOLLOW).open(&last.path)?;
            if file.metadata()?.len() != last.complete as u64 { file.set_len(last.complete as u64)?; }
            let last_spare = if !has_kf {
                let mut p = crate::pinot::player::PinotPlayer::from_archive(archive.clone());
                p.seek_beat(beat).ok().map(|_| {
                    SpareState::capture(&p.spatial, &p.glyphs, p.active_thalt, p.mouse_mode)
                })
            } else {
                None
            };
            Some(Active {
                file,
                path: last.path,
                header: last.h,
                chunk_prefix,
                raw_body,
                footer: last.footer,
                size: last.complete,
                has_keyframe: has_kf,
                last_frame_start,
                last_frame_prefix,
                last_frame_record,
                last_spare,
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
                kf_major,
                spare_minor,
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
