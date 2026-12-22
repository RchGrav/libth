//! File stamps and incremental append/tail refresh for `Recording`.

#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, File};
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::SystemTime;

#[cfg(not(target_arch = "wasm32"))]
use super::chunk::LEAD_IN;
#[cfg(not(target_arch = "wasm32"))]
use super::chunk::MAX_RAW;
#[cfg(not(target_arch = "wasm32"))]
use super::file::io;
#[cfg(not(target_arch = "wasm32"))]
use crate::{Error, Result};

/// Result of refreshing an on-disk or callback-backed `Recording`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefreshState {
    Unchanged,
    /// Only unsealed sidecars (`.closing`/`.tail`) and/or newly appended chunks changed.
    /// `sealed_chunks` is the number of previously indexed chunks guaranteed unchanged.
    TailOnly { sealed_chunks: usize },
    /// Full reload occurred (file replaced, truncated, finalized, or callback source).
    Reloaded,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn sidecar(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Io),
    };
    let mut data = Vec::new();
    let limit = MAX_RAW + LEAD_IN;
    if io(file.metadata())?.len() > limit as u64 {
        return Err(Error::BudgetExceeded);
    }
    io(file.take(limit as u64 + 1).read_to_end(&mut data))?;
    if data.len() > limit {
        return Err(Error::BudgetExceeded);
    }
    Ok(Some(data))
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) exists: bool,
    pub(crate) len: u64,
    pub(crate) mtime: Option<SystemTime>,
    #[cfg(unix)]
    pub(crate) ino: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileStamp {
    fn of(path: &Path) -> FileStamp {
        match fs::metadata(path) {
            Ok(m) => FileStamp {
                exists: true,
                len: m.len(),
                mtime: m.modified().ok(),
                #[cfg(unix)]
                ino: {
                    use std::os::unix::fs::MetadataExt;
                    m.ino()
                },
            },
            Err(_) => FileStamp {
                exists: false,
                len: 0,
                mtime: None,
                #[cfg(unix)]
                ino: 0,
            },
        }
    }

    pub(crate) fn same_inode(self, other: FileStamp) -> bool {
        #[cfg(unix)]
        {
            self.ino == other.ino
        }
        #[cfg(not(unix))]
        {
            let _ = (self, other);
            true
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stat_all(path: &Path) -> [FileStamp; 3] {
    [
        FileStamp::of(path),
        FileStamp::of(&beside(path, ".closing")),
        FileStamp::of(&beside(path, ".tail")),
    ]
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_refresh_incremental(
    path: &Path,
    old_stamps: [FileStamp; 3],
    new_stamps: [FileStamp; 3],
    end_ns: Option<u64>,
    src: &mut super::file::Src,
    entries: &mut Vec<super::file_index::Entry>,
    kept: &mut u64,
    live_chunks: &mut Vec<super::chunk::Chunk>,
    cache: &mut Vec<super::chunk::Chunk>,
) -> Result<Option<usize>> {
    let main_same = new_stamps[0] == old_stamps[0];
    let main_grew = new_stamps[0].exists
        && old_stamps[0].exists
        && new_stamps[0].same_inode(old_stamps[0])
        && new_stamps[0].len >= *kept
        && end_ns.is_none();
    if !main_same && !main_grew {
        return Ok(None);
    }
    let prev_sealed = entries.len();
    let appended = if main_same {
        Some((Vec::new(), *kept))
    } else {
        super::file_index::scan_appended(src, *kept, entries.last().map(|e| e.start_ns))
    };
    let Some((new_entries, new_kept)) = appended else {
        return Ok(None);
    };
    let closing = sidecar(&beside(path, ".closing"))?;
    let tail = sidecar(&beside(path, ".tail"))?;
    entries.extend(new_entries);
    *kept = new_kept;
    *live_chunks = super::file::live(src, entries, closing.as_deref(), tail.as_deref());
    cache.retain(|c| entries.iter().any(|e| e.start_ns == c.start_ns));
    Ok(Some(prev_sealed))
}
