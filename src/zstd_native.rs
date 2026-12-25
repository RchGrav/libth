use std::cell::RefCell;

use zstd_safe::{CCtx, CParameter, DCtx, DParameter, ResetDirective};

use crate::WINDOW_LOG_MAX;
use crate::{Error, Result};

thread_local! {
    static TLS_CCTX: RefCell<CCtx<'static>> = RefCell::new(CCtx::create());
    static TLS_DCTX: RefCell<DCtx<'static>> = RefCell::new(DCtx::create());
}

// Bound the compressor working set even for large atomic changes at
// high compression levels. Small packets also need small match tables.
fn configure(ctx: &mut CCtx<'_>, level: i32, size: usize) -> Result<()> {
    let io = |_| Error::Io;
    ctx.reset(ResetDirective::SessionAndParameters)
        .map_err(io)?;
    let log = (usize::BITS - size.saturating_sub(1).leading_zeros()).clamp(10, 20);
    for param in [
        CParameter::CompressionLevel(level),
        CParameter::WindowLog(log),
        CParameter::HashLog(log.min(18)),
        CParameter::ChainLog(log.min(19)),
        CParameter::ContentSizeFlag(true),
        CParameter::ChecksumFlag(false),
    ] {
        ctx.set_parameter(param).map_err(io)?;
    }
    Ok(())
}

/// Store the original payload if a Zstandard frame would be no smaller.
pub(crate) fn compress(page: &[u8], level: i32) -> Result<Option<Vec<u8>>> {
    compress_with_seed(page, level, &[])
}

pub(crate) fn compress_with_seed(page: &[u8], level: i32, seed: &[u8]) -> Result<Option<Vec<u8>>> {
    TLS_CCTX.with(|cell| {
        let ctx = &mut *cell.borrow_mut();
        let io = |_| Error::Io;
        configure(ctx, level, page.len() + seed.len())?;
        if !seed.is_empty() {
            ctx.load_dictionary(seed).map_err(io)?;
        }
        let mut out = Vec::with_capacity(zstd_safe::compress_bound(page.len()));
        ctx.compress2(&mut out, page).map_err(io)?;
        Ok((out.len() < page.len()).then_some(out))
    })
}

/// Always emit a valid RFC 8878 Zstd frame (even if incompressible), used for
/// appended multi-frame sidecar streams (`sidecar_<hour>.zst`).
pub(crate) fn compress_frame(page: &[u8], level: i32) -> Result<Vec<u8>> {
    TLS_CCTX.with(|cell| {
        let ctx = &mut *cell.borrow_mut();
        let io = |_| Error::Io;
        configure(ctx, level, page.len())?;
        let mut out = Vec::with_capacity(zstd_safe::compress_bound(page.len()));
        ctx.compress2(&mut out, page).map_err(io)?;
        Ok(out)
    })
}

/// Decompress one or more concatenated RFC 8878 Zstd frames bounded by `max_out`.
pub(crate) fn decompress_concatenated(mut src: &[u8], max_out: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while !src.is_empty() {
        let flen = zstd_safe::find_frame_compressed_size(src).map_err(|_| Error::Corrupt)?;
        let frame = &src[..flen];
        let clen = zstd_safe::get_frame_content_size(frame)
            .map_err(|_| Error::Corrupt)?
            .ok_or(Error::Corrupt)?;
        let clen = usize::try_from(clen).map_err(|_| Error::Corrupt)?;
        if out.len().checked_add(clen).is_none_or(|n| n > max_out) {
            return Err(Error::Corrupt);
        }
        let chunk = decompress(frame, clen)?;
        out.extend_from_slice(&chunk);
        src = &src[flen..];
    }
    Ok(out)
}

/// Require one frame, a bounded window and exactly `length` bytes.
pub(crate) fn decompress(frame: &[u8], length: usize) -> Result<Vec<u8>> {
    if zstd_safe::find_frame_compressed_size(frame).map_err(|_| Error::Corrupt)? != frame.len() {
        return Err(Error::Corrupt);
    }
    TLS_DCTX.with(|cell| {
        let ctx = &mut *cell.borrow_mut();
        let bad = |_| Error::Corrupt;
        ctx.reset(ResetDirective::SessionAndParameters)
            .map_err(bad)?;
        ctx.set_parameter(DParameter::WindowLogMax(WINDOW_LOG_MAX))
            .map_err(bad)?;
        let mut out = Vec::with_capacity(length);
        if ctx.decompress(&mut out, frame).map_err(bad)? != length {
            return Err(Error::Corrupt);
        }
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_beats_bound_the_compressor_workspace_with_or_without_seed() {
        let data = vec![b'x'; 4 << 20];
        for seed in [&[][..], &data[..32768]] {
            let packed = compress_with_seed(&data, 22, seed).unwrap().unwrap();
            let bytes = TLS_CCTX.with(|ctx| ctx.borrow().sizeof());
            eprintln!("Compression workspace {bytes} bytes");
            assert!(bytes < 8 << 20);
            let mut decoded = Vec::with_capacity(data.len());
            DCtx::create()
                .decompress_using_dict(&mut decoded, &packed, seed)
                .unwrap();
            assert_eq!(decoded, data);
        }
    }
}
