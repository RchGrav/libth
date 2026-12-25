//! Persistent local disk spool of `PNK2` blocks, `PNLG` `LOGICAL_ARENA`, and
//! `PNUN` `UNDO_ARENA` snapshots with monotonic `confirmed_offset` watermark acks.

use super::archive::PinotArchive;
use super::block::PinotBlock;
use super::logical::LogicalArena;
use super::undo::UndoArena;
use super::{get_varint, put_varint, Codec};
use crate::{Error, Result};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpoolKind {
    BlockPnk2 = 0,
    LogicalArena = 1,
    UndoArena = 2,
    SealGroup = 3,
    SidecarZst = 4,
}

impl SpoolKind {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::BlockPnk2),
            1 => Some(Self::LogicalArena),
            2 => Some(Self::UndoArena),
            3 => Some(Self::SealGroup),
            4 => Some(Self::SidecarZst),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpoolChunk {
    pub offset: u64,
    pub kind: SpoolKind,
    pub data: Vec<u8>,
}

pub struct SpoolDir {
    dir: PathBuf,
    rows: u16,
    cols: u16,
    codec: Codec,
    confirmed: u64,
    next_offset: u64,
    entries: BTreeMap<u64, SpoolKind>,
}

impl SpoolDir {
    pub fn open_or_create(dir: &Path, rows: u16, cols: u16, codec: Codec) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }

        let meta_path = dir.join("meta.bin");
        let (eff_rows, eff_cols, eff_codec) = if meta_path.exists() {
            let b = fs::read(&meta_path)?;
            if b.len() >= 5 {
                (
                    u16::from_le_bytes([b[0], b[1]]),
                    u16::from_le_bytes([b[2], b[3]]),
                    Codec::from_u8(b[4]).unwrap_or(codec),
                )
            } else {
                write_meta(&meta_path, rows, cols, codec)?;
                (rows, cols, codec)
            }
        } else {
            write_meta(&meta_path, rows, cols, codec)?;
            (rows, cols, codec)
        };

        let ack_path = dir.join("ack.offset");
        let confirmed = if ack_path.exists() {
            let b = fs::read(&ack_path)?;
            if b.len() == 8 { u64::from_le_bytes(b.try_into().unwrap()) } else { 0 }
        } else {
            0
        };

        let mut entries = BTreeMap::new();
        let mut max_off = confirmed;
        for ent in fs::read_dir(dir)? {
            let ent = ent?;
            let name = ent.file_name();
            if let Some((off, kind)) = parse_chunk_name(&name.to_string_lossy()) {
                entries.insert(off, kind);
                if off > max_off { max_off = off; }
            }
        }

        Ok(Self {
            dir: dir.to_path_buf(),
            rows: eff_rows,
            cols: eff_cols,
            codec: eff_codec,
            confirmed,
            next_offset: max_off.saturating_add(1),
            entries,
        })
    }

    pub fn dir(&self) -> &Path { &self.dir }
    pub const fn confirmed_offset(&self) -> u64 { self.confirmed }
    pub fn unacked_count(&self) -> usize { self.entries.range((self.confirmed.saturating_add(1))..).count() }
    pub const fn next_offset(&self) -> u64 { self.next_offset }
    pub fn chunk_count(&self) -> usize { self.entries.len() }

    pub fn append_raw(&mut self, kind: SpoolKind, data: Vec<u8>) -> io::Result<SpoolChunk> {
        let offset = self.next_offset;
        self.next_offset = self.next_offset.saturating_add(1);
        let path = self.chunk_path(offset, kind);
        write_atomic(&path, &data)?;
        self.entries.insert(offset, kind);
        Ok(SpoolChunk { offset, kind, data })
    }

    pub fn store_at(&mut self, offset: u64, kind: SpoolKind, data: &[u8]) -> io::Result<u64> {
        if !self.entries.contains_key(&offset) {
            write_atomic(&self.chunk_path(offset, kind), data)?;
            self.entries.insert(offset, kind);
        }
        if offset >= self.next_offset {
            self.next_offset = offset.saturating_add(1);
        }
        if offset > self.confirmed {
            self.confirmed = offset;
            write_atomic(&self.dir.join("ack.offset"), &self.confirmed.to_le_bytes())?;
        }
        Ok(self.confirmed)
    }

    pub fn append_block(&mut self, block: &PinotBlock) -> io::Result<SpoolChunk> {
        self.append_raw(SpoolKind::BlockPnk2, block.encode())
    }

    pub fn append_logical(&mut self, logical: &LogicalArena) -> io::Result<SpoolChunk> {
        self.append_raw(SpoolKind::LogicalArena, logical.encode())
    }

    pub fn append_undo(&mut self, undo: &UndoArena) -> io::Result<SpoolChunk> {
        self.append_raw(SpoolKind::UndoArena, undo.encode())
    }

    /// Persist an atomic `PNK2 + PNLG + PNUN` seal group as a single offset.
    pub fn append_seal(
        &mut self,
        block: Option<&PinotBlock>,
        logical: &LogicalArena,
        undo: &UndoArena,
    ) -> io::Result<SpoolChunk> {
        self.append_raw(SpoolKind::SealGroup, encode_seal_group(block, logical, undo))
    }

    /// Validate that a received spool chunk decodes cleanly before publishing it.
    pub fn validate_chunk(kind: SpoolKind, data: &[u8]) -> Result<()> {
        match kind {
            SpoolKind::BlockPnk2 => {
                PinotBlock::decode(data)?;
            }
            SpoolKind::LogicalArena => {
                LogicalArena::decode(data)?;
            }
            SpoolKind::UndoArena => {
                UndoArena::decode(data)?;
            }
            SpoolKind::SealGroup => {
                decode_seal_group(data)?;
            }
            SpoolKind::SidecarZst => {
                crate::zstd_native::decompress_concatenated(data, 64 << 20)?;
            }
        }
        Ok(())
    }

    /// Idempotently store a chunk and advance `confirmed` only across contiguous offsets.
    /// Duplicates at `offset <= self.confirmed` return the current durable watermark without mutating disk.
    pub fn store_contiguous(&mut self, offset: u64, kind: SpoolKind, data: &[u8]) -> io::Result<u64> {
        if offset <= self.confirmed {
            return Ok(self.confirmed);
        }
        if !self.entries.contains_key(&offset) {
            write_atomic(&self.chunk_path(offset, kind), data)?;
            self.entries.insert(offset, kind);
        }
        if offset >= self.next_offset {
            self.next_offset = offset.saturating_add(1);
        }
        let prev = self.confirmed;
        if self.confirmed == 0 && self.entries.len() == 1 {
            self.confirmed = offset;
        }
        while self.entries.contains_key(&self.confirmed.saturating_add(1)) {
            self.confirmed = self.confirmed.saturating_add(1);
        }
        if self.confirmed != prev {
            write_atomic(&self.dir.join("ack.offset"), &self.confirmed.to_le_bytes())?;
        }
        Ok(self.confirmed)
    }

    pub fn pending_since(&self, confirmed: u64) -> io::Result<Vec<SpoolChunk>> {
        let mut out = Vec::new();
        for (&offset, &kind) in self.entries.range(confirmed.saturating_add(1)..) {
            out.push(SpoolChunk { offset, kind, data: fs::read(self.chunk_path(offset, kind))? });
        }
        Ok(out)
    }

    pub fn ack_durable(&mut self, confirmed: u64) -> io::Result<usize> {
        if confirmed > self.confirmed {
            self.confirmed = confirmed;
            write_atomic(&self.dir.join("ack.offset"), &self.confirmed.to_le_bytes())?;
        }
        let drop_keys: Vec<(u64, SpoolKind)> = self.entries.range(..=self.confirmed).map(|(&o, &k)| (o, k)).collect();
        let mut pruned = 0usize;
        for (off, kind) in drop_keys {
            let path = self.chunk_path(off, kind);
            if path.exists() {
                fs::remove_file(&path)?;
                pruned += 1;
            }
            self.entries.remove(&off);
        }
        Ok(pruned)
    }

    /// Assemble all persisted `PNK2` blocks and decode ONLY the final complete
    /// `PNLG` and `PNUN` snapshots once (skipping superseded snapshots).
    pub fn assemble_archive(&self) -> Result<PinotArchive> {
        let mut logical_src: Option<(u64, SpoolKind)> = None;
        let mut undo_src: Option<(u64, SpoolKind)> = None;
        for (&offset, &kind) in self.entries.iter().rev() {
            if logical_src.is_some() && undo_src.is_some() {
                break;
            }
            match kind {
                SpoolKind::LogicalArena if logical_src.is_none() => logical_src = Some((offset, kind)),
                SpoolKind::UndoArena if undo_src.is_none() => undo_src = Some((offset, kind)),
                SpoolKind::SealGroup if logical_src.is_none() || undo_src.is_none() => {
                    let flags = fs::read(self.chunk_path(offset, kind))
                        .ok()
                        .and_then(|b| b.first().copied())
                        .unwrap_or(0);
                    if logical_src.is_none() && (flags & 2) != 0 {
                        logical_src = Some((offset, kind));
                    }
                    if undo_src.is_none() && (flags & 4) != 0 {
                        undo_src = Some((offset, kind));
                    }
                }
                _ => {}
            }
        }

        let mut logical = LogicalArena::default();
        let mut undo = UndoArena::new();
        if let Some((off, kind)) = logical_src {
            let data = fs::read(self.chunk_path(off, kind)).map_err(|_| Error::Io)?;
            if kind == SpoolKind::LogicalArena {
                logical = LogicalArena::decode(&data)?;
            } else {
                let (_, lg, un) = decode_seal_group(&data)?;
                if let Some(l) = lg { logical = l; }
                if undo_src == Some((off, kind)) {
                    if let Some(u) = un { undo = u; }
                }
            }
        }
        if let Some((off, kind)) = undo_src {
            if undo_src != logical_src {
                let data = fs::read(self.chunk_path(off, kind)).map_err(|_| Error::Io)?;
                if kind == SpoolKind::UndoArena {
                    undo = UndoArena::decode(&data)?;
                } else if let Some(u) = decode_seal_group(&data)?.2 {
                    undo = u;
                }
            }
        }

        let mut blocks_by_idx: BTreeMap<u32, PinotBlock> = BTreeMap::new();
        for (&offset, &kind) in &self.entries {
            match kind {
                SpoolKind::BlockPnk2 => {
                    let data = fs::read(self.chunk_path(offset, kind)).map_err(|_| Error::Io)?;
                    let blk = PinotBlock::decode(&data)?;
                    blocks_by_idx.insert(blk.block_index, blk);
                }
                SpoolKind::SealGroup => {
                    let data = fs::read(self.chunk_path(offset, kind)).map_err(|_| Error::Io)?;
                    if let Some(blk) = decode_seal_block_only(&data)? {
                        blocks_by_idx.insert(blk.block_index, blk);
                    }
                }
                SpoolKind::LogicalArena | SpoolKind::UndoArena | SpoolKind::SidecarZst => {}
            }
        }

        let mut arch = PinotArchive::new(self.rows, self.cols, self.codec);
        let mut max_beat = 0u64;
        for blk in blocks_by_idx.into_values() {
            if let Some(last) = blk.records.last() {
                let abs = u64::from(blk.block_index) * u64::from(super::BLOCK_BEATS) + u64::from(last.beat_in_block);
                if abs > max_beat { max_beat = abs; }
            }
            arch.blocks.push(blk);
        }
        arch.total_beats = if arch.blocks.is_empty() { 0 } else { max_beat.saturating_add(1) };
        arch.logical = logical;
        arch.undo = undo;
        arch.rebuild_kf_newcomers();
        Ok(arch)
    }

    fn chunk_path(&self, offset: u64, kind: SpoolKind) -> PathBuf {
        self.dir.join(format!("c_{offset:016x}_{}.bin", kind as u8))
    }
}

pub type DecodedSeal = (Option<PinotBlock>, Option<LogicalArena>, Option<UndoArena>);

/// Encode an atomic `SealGroup` carrying optional `PNK2` block plus `PNLG` and `PNUN`.
pub fn encode_seal_group(
    block: Option<&PinotBlock>,
    logical: &LogicalArena,
    undo: &UndoArena,
) -> Vec<u8> {
    let mut flags = 0u8;
    let blk_b = block.map(PinotBlock::encode);
    if blk_b.is_some() { flags |= 1; }
    let lg_b = logical.encode();
    flags |= 2;
    let un_b = undo.encode();
    flags |= 4;
    let mut out = Vec::with_capacity(
        1 + blk_b.as_ref().map_or(0, |b| b.len() + 5) + lg_b.len() + un_b.len() + 10,
    );
    out.push(flags);
    if let Some(b) = &blk_b {
        put_varint(&mut out, b.len() as u64);
        out.extend_from_slice(b);
    }
    put_varint(&mut out, lg_b.len() as u64);
    out.extend_from_slice(&lg_b);
    put_varint(&mut out, un_b.len() as u64);
    out.extend_from_slice(&un_b);
    out
}

/// Decode only the optional `PNK2` block from a `SealGroup`, skipping `PNLG`/`PNUN`.
pub fn decode_seal_block_only(data: &[u8]) -> Result<Option<PinotBlock>> {
    let flags = *data.first().ok_or(Error::Corrupt)?;
    if (flags & !0x07) != 0 {
        return Err(Error::Corrupt);
    }
    if (flags & 1) == 0 {
        return Ok(None);
    }
    let (len, n) = get_varint(&data[1..]).ok_or(Error::Corrupt)?;
    let start = 1usize.checked_add(n).ok_or(Error::Corrupt)?;
    let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
    let end = start.checked_add(len).ok_or(Error::Corrupt)?;
    if end > data.len() {
        return Err(Error::Corrupt);
    }
    Ok(Some(PinotBlock::decode(&data[start..end])?))
}

/// Decode an atomic `SealGroup` payload written by [`encode_seal_group`].
pub fn decode_seal_group(data: &[u8]) -> Result<DecodedSeal> {
    let flags = *data.first().ok_or(Error::Corrupt)?;
    if (flags & !0x07) != 0 {
        return Err(Error::Corrupt);
    }
    let mut off = 1usize;
    let mut take_slice = || -> Result<&[u8]> {
        let (len, n) = get_varint(&data[off..]).ok_or(Error::Corrupt)?;
        off = off.checked_add(n).ok_or(Error::Corrupt)?;
        let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
        let end = off.checked_add(len).ok_or(Error::Corrupt)?;
        if end > data.len() {
            return Err(Error::Corrupt);
        }
        let s = &data[off..end];
        off = end;
        Ok(s)
    };
    let blk = if (flags & 1) != 0 {
        Some(PinotBlock::decode(take_slice()?)?)
    } else {
        None
    };
    let lg = if (flags & 2) != 0 {
        Some(LogicalArena::decode(take_slice()?)?)
    } else {
        None
    };
    let un = if (flags & 4) != 0 {
        Some(UndoArena::decode(take_slice()?)?)
    } else {
        None
    };
    if off != data.len() {
        return Err(Error::Corrupt);
    }
    Ok((blk, lg, un))
}

fn write_meta(path: &Path, rows: u16, cols: u16, codec: Codec) -> io::Result<()> {
    let mut b = [0u8; 5];
    b[0..2].copy_from_slice(&rows.to_le_bytes());
    b[2..4].copy_from_slice(&cols.to_le_bytes());
    b[4] = codec as u8;
    write_atomic(path, &b)
}

fn parse_chunk_name(name: &str) -> Option<(u64, SpoolKind)> {
    let rest = name.strip_prefix("c_")?.strip_suffix(".bin")?;
    let (hex, kind_s) = rest.split_once('_')?;
    if hex.len() != 16 { return None; }
    Some((u64::from_str_radix(hex, 16).ok()?, SpoolKind::from_u8(kind_s.parse::<u8>().ok()?)?))
}

pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f: File = opts.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    Ok(())
}
