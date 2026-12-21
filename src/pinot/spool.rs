//! Persistent local disk spool of `PNK2` blocks, `PNLG` `LOGICAL_ARENA`, and
//! `PNUN` `UNDO_ARENA` snapshots with monotonic `confirmed_offset` watermark acks.

use super::archive::PinotArchive;
use super::block::PinotBlock;
use super::logical::LogicalArena;
use super::undo::UndoArena;
use super::Codec;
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
}

impl SpoolKind {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::BlockPnk2),
            1 => Some(Self::LogicalArena),
            2 => Some(Self::UndoArena),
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

    /// Assemble all persisted `PNK2` blocks and latest `PNLG`/`PNUN` arenas into `PINOT002`.
    pub fn assemble_archive(&self) -> Result<PinotArchive> {
        let mut blocks_by_idx: BTreeMap<u32, PinotBlock> = BTreeMap::new();
        let mut logical = LogicalArena::default();
        let mut undo = UndoArena::new();
        for (&offset, &kind) in &self.entries {
            let data = fs::read(self.chunk_path(offset, kind)).map_err(|_| Error::Io)?;
            match kind {
                SpoolKind::BlockPnk2 => {
                    let blk = PinotBlock::decode(&data)?;
                    blocks_by_idx.insert(blk.block_index, blk);
                }
                SpoolKind::LogicalArena => {
                    logical = LogicalArena::decode(&data)?;
                }
                SpoolKind::UndoArena => {
                    undo = UndoArena::decode(&data)?;
                }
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
        Ok(arch)
    }

    fn chunk_path(&self, offset: u64, kind: SpoolKind) -> PathBuf {
        self.dir.join(format!("c_{offset:016x}_{}.bin", kind as u8))
    }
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
