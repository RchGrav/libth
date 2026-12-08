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
pub(crate) fn compress(page: &[u8], level: i32) -> Result<Option<Vec<u8>>> {
    TLS_CCTX.with(|cell| {
        let ctx = &mut *cell.borrow_mut();
        let io = |_| Error::Io;
        ctx.reset(ResetDirective::SessionAndParameters).map_err(io)?;
        ctx.set_parameter(CParameter::CompressionLevel(level)).map_err(io)?;
        ctx.set_parameter(CParameter::ContentSizeFlag(true)).map_err(io)?;
        ctx.set_parameter(CParameter::ChecksumFlag(false)).map_err(io)?;
        let mut out = Vec::with_capacity(zstd_safe::compress_bound(page.len()));
        ctx.compress2(&mut out, page).map_err(io)?;
        Ok((out.len() < page.len()).then_some(out))
    })
}

/// As `compress`, fed a mebibyte at a time, with `step(done, total)`
/// after each: for a page large enough that a person waits on it. One
/// frame all the same, with its content size.
pub(crate) fn compress_stepped(page: &[u8], level: i32, step: &mut dyn FnMut(usize, usize)) -> Result<Option<Vec<u8>>> {
    use zstd_safe::zstd_sys::ZSTD_EndDirective::{ZSTD_e_continue, ZSTD_e_end};
    use zstd_safe::{InBuffer, OutBuffer};
    const PIECE: usize = 1 << 20;
    TLS_CCTX.with(|cell| {
        let ctx = &mut *cell.borrow_mut();
        let io = |_| Error::Io;
        ctx.reset(ResetDirective::SessionAndParameters).map_err(io)?;
        ctx.set_parameter(CParameter::CompressionLevel(level)).map_err(io)?;
        ctx.set_parameter(CParameter::ContentSizeFlag(true)).map_err(io)?;
        ctx.set_parameter(CParameter::ChecksumFlag(false)).map_err(io)?;
        ctx.set_pledged_src_size(Some(page.len() as u64)).map_err(io)?;
        let mut out = Vec::with_capacity(zstd_safe::compress_bound(page.len()));
        {
            let mut sink = OutBuffer::around(&mut out);
            for piece in page.chunks(PIECE) {
                let mut source = InBuffer::around(piece);
                while source.pos() < piece.len() {
                    ctx.compress_stream2(&mut sink, &mut source, ZSTD_e_continue).map_err(io)?;
                }
                step(piece.as_ptr() as usize - page.as_ptr() as usize + piece.len(), page.len());
            }
            let mut none = InBuffer::around(&[]);
            while ctx.compress_stream2(&mut sink, &mut none, ZSTD_e_end).map_err(io)? != 0 {}
        }
        Ok((out.len() < page.len()).then_some(out))
    })
}

/// §16.5: one frame, a window of at most 8 MiB, and exactly `length` bytes.
pub(crate) fn decompress(frame: &[u8], length: usize) -> Result<Vec<u8>> {
    if zstd_safe::find_frame_compressed_size(frame).map_err(|_| Error::Corrupt)? != frame.len() {
        return Err(Error::Corrupt);
    }
    TLS_DCTX.with(|cell| {
        let ctx = &mut *cell.borrow_mut();
        let bad = |_| Error::Corrupt;
        ctx.reset(ResetDirective::SessionAndParameters).map_err(bad)?;
        ctx.set_parameter(DParameter::WindowLogMax(WINDOW_LOG_MAX)).map_err(bad)?;
        let mut out = Vec::with_capacity(length);
        if ctx.decompress(&mut out, frame).map_err(bad)? != length {
            return Err(Error::Corrupt);
        }
        Ok(out)
    })
}
