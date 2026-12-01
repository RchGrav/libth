use std::io::Read;

use ruzstd::decoding::StreamingDecoder;

use crate::component::WINDOW_LOG_MAX;
use crate::{Error, Result};

pub(crate) fn decompress(frame: &[u8], prefix: &[u8], length: usize) -> Result<Vec<u8>> {
    // The native clip writer emits independent pages, including when it
    // reads an older archive whose beats used reference keyframes.
    if !prefix.is_empty() {
        return Err(Error::Unsupported);
    }
    let bad = |_| Error::Corrupt;
    let mut reader =
        StreamingDecoder::new_with_max_window_size(frame, 1 << WINDOW_LOG_MAX).map_err(bad)?;
    let mut out = vec![0; length];
    reader.read_exact(&mut out).map_err(|_| Error::Corrupt)?;
    if reader.read(&mut [0]).map_err(|_| Error::Corrupt)? != 0 || !reader.get_ref().is_empty() {
        return Err(Error::Corrupt);
    }
    Ok(out)
}
