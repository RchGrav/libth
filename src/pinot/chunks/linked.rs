//! A linked process exposes an ordered list of immutable byte ranges. The
//! per-file u64 length is transport framing only. No archive is written.
use super::*;
use crate::io::Calls;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) enum Change {
    Unchanged,
    Append,
    SealedTail { len: u64 },
    Replaced,
}

#[derive(PartialEq)]
struct ChunkFile {
    start: u64,
    path: PathBuf,
    len: u64,
    inode: u64,
    modified: SystemTime,
}

pub struct ChunkList {
    files: Vec<ChunkFile>,
    pub size: u64,
    pub generation: u64,
}
impl ChunkList {
    pub(crate) fn data_bytes(&self) -> u64 {
        self.size - self.files.len() as u64 * 8
    }
    pub fn open(root: &Path) -> io::Result<Self> {
        if !root.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let dir = session(root, None)?;
        let mut files = Vec::new();
        for entry in fs::read_dir(dir)? {
            let e = entry?;
            if !e.file_type()?.is_file() {
                continue;
            }
            let name = e.file_name();
            let Some((i, t)) = name.to_str().and_then(|s| s.split_once('_')) else {
                continue;
            };
            let (Ok(i), Ok(_)) = (i.parse::<u32>(), u64::from_str_radix(t, 16)) else {
                continue;
            };
            let m = e.metadata()?;
            files.push(ChunkFile {
                start: u64::from(i),
                path: e.path(),
                len: m.len(),
                inode: m.ino(),
                modified: m.modified()?,
            });
        }
        files.sort_unstable_by_key(|f| f.start);
        let mut size = 0u64;
        let first_ino = files.first().ok_or_else(invalid)?.inode;
        let last_ino = files.last().ok_or_else(invalid)?.inode;
        for file in &mut files {
            file.start = size;
            size = size
                .checked_add(8)
                .and_then(|v| v.checked_add(file.len))
                .ok_or_else(invalid)?;
        }
        let mut generation = first_ino.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        generation ^= last_ino.rotate_left(17);
        generation ^= (files.len() as u64).rotate_left(33);
        generation ^= size.rotate_left(7);
        Ok(Self {
            files,
            size,
            generation,
        })
    }
    // Generation includes the total length and last inode. Neither is
    // stable over a rotation, and neither identifies a replaced middle file.
    pub(crate) fn change_since(&self, old: &Self) -> Change {
        let last = old.files.len() - 1;
        if self.files.len() <= last || self.files[..last] != old.files[..last] {
            return Change::Replaced;
        }
        let before = &old.files[last];
        let after = &self.files[last];
        let has_next = self.files.len() > old.files.len();
        if before == after {
            return if has_next {
                Change::Append
            } else {
                Change::Unchanged
            };
        }
        if before.path == after.path {
            if before.inode == after.inode && after.len > before.len {
                return Change::Append;
            }
            // Only the open file may be atomically compressed on rollover.
            // Tail verifies its complete frames before advancing the reader.
            if has_next && before.inode != after.inode {
                return Change::SealedTail { len: after.len };
            }
        }
        Change::Replaced
    }

    pub fn read(&self, mut at: u64, mut buf: &mut [u8]) -> io::Result<()> {
        if at > self.size || buf.len() as u64 > self.size - at {
            return Err(invalid());
        }
        while !buf.is_empty() {
            let index = self.files.partition_point(|v| v.start <= at) - 1;
            let file = &self.files[index];
            let offset = at - file.start;
            let n = if offset < 8 {
                let n = (8 - offset as usize).min(buf.len());
                buf[..n].copy_from_slice(&file.len.to_le_bytes()[offset as usize..][..n]);
                n
            } else {
                let f = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&file.path)?;
                let m = f.metadata()?;
                if !m.is_file() || m.ino() != file.inode {
                    return Err(invalid());
                }
                let n = (file.len - (offset - 8)).min(buf.len() as u64) as usize;
                f.read_exact_at(&mut buf[..n], offset - 8)?;
                n
            };
            buf = &mut buf[n..];
            at += n as u64;
        }
        Ok(())
    }
}
pub(crate) fn reader(calls: Calls) -> impl Fn(u64, &mut [u8]) -> crate::Result<()> {
    move |at: u64, buf: &mut [u8]| {
        if unsafe { (calls.read_at)(calls.ctx, 1, at, buf.as_mut_ptr().cast(), buf.len()) } != 0 {
            return Err(crate::Error::Io);
        }
        Ok(())
    }
}
pub(crate) fn receive(
    read: impl Fn(u64, &mut [u8]) -> crate::Result<()>,
    size: u64,
    dir: Option<&Path>,
) -> crate::Result<(PinotArchive, u64, tail::Tail)> {
    receive_with_cancel(read, size, dir, &AtomicBool::new(false))
}

pub(crate) fn receive_with_cancel(
    read: impl Fn(u64, &mut [u8]) -> crate::Result<()>,
    size: u64,
    dir: Option<&Path>,
    cancel: &AtomicBool,
) -> crate::Result<(PinotArchive, u64, tail::Tail)> {
    let mut last = 0;
    let mut at = 0;
    let mut files = vec![];
    while at < size {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::Error::Cancelled);
        }
        last = at;
        let mut buf = [0; 8];
        if size - at < 8 {
            return Err(crate::Error::Corrupt);
        }
        read(at, &mut buf)?;
        let n = u64::from_le_bytes(buf);
        at += 8;
        if n > size - at || n > crate::MAX_PAYLOAD {
            return Err(crate::Error::Corrupt);
        }
        let mut data = vec![0; n as usize];
        read(at, &mut data)?;
        at += n;
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::Error::Cancelled);
        }
        let h = Header::read(&data).map_err(|e| {
            if e.kind() == io::ErrorKind::Unsupported {
                crate::Error::Unsupported
            } else {
                crate::Error::Corrupt
            }
        })?;
        let chunk = Chunk::parse_with_cancel(
            dir.map_or_else(|| h.name().into(), |p| p.join(h.name())),
            &data,
            cancel,
        )
        .map_err(|e| {
            if e.kind() == io::ErrorKind::Interrupted {
                crate::Error::Cancelled
            } else {
                crate::Error::Corrupt
            }
        })?;
        files.push(chunk);
    }
    validate(&files).map_err(|_| crate::Error::Corrupt)?;
    let origin = files.first().ok_or(crate::Error::NotFound)?.h.session;
    let archive = assemble_with_cancel(&mut files, false, cancel).map_err(|e| {
        if e.kind() == io::ErrorKind::Interrupted {
            crate::Error::Cancelled
        } else {
            crate::Error::Corrupt
        }
    })?;
    let tail = tail::Tail::new(files.pop().unwrap(), last, size, &archive);
    Ok((archive, origin, tail))
}
