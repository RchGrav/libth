use super::*;
/// Select the process launch at or before the requested monotonic position.
pub(crate) fn path_at_time(dir: &Path, at: u64) -> crate::Result<Option<PathBuf>> {
    let mut latest = None;
    let mut launches = false;
    if dir.is_dir() {
        for entry in fs::read_dir(dir).map_err(|_| crate::Error::Io)? {
            let entry = entry.map_err(|_| crate::Error::Io)?;
            if !entry.file_type().map_err(|_| crate::Error::Io)?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(hex) = name.to_str().filter(|s| s.len() == 16) else {
                continue;
            };
            let Ok(ns) = u64::from_str_radix(hex, 16) else {
                continue;
            };
            launches = true;
            if ns <= at && latest.as_ref().is_none_or(|&(old, _)| ns > old) {
                latest = Some((ns, entry.path()));
            }
        }
    }
    if launches && latest.is_none() {
        return Ok(None);
    }
    Ok(Some(
        latest.map_or_else(|| dir.to_owned(), |(_, path)| path),
    ))
}

/// Select the process launch at or before the requested monotonic position.
pub fn at_time(dir: &Path, at: u64) -> crate::Result<Option<(u64, PinotArchive)>> {
    let Some(path) = path_at_time(dir, at)? else {
        return Ok(None);
    };
    let (a, _, origin) = open_timed(&path).map_err(|_| crate::Error::Corrupt)?;
    Ok(Some((origin, a)))
}
