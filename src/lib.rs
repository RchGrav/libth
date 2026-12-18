//! libth, the terminal history library.
//!
//! `SPEC.md` beside this crate is the contract; section numbers in comments
//! (§5.7 and so on) point into it, and its "Amendments" section holds what
//! was decided after it was written.
//!
//! What is here follows the spec's build order (§19.2). Phase 1: the
//! canonical screen state, the 33-byte cell, the three reversible changes,
//! and the filter that keeps a redraw which changes nothing out of the
//! record. Of phase 4, the part that needs no file: collecting changes into
//! beats and seconds, and the sweep of amendment A1.
//! Of phase 3, the frame of the file: records with checksums, and the commit
//! that makes an archive survive a crash.

pub mod anchor;
pub mod beats;
pub mod btree;
#[cfg(not(target_arch = "wasm32"))]
pub mod calls;
pub mod cell;
#[cfg(not(target_arch = "wasm32"))]
mod clip;
pub mod change;
mod checked;
pub mod commit;
pub mod component;
pub mod crc;
#[cfg(not(target_arch = "wasm32"))]
pub mod ffi;
#[cfg(not(target_arch = "wasm32"))]
mod ffi_reader;
#[cfg(not(target_arch = "wasm32"))]
mod ffi_output;
#[cfg(not(target_arch = "wasm32"))]
pub mod ffi_lines;
#[cfg(not(target_arch = "wasm32"))]
pub mod ffi_calls;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod ffi_html;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod ffi_rec;
pub mod gop;
pub mod journal;
pub mod io;
pub mod key;
pub mod layout;
mod logical;
#[cfg(not(target_arch = "wasm32"))]
mod logical_write;
#[cfg(not(target_arch = "wasm32"))]
pub mod lines;
pub mod played;
mod motion;
pub mod reader;
mod reader_checkpoint;
mod reader_playhead;
pub mod rec;
pub mod record;
pub mod run;
mod runs;
pub mod shift;
pub mod state;
pub mod style;
pub mod sweep;
pub mod text;
pub mod txn;
#[cfg(not(target_arch = "wasm32"))]
pub mod writer;
#[cfg(not(target_arch = "wasm32"))]
mod writer_gop;
pub mod wire;
#[cfg(not(target_arch = "wasm32"))]
mod zstd_native;
#[cfg(target_arch = "wasm32")]
mod zstd_web;

/// The spatial timeline has sixteen beats per second.
pub const SECOND_NS: u64 = 1_000_000_000;
pub const BEAT_NS: u64 = 62_500_000;
pub const BEATS_PER_GOP: u32 = 16;
pub(crate) const MAX_KEYFRAME_SECONDS: u32 = 16;

/// The failures of §17's `th_status`. `code` gives the C value.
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
