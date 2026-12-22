//! Recording, format 6.
//!
//! The data is small before it is compressed. Between keyframes the record
//! holds terminal moves in the order they happened: one cursor, settings that
//! hold until they change, and one byte for a character. A write that changes
//! nothing is not recorded. Nothing about what a write replaced is stored: a
//! player notes that as it plays, and keyframes bound the work.
//!
//! A beat lasts 62.5 ms. Each chunk has one initial screen and up to
//! four minutes of changes. Dense output closes a chunk earlier.

// The web build only reads: the recorder is not in it.
#![cfg_attr(target_arch = "wasm32", allow(unused_imports, dead_code))]

mod seed;
pub mod chunk;
mod file_index;
mod file_refresh;
pub mod file;
pub mod frame;
pub mod plane;
pub mod mouse;
#[cfg(not(target_arch = "wasm32"))]
pub mod html;
#[cfg(not(target_arch = "wasm32"))]
mod player;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "player")))]
pub(crate) use player::write_scripts as player_write_scripts;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use player::write_live_scripts as player_write_live_scripts;
pub mod moves;
pub mod play;
pub mod playhead;
#[cfg(unix)]
pub mod viewport;
#[cfg(unix)]
pub mod native_player;
#[cfg(not(target_arch = "wasm32"))]
pub mod presentation;
#[cfg(not(target_arch = "wasm32"))]
pub mod recorder;
#[cfg(not(target_arch = "wasm32"))]
pub mod replay;
#[cfg(not(target_arch = "wasm32"))]
pub mod save;
#[cfg(not(target_arch = "wasm32"))]
pub mod scroll_index;
#[cfg(not(target_arch = "wasm32"))]
pub mod scrollback;
#[cfg(not(target_arch = "wasm32"))]
pub mod regions;
#[cfg(not(target_arch = "wasm32"))]
pub mod bundle;
#[cfg(not(target_arch = "wasm32"))]
pub mod receive;
#[cfg(not(target_arch = "wasm32"))]
pub mod stream;

use crate::{Error, Result};

/// At 16 Hz, one checkpoint covers at most four minutes.
pub const SLICE_BEATS: u32 = 3840;
/// Only the initial state needs to be stored.
pub const CHUNK_SLICES: usize = 1;
pub const CHUNK_BEATS: u64 = SLICE_BEATS as u64 * CHUNK_SLICES as u64;

/// A screen is layers. A change touches only its own layer.
pub const LAYERS: usize = 6;
pub const L_GLYPH: usize = 0;
pub const L_FG: usize = 1;
pub const L_BG: usize = 2;
/// Bits 0-7 the eight flags of `style`, 8-10 the underline type, 11
/// meaningful, 12-13 the width in columns (0 for the second half of a wide
/// character).
pub const L_ATTR: usize = 3;
pub const L_UNDERLINE_COLOR: usize = 4;
pub const L_LINK: usize = 5;

/// One cell: its value in each layer.
pub type Cell = [u32; LAYERS];

/// Zero denotes the default colour. Values 1..=256 select palette entries.
/// An RGB input is mapped to the closest cube or grey palette entry.
pub fn color_indexed(i: u8) -> u32 {
    1 + u32::from(i)
}
pub fn color_rgb(r: u8, g: u8, b: u8) -> u32 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let rgb = [r, g, b].map(i32::from);
    let cube = rgb.map(|v| if v < 48 { 0 } else { ((v - 35) / 40).clamp(1, 5) as usize });
    let gray = ((rgb.iter().sum::<i32>() - 9) / 30).clamp(0, 23);
    let error = |palette: [i32; 3]| rgb.iter().zip(palette).map(|(a,b)| (a-b).pow(2)).sum::<i32>();
    let index = if error([8 + 10 * gray; 3]) < error(cube.map(|idx| LEVELS[idx])) {
        232 + gray as u8
    } else {
        16 + (36 * cube[0] + 6 * cube[1] + cube[2]) as u8
    };
    color_indexed(index)
}

pub(crate) fn put_var(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

pub(crate) fn zig(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

pub(crate) fn unzig(n: u64) -> i64 {
    (n >> 1) as i64 ^ -((n & 1) as i64)
}

/// Reads untrusted bytes: every read is checked.
pub(crate) struct Rd<'a> {
    pub b: &'a [u8],
    pub i: usize,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Rd<'a> {
        Rd { b, i: 0 }
    }
    pub fn end(&self) -> bool {
        self.i >= self.b.len()
    }
    pub fn left(&self) -> usize {
        self.b.len().saturating_sub(self.i)
    }
    pub fn byte(&mut self) -> Result<u8> {
        let v = *self.b.get(self.i).ok_or(Error::Corrupt)?;
        self.i += 1;
        Ok(v)
    }
    pub fn var(&mut self) -> Result<u64> {
        let (mut n, mut shift) = (0u64, 0u32);
        loop {
            let x = self.byte()?;
            if shift > 63 {
                return Err(Error::Corrupt);
            }
            n |= u64::from(x & 0x7f) << shift;
            if x < 0x80 {
                return Ok(n);
            }
            shift += 7;
        }
    }
    pub fn var32(&mut self) -> Result<u32> {
        u32::try_from(self.var()?).map_err(|_| Error::Corrupt)
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.i.checked_add(n).ok_or(Error::Corrupt)?;
        let v = self.b.get(self.i..end).ok_or(Error::Corrupt)?;
        self.i = end;
        Ok(v)
    }
}
