//! Codec for the broker's independently compressed output blocks.

use std::cell::RefCell;
use std::ffi::{c_char, c_int};

use crate::ffi::{bytes_of, code, unique};
use crate::{Error, Result};

thread_local! {
    static COMPRESSOR: RefCell<zstd_safe::CCtx<'static>> = RefCell::new(zstd_safe::CCtx::create());
    static DECOMPRESSOR: RefCell<zstd_safe::DCtx<'static>> = RefCell::new(zstd_safe::DCtx::create());
}

unsafe fn output<'a>(dst: *mut c_char, cap: usize) -> Result<&'a mut [u8]> {
    if dst.is_null() || cap == 0 || cap > isize::MAX as usize {
        return Err(Error::InvalidArg);
    }
    Ok(std::slice::from_raw_parts_mut(dst.cast(), cap))
}

#[no_mangle]
pub unsafe extern "C" fn th_compress_output(
    src: *const c_char,
    len: usize,
    dst: *mut c_char,
    cap: usize,
    written: *mut usize,
) -> c_int {
    code((|| {
        let input = bytes_of(src, len)?;
        let dst = output(dst, cap)?;
        *unique(written)? = COMPRESSOR
            .with(|ctx| ctx.borrow_mut().compress(dst, input, 3))
            .map_err(|_| Error::Io)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_decompress_output(
    src: *const c_char,
    len: usize,
    dst: *mut c_char,
    cap: usize,
    written: *mut usize,
) -> c_int {
    code((|| {
        let input = bytes_of(src, len)?;
        if zstd_safe::find_frame_compressed_size(input).map_err(|_| Error::Corrupt)? != len {
            return Err(Error::Corrupt);
        }
        let dst = output(dst, cap)?;
        *unique(written)? = DECOMPRESSOR
            .with(|ctx| ctx.borrow_mut().decompress(dst, input))
            .map_err(|_| Error::Corrupt)?;
        Ok(())
    })())
}
