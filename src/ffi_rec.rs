//! Native Pinot recording playback (`include/th_rec.h`). Format 6 is removed.
#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_int, CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::ffi::{code, shared, th_state, unique};
use crate::io::Calls;
use crate::{Error, Result};

/// `th_rec_cell`: one cell read back from Pinot playback.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct th_rec_cell {
    /// UTF-8 of the character with its combining marks. Not terminated.
    pub text: *const u8,
    pub text_len: usize,
    pub fg: u32,
    pub bg: u32,
    pub attr: u32,
    pub underline_color: u32,
    pub link: u32,
}

mod native;
mod native_mouse;
mod native_wrap;
mod relay;
pub use native::Native as PinotViewport;
mod playback;
pub use playback::*;
mod mouse;
pub use mouse::*;
mod idle;
pub use idle::*;
mod linked;
pub use linked::*;
mod async_loader;
pub use async_loader::*;

pub(crate) unsafe fn path<'a>(p: *const c_char) -> Result<&'a Path> {
    if p.is_null() {
        return Err(Error::InvalidArg);
    }
    Ok(Path::new(OsStr::from_bytes(CStr::from_ptr(p).to_bytes())))
}
pub mod metrics;
mod window;
#[cfg(test)]
mod scroll_bench;
mod scroll_worker;
pub use scroll_worker::*;
