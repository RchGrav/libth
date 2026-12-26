//! Pinot v2.0 (`PINOT002` / `PNK2` / `PNIX` / `PNSTRM01`) Quad-Stream Split-Plane
//! recording, bidirectional replay, VT terminal model, and standalone `pinotcord` holder.

pub mod archive;
pub mod catchup;
pub mod clean_log;
#[cfg(unix)]
pub mod chunks;
mod beat_op;
mod cursor;
pub mod block;
pub mod clock;
mod player_step;
mod subbeat;
pub mod color;
pub mod compose;
pub mod export;
pub mod glyphs;
pub mod hooks;
pub mod input_encode;
pub mod layers;
mod layers_copy;
pub mod live_seek;
pub mod logical;
mod logical_arena;
mod logical_reflow;
mod logical_reflow_anchor;
mod logical_reflow_cut;
mod logical_reflow_cut_apply;
mod logical_reflow_diff;
mod logical_span;
pub mod thalt;
mod thalt_fp;
mod vt_accum;
pub mod mouse;
pub mod mouse_spline;
pub mod player;
mod player_ops;
mod player_seek;
pub mod pty_ring;
pub mod raster;
pub mod raw_beat;
pub mod recorder;
mod recorder_commit;
mod recorder_kf;
mod recorder_grid;
mod rotation;
pub mod render_ansi;
pub mod rle;
mod rle_decode;
pub mod search_pinot;
pub mod spinner;
mod spinner_cross;
mod spinner_spec;
pub mod undo;
pub mod vt;
mod vt_csi;
mod vt_hold;
mod vt_inline;
mod vt_seam;
mod vt_text;
mod vt_repaint;
pub mod vt_modes;
mod vt_sgr;
pub mod wire;
pub mod wire_frag;
mod wire_history;

#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod attach;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod holder;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod holder_frames;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod holder_io;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod holder_loop;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod pty_unix;
#[cfg(not(target_arch = "wasm32"))]
pub mod spool;
#[cfg(not(target_arch = "wasm32"))]
pub mod spool_replica;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod stdio_cord;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod web_http;
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub mod web_server;

/// Archive file header magic (`PINOT002`).
pub const MAGIC_ARCHIVE: &[u8; 8] = b"PINOT002";
/// Block container magic (`PNK2`).
pub const MAGIC_BLOCK: &[u8; 4] = b"PNK2";
/// Archive logical arena section magic (`PNLG`).
pub const MAGIC_LOGICAL: &[u8; 4] = b"PNLG";
/// Archive undo arena section magic (`PNUN`).
pub const MAGIC_UNDO: &[u8; 4] = b"PNUN";
/// Archive per-keyframe newcomer glyph section magic (`PNGL`).
pub const MAGIC_GLYPHS: &[u8; 4] = b"PNGL";
/// Archive alternate scrollback / canonical tail section magic (`PNTH`).
pub const MAGIC_THALT: &[u8; 4] = b"PNTH";
/// Archive footer index magic (`PNIX`).
pub const MAGIC_INDEX: &[u8; 4] = b"PNIX";
/// Live bidirectional wire protocol magic (`PNSTRM02`).
pub const MAGIC_STREAM: &[u8; 8] = b"PNSTRM02";
/// Standalone searchable executable trailer magic (`PINBIN01`).
pub const MAGIC_BIN_TRAILER: &[u8; 8] = b"PINBIN01";

/// Base beat frequency (16 Hz = 2^4 beats/sec).
pub const BEAT_HZ: u32 = 16;
/// Fixed duration of one beat (62.5 ms = 2^-4 s).
pub const BEAT_NS: u64 = 62_500_000;
/// Sub-beat tick count per beat (16 ticks/beat, 256 Hz = 3.90625 ms exact).
pub const SUB_TICKS: u64 = 16;
/// Fixed duration of one sub-beat (3.90625 ms = 3,906,250 ns exact integer).
pub const SUBBEAT_NS: u64 = BEAT_NS / SUB_TICKS;
/// Sub-beat mask (`0..=15`).
pub const SUB_TICK_MASK: u64 = SUB_TICKS - 1;
/// Beats per sparse block container (15 s * 16 Hz = 240 beats).
pub const BLOCK_BEATS: u16 = 240;
/// Fixed byte length of each bitmap in the 60-byte block footer (240 / 8).
pub const BITMAP_BYTES: usize = 30;
/// Maximum allowed wire packet payload size (1 MiB).
pub const MAX_WIRE_PAYLOAD: usize = 1024 * 1024;
/// Bounds guard shared by `PinotVt::on_resize` and `HolderCore` `CTRL_RESIZE`.
#[inline]
pub const fn valid_terminal_size(rows: u16, cols: u16) -> bool {
    rows > 0
        && cols > 0
        && rows <= 1024
        && cols <= 1024
        && (rows as usize) * (cols as usize) <= 262_144
}
/// Fixed-point playback position: `(beat_index << 4) | sub_beat_tick`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tick(pub u64);

impl Tick {
    /// Quantize absolute elapsed time once, including silence between writes.
    pub const fn from_elapsed_ns(ns: u64) -> Self {
        Self(((ns as u128 * 256) / 1_000_000_000) as u64)
    }

    #[inline]
    pub const fn new(beat: u64, sub: u8) -> Self {
        Self((beat << 4) | ((sub as u64) & SUB_TICK_MASK))
    }

    #[inline]
    pub const fn from_beat(beat: u64) -> Self {
        Self(beat << 4)
    }

    #[inline]
    pub const fn beat(self) -> u64 {
        self.0 >> 4
    }

    #[inline]
    pub const fn sub(self) -> u8 {
        (self.0 & SUB_TICK_MASK) as u8
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }

    #[inline]
    /// Scale a cumulative offset from a fixed origin. For rate changes use PlaybackClock.
    pub fn advance_by(self, speed: Speed, base_ticks: u64) -> Self {
        let s = speed.shift();
        let delta = if s >= 0 {
            base_ticks.saturating_mul(1u64 << (s as u32))
        } else {
            base_ticks >> ((-s) as u32)
        };
        Self(self.0.saturating_add(delta))
    }

    /// Number of nanoseconds represented by this fixed-point tick count.
    #[inline]
    pub const fn to_ns(self) -> u128 {
        (self.0 as u128) * (SUBBEAT_NS as u128)
    }
}

/// Exact power-of-2 speed multiplier (`2^-7` = `1/128x` to `2^10` = `1024x`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Speed(i8);

impl Speed {
    pub const MIN_SHIFT: i8 = -7;
    pub const MAX_SHIFT: i8 = 10;
    pub const ONE: Self = Self(0);

    pub const fn from_shift(shift: i8) -> Option<Self> {
        if shift >= Self::MIN_SHIFT && shift <= Self::MAX_SHIFT {
            Some(Self(shift))
        } else {
            None
        }
    }

    #[inline]
    pub const fn shift(self) -> i8 {
        self.0
    }

    #[inline]
    pub const fn regime(self) -> ExecRegime {
        if self.0 <= -1 {
            ExecRegime::SlowSubBeat
        } else if self.0 <= 2 {
            ExecRegime::SequentialBeat
        } else if self.0 <= 6 {
            ExecRegime::CoalescedDelta
        } else {
            ExecRegime::BitmapJump
        }
    }

    #[inline]
    pub const fn skip_subbeats(self) -> bool {
        self.0 >= 3
    }

    /// Nanoseconds per beat at this exact power-of-2 multiplier.
    #[inline]
    pub const fn beat_duration_ns(self) -> u64 {
        if self.0 >= 0 {
            BEAT_NS >> (self.0 as u32)
        } else {
            BEAT_NS << ((-self.0) as u32)
        }
    }
}

impl Default for Speed {
    fn default() -> Self {
        Self::ONE
    }
}

/// Section 5.2 execution strategy for a speed multiplier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecRegime {
    /// `1/128x..=1/2x`: replay sub-beat mutation table at `2^-10 s` resolution.
    SlowSubBeat,
    /// `1x..=4x`: beat-by-beat XOR with optional high-refresh interpolation.
    SequentialBeat,
    /// `8x..=64x`: coalesce XOR deltas offscreen, flush once per vsync.
    CoalescedDelta,
    /// `128x..=1024x`: jump straight to nearest K/A via `PNIX` + bitmaps.
    BitmapJump,
}

/// Archive block compression codec.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Codec {
    #[default]
    Stored = 0,
    Zstd = 1,
    ZstdDict = 2,
}

impl Codec {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Stored),
            1 => Some(Self::Zstd),
            2 => Some(Self::ZstdDict),
            _ => None,
        }
    }
}

/// Unsigned LEB128 encoding into `out`.
pub fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Unsigned LEB128 decoding returning `(value, bytes_read)`.
pub fn get_varint(src: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for (idx, &byte) in src.iter().enumerate() {
        if shift >= 64 || (shift == 63 && (byte & 0x7e) != 0) {
            return None;
        }
        value |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Some((value, idx + 1));
        }
        shift += 7;
    }
    None
}

/// Bitset helpers for 240-beat `ActiveBeatBitmap` and `KeyframeBitmap`.
#[inline]
pub fn bitmap_get(bm: &[u8; BITMAP_BYTES], beat: u16) -> bool {
    let i = usize::from(beat);
    i < usize::from(BLOCK_BEATS) && ((bm[i >> 3] >> (i & 7)) & 1) != 0
}

#[inline]
pub fn bitmap_set(bm: &mut [u8; BITMAP_BYTES], beat: u16) {
    let i = usize::from(beat);
    if i < usize::from(BLOCK_BEATS) {
        bm[i >> 3] |= 1 << (i & 7);
    }
}

#[inline]
pub fn bitmap_popcount_before(bm: &[u8; BITMAP_BYTES], beat: u16) -> usize {
    let i = usize::from(beat).min(usize::from(BLOCK_BEATS));
    let full = i >> 3;
    let rem = i & 7;
    let mut count = 0usize;
    for &b in &bm[..full] {
        count += b.count_ones() as usize;
    }
    if rem != 0 && full < BITMAP_BYTES {
        count += (bm[full] & ((1u8 << rem) - 1)).count_ones() as usize;
    }
    count
}

#[inline]
pub fn bitmap_popcount(bm: &[u8; BITMAP_BYTES]) -> usize {
    bm.iter().map(|b| b.count_ones() as usize).sum()
}

/// Nearest set bit `<= beat`, if any.
pub fn bitmap_prev_set(bm: &[u8; BITMAP_BYTES], beat: u16) -> Option<u16> {
    let mut i = usize::from(beat.min(BLOCK_BEATS - 1));
    loop {
        let byte_idx = i >> 3;
        let bit_mask = (1u8 << (i & 7)).wrapping_mul(2).wrapping_sub(1);
        let masked = bm[byte_idx] & bit_mask;
        if masked != 0 {
            let high_bit = 7 - masked.leading_zeros() as usize;
            return Some(((byte_idx << 3) | high_bit) as u16);
        }
        if byte_idx == 0 {
            return None;
        }
        i = (byte_idx << 3) - 1;
    }
}

/// Nearest set bit `>= beat`, if any.
pub fn bitmap_next_set(bm: &[u8; BITMAP_BYTES], beat: u16) -> Option<u16> {
    let start = usize::from(beat);
    if start >= usize::from(BLOCK_BEATS) {
        return None;
    }
    let mut byte_idx = start >> 3;
    let mut mask = !((1u8 << (start & 7)) - 1);
    while byte_idx < BITMAP_BYTES {
        let masked = bm[byte_idx] & mask;
        if masked != 0 {
            let low_bit = masked.trailing_zeros() as usize;
            let idx = (byte_idx << 3) | low_bit;
            return (idx < usize::from(BLOCK_BEATS)).then_some(idx as u16);
        }
        byte_idx += 1;
        mask = 0xff;
    }
    None
}
