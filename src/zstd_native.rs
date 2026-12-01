use std::cell::RefCell;

use zstd_safe::{CCtx, CParameter, DCtx, DParameter, ResetDirective};

use crate::component::WINDOW_LOG_MAX;
use crate::{Error, Result};

thread_local! {
    static TLS_CCTX: RefCell<CCtx<'static>> = RefCell::new(CCtx::create());
    static TLS_DCTX: RefCell<DCtx<'static>> = RefCell::new(DCtx::create());
}

/// One page as a zstd frame, or `None` when the frame would be no smaller:
/// §11.1 says such a page MUST be stored as it is.
pub(crate) fn compress(page: &[u8], prefix: &[u8], level: i32) -> Result<Option<Vec<u8>>> {
    if prefix.is_empty() {
        TLS_CCTX.with(|cell| compress_page(&mut cell.borrow_mut(), page, &[], level))
    } else {
        // The context borrows the prefix and must be dropped before it.
        compress_page(&mut CCtx::create(), page, prefix, level)
    }
}

fn compress_page<'a>(
    ctx: &mut CCtx<'a>,
    page: &[u8],
    prefix: &'a [u8],
    level: i32,
) -> Result<Option<Vec<u8>>> {
    let io = |_| Error::Io;
    ctx.reset(ResetDirective::SessionAndParameters)
        .map_err(io)?;
    ctx.set_parameter(CParameter::CompressionLevel(level))
        .map_err(io)?;
    ctx.set_parameter(CParameter::ContentSizeFlag(true))
        .map_err(io)?;
    ctx.set_parameter(CParameter::ChecksumFlag(false))
        .map_err(io)?;
    if !prefix.is_empty() {
        let need = (prefix.len() + page.len())
            .next_power_of_two()
            .trailing_zeros();
        ctx.set_parameter(CParameter::WindowLog(need.clamp(10, WINDOW_LOG_MAX)))
            .map_err(io)?;
        ctx.ref_prefix(prefix).map_err(io)?;
    }
    let mut out = Vec::with_capacity(zstd_safe::compress_bound(page.len()));
    ctx.compress2(&mut out, page).map_err(io)?;
    Ok((out.len() < page.len()).then_some(out))
}

/// §16.5: one frame, a window of at most 8 MiB, and exactly `length` bytes.
pub(crate) fn decompress(frame: &[u8], prefix: &[u8], length: usize) -> Result<Vec<u8>> {
    if zstd_safe::find_frame_compressed_size(frame).map_err(|_| Error::Corrupt)? != frame.len() {
        return Err(Error::Corrupt);
    }
    if prefix.is_empty() {
        TLS_DCTX.with(|cell| decompress_page(&mut cell.borrow_mut(), frame, &[], length))
    } else {
        decompress_page(&mut DCtx::create(), frame, prefix, length)
    }
}

fn decompress_page<'a>(
    ctx: &mut DCtx<'a>,
    frame: &[u8],
    prefix: &'a [u8],
    length: usize,
) -> Result<Vec<u8>> {
    let bad = |_| Error::Corrupt;
    ctx.reset(ResetDirective::SessionAndParameters)
        .map_err(bad)?;
    ctx.set_parameter(DParameter::WindowLogMax(WINDOW_LOG_MAX))
        .map_err(bad)?;
    if !prefix.is_empty() {
        ctx.ref_prefix(prefix).map_err(bad)?;
    }
    let mut out = Vec::with_capacity(length);
    if ctx.decompress(&mut out, frame).map_err(bad)? != length {
        return Err(Error::Corrupt);
    }
    Ok(out)
}
