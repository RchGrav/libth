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
#[cfg(not(target_arch = "wasm32"))]
pub mod html;
pub mod io;
pub mod pinot;
pub mod plane;
pub mod reader;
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
    Cancelled,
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
            Error::Cancelled => -9,
        }
    }
}

pub type Result<T> = core::result::Result<T, Error>;

#[cfg(unix)]
mod ffi_search;
#[cfg(unix)]
pub mod search;
#[path = "search/dedup.rs"]
pub mod search_dedup;

/// Decompress a single Zstandard frame with bounded window size into exactly
/// `expected_len` bytes, reusing `libth`'s built-in Zstd decoder.
pub fn decompress_zstd(frame: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        zstd_native::decompress(frame, expected_len)
    }
    #[cfg(target_arch = "wasm32")]
    {
        zstd_web::decompress(frame, expected_len)
    }
}

/// Zero denotes the default colour. Values 1..=256 select palette entries.
pub fn color_indexed(i: u8) -> u32 {
    1 + u32::from(i)
}

/// Map an RGB triple to the closest xterm 256-colour palette entry.
pub fn color_rgb(r: u8, g: u8, b: u8) -> u32 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let rgb = [r, g, b].map(i32::from);
    let cube = rgb.map(|v| if v < 48 { 0 } else { ((v - 35) / 40).clamp(1, 5) as usize });
    let gray = ((rgb.iter().sum::<i32>() - 9) / 30).clamp(0, 23);
    let error = |palette: [i32; 3]| rgb.iter().zip(palette).map(|(a, b)| (a - b).pow(2)).sum::<i32>();
    let index = if error([8 + 10 * gray; 3]) < error(cube.map(|idx| LEVELS[idx])) {
        232 + gray as u8
    } else {
        16 + (36 * cube[0] + 6 * cube[1] + cube[2]) as u8
    };
    color_indexed(index)
}

#[cfg(test)]
mod lib_feature_tests {
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn decompress_zstd_round_trips_and_rejects_bad_length() {
        let payload = b"backmux hybrid font pack probe payload ".repeat(16);
        let packed = crate::zstd_native::compress(&payload, 3).unwrap().unwrap();
        assert_eq!(crate::decompress_zstd(&packed, payload.len()).unwrap(), payload);
        assert_eq!(
            crate::decompress_zstd(&packed, payload.len() + 1).unwrap_err(),
            crate::Error::Corrupt
        );
    }

    #[cfg(all(not(target_arch = "wasm32"), not(feature = "player")))]
    #[test]
    fn player_disabled_returns_unsupported() {
        let opts = crate::html::HtmlOptions::default();
        let mut buf = Vec::new();
        assert_eq!(
            crate::html::write_scripts(&mut buf, &opts).unwrap_err(),
            crate::Error::Unsupported
        );
    }
}
