//! Byte-layer terminal beats and process lifetimes. See SPEC.md.

#[cfg(not(target_arch = "wasm32"))]
pub mod calls;
pub mod cell;
pub mod crc;
#[cfg(not(target_arch = "wasm32"))]
pub mod ffi;
#[cfg(not(target_arch = "wasm32"))]
mod ffi_reader;
#[cfg(not(target_arch = "wasm32"))]
mod ffi_output;
#[cfg(not(target_arch = "wasm32"))]
pub mod ffi_calls;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod ffi_html;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod ffi_rec;
pub mod gop;
pub mod io;
pub mod reader;
pub mod rec;
pub mod run;
pub mod lifetimes;
pub mod state;
pub mod style;
pub mod wire;
#[cfg(not(target_arch = "wasm32"))]
mod zstd_native;
#[cfg(target_arch = "wasm32")]
mod zstd_web;

/// The spatial timeline has sixteen beats per second.
pub const SECOND_NS: u64 = 1_000_000_000;
pub const BEAT_NS: u64 = 62_500_000;
pub const MAX_PAYLOAD: u64 = 64 * 1024 * 1024;
pub const WINDOW_LOG_MAX: u32 = 23;

/// The failures of the C `th_status`. `code` gives the C value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidArg,
    Io,
    Corrupt,
    Unsupported,
    BudgetExceeded,
    SpoolFull,
    NotFound,
    Eof,
}

impl Error {
    pub fn code(self) -> i32 {
        match self {
            Error::InvalidArg => -1,
            Error::Io => -2,
            Error::Corrupt => -3,
            Error::Unsupported => -4,
            Error::BudgetExceeded => -5,
            Error::SpoolFull => -6,
            Error::NotFound => -7,
            Error::Eof => -8,
        }
    }
}

pub type Result<T> = core::result::Result<T, Error>;

#[cfg(unix)]
mod ffi_search;
#[cfg(unix)]
pub mod search;
