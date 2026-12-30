//! A linked process exposes an ordered list of immutable byte ranges. The
//! per-file u64 length is transport framing only. No archive is written.
use super::*;
use crate::io::Calls;
use std::collections::VecDeque;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) enum Change {
    Unchanged,
    Append,
    SealedTail { len: u64 },
    Replaced,
}

#[derive(PartialEq)]
pub(super) struct ChunkFile {
    pub(super) start: u64,
    pub(super) ns: u64,
    pub(super) path: PathBuf,
    pub(super) len: u64,
    inode: u64,
    modified: SystemTime,
}

pub struct ChunkList {
    pub(super) files: Arc<Vec<ChunkFile>>,
    pub(super) origin: OnceLock<u64>,
    pub(super) decoded: Mutex<VecDeque<(usize, Arc<Chunk>)>>,
    // A linked sender can issue many small ranges from one file. Never pin
    // the entire directory's worth of file descriptors.
    descriptor: Mutex<Option<(usize, Arc<File>)>>,
    pub(super) remote: Option<Calls>,
    directory_stamp: Option<(u64, SystemTime)>,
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
        Self::open_session(&session(root, None)?)
    }
    pub(crate) fn open_session(dir: &Path) -> io::Result<Self> {
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir() {
            return Err(invalid());
        }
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
            let (Ok(i), Ok(ns)) = (i.parse::<u32>(), u64::from_str_radix(t, 16)) else {
                continue;
            };
            let m = e.metadata()?;
            files.push(ChunkFile {
                start: u64::from(i),
                ns,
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
        metrics::total(files.len());
        Ok(Self {
            files: Arc::new(files),
            directory_stamp: Some((meta.ino(), meta.modified()?)),
            origin: OnceLock::new(),
            decoded: Mutex::default(),
            descriptor: Mutex::default(),
            remote: None,
            size,
            generation,
        })
    }
    // A linked file has lengths but no directory. Read just the length
    // and the fixed header per range, then use the same decoder as disk.
    pub(crate) fn remote(calls: Calls, size: u64, cancel: &AtomicBool) -> crate::Result<Self> {
        let read = reader(calls);
        let mut files = Vec::new();
        let mut start = 0;
        let mut session = None;
        while start < size {
            if cancel.load(Ordering::Acquire) {
                return Err(crate::Error::Cancelled);
            }
            let mut bytes = [0; 8 + HEADER];
            if size - start < bytes.len() as u64 {
                return Err(crate::Error::Corrupt);
            }
            read(start, &mut bytes)?;
            let len = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            if len < HEADER as u64 || len > size - start - 8 || len > crate::MAX_PAYLOAD {
                return Err(crate::Error::Corrupt);
            }
            let h = Header::read(&bytes[8..]).map_err(|e| match e.kind() {
                io::ErrorKind::Unsupported => crate::Error::Unsupported,
                _ => crate::Error::Corrupt,
            })?;
            if *session.get_or_insert(h.session) != h.session {
                return Err(crate::Error::Corrupt);
            }
            files.push(ChunkFile {
                start,
                ns: h.ns,
                path: h.name().into(),
                len,
                inode: h.flags.into(),
                modified: UNIX_EPOCH,
            });
            start += 8 + len;
        }
        let origin = OnceLock::from(session.ok_or(crate::Error::NotFound)?);
        Ok(Self {
            files: Arc::new(files),
            directory_stamp: None,
            origin,
            decoded: Mutex::default(),
            descriptor: Mutex::default(),
            remote: Some(calls),
            size,
            generation: 0,
        })
    }
    // Tail reads the length at each range boundary and then the unseen
    // suffix. Learn the directory additions from those exact reads.
    pub(crate) fn append_reader(
        &mut self,
        calls: Calls,
    ) -> impl FnMut(u64, &mut [u8]) -> crate::Result<()> + '_ {
        let mut next = None;
        move |at, bytes| {
            reader(calls)(at, bytes)?;
            // Linked directories never leave their owning I/O thread.
            let files = Arc::get_mut(&mut self.files).ok_or(crate::Error::InvalidArg)?;
            let i = files.len() - 1;
            let last = &mut files[i];
            if bytes.len() == 8 && (at == last.start || at == last.start + 8 + last.len) {
                let len = u64::from_le_bytes(bytes[..].try_into().unwrap());
                if at == last.start {
                    if len != last.len {
                        self.decoded
                            .get_mut()
                            .unwrap_or_else(|e| e.into_inner())
                            .retain(|(idx, _)| *idx != i);
                        last.len = len;
                    }
                } else {
                    next = Some((at, len));
                }
            } else if let Some((start, len)) = next.take() {
                let h = Header::read(bytes).map_err(|_| crate::Error::Corrupt)?;
                files.push(ChunkFile {
                    start,
                    ns: h.ns,
                    path: h.name().into(),
                    len,
                    inode: h.flags.into(),
                    modified: UNIX_EPOCH,
                });
            }
            Ok(())
        }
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

    fn descriptor(&self, index: usize) -> io::Result<Arc<File>> {
        let mut slot = self.descriptor.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((i, f)) = slot.as_ref() {
            if *i == index {
                return Ok(Arc::clone(f));
            }
        }
        let file = &self.files[index];
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&file.path)?;
        let m = f.metadata()?;
        if !m.is_file() || m.ino() != file.inode {
            return Err(invalid());
        }
        let f = Arc::new(f);
        *slot = Some((index, Arc::clone(&f)));
        Ok(f)
    }

    /// A new chunk changes the directory. In-place growth changes the tail.
    /// Playback probes these two stamps only when a live refresh is requested.
    pub(crate) fn tail_changed(&self, dir: &Path) -> io::Result<bool> {
        let meta = dir.symlink_metadata()?;
        if self.directory_stamp != Some((meta.ino(), meta.modified()?)) {
            return Ok(true);
        }
        let last = self.files.last().ok_or_else(invalid)?;
        let meta = last.path.symlink_metadata()?;
        Ok(last.inode != meta.ino() || last.len != meta.len() || last.modified != meta.modified()?)
    }

    /// Copy only bounded cache references, sharing the immutable directory.
    pub(crate) fn local_fork(&self) -> Option<Self> {
        if self.remote.is_some() {
            return None;
        }
        let copy = Self {
            files: Arc::clone(&self.files),
            directory_stamp: self.directory_stamp,
            origin: self.origin.clone(),
            decoded: Mutex::default(),
            descriptor: Mutex::default(),
            remote: None,
            size: self.size,
            generation: self.generation,
        };
        copy.inherit_cache(self);
        Some(copy)
    }

    pub(crate) fn inherit_cache(&self, old: &Self) {
        if self.files.first() == old.files.first() {
            if let Some(&ns) = old.origin.get() {
                let _ = self.origin.set(ns);
            }
        }
        let old_slot = old
            .descriptor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((i, f)) = old_slot {
            if self
                .files
                .get(i)
                .is_some_and(|v| v.inode == old.files[i].inode && v.path == old.files[i].path)
            {
                *self.descriptor.lock().unwrap_or_else(|e| e.into_inner()) = Some((i, f));
            }
        }
        let entries = old
            .decoded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut cache = self.decoded.lock().unwrap_or_else(|e| e.into_inner());
        *cache = entries
            .into_iter()
            .filter(|(i, _)| self.files.get(*i) == old.files.get(*i))
            .collect();
    }

    pub fn read(&self, mut at: u64, mut buf: &mut [u8]) -> io::Result<()> {
        if at > self.size || buf.len() as u64 > self.size - at {
            return Err(invalid());
        }
        if let Some(calls) = self.remote {
            return reader(calls)(at, buf).map_err(|_| invalid());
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
                let f = self.descriptor(index)?;
                let n = (file.len - (offset - 8)).min(buf.len() as u64) as usize;
                f.read_exact_at(&mut buf[..n], offset - 8)?;
                metrics::read(n);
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
        metrics::read(buf.len());
        Ok(())
    }
}
#[cfg(test)]
pub(crate) fn receive(
    read: impl Fn(u64, &mut [u8]) -> crate::Result<()>,
    size: u64,
    dir: Option<&Path>,
) -> crate::Result<(PinotArchive, u64, tail::Tail)> {
    receive_with_cancel(read, size, dir, &AtomicBool::new(false))
}

#[cfg(test)]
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
        metrics::allocated(data.len());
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
