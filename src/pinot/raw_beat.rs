//! Uncompressed 16-beat raw PTY stream format (`PNRAW001` / `.pnraw`).
//!
//! Zero XOR, zero fake-damage suppression, zero cursor-blink filtering,
//! zero RLE/Zstd compression, and zero keyframes: strictly 16 Hz (`62.5 ms`)
//! beat boundary markers separating exact unmodified `read(2)` PTY chunks.
//!
//! Binary layout:
//! - Header (16 B): `"PNRAW001"` | `rows: u16 LE` | `cols: u16 LE` | `beat_hz: u16 LE (16)` | `subbeats_per_beat: u16 LE (64)`
//! - Sequential records:
//!   - `0xB0` (`REC_BEAT`, 1 B): explicit 62.5 ms beat boundary marker
//!   - `0x01` (`REC_VT_OUT`, 1+1+4+len B): `subbeat: u8`, `len: u32 LE`, raw bytes
//!   - `0x02` (`REC_RESIZE`, 6 B): `subbeat: u8`, `rows: u16 LE`, `cols: u16 LE`
//!   - `0x03` (`REC_INPUT`, 1+1+4+len B): `subbeat: u8`, `len: u32 LE`, raw bytes
//!   - `0xFF` (`REC_END`, 5 B): `exit_code: i32 LE`

use super::archive::PinotArchive;
use super::recorder::PinotRecorder;
use super::vt::PinotVt;
use super::{Codec, BEAT_HZ, SUB_TICKS};
use crate::{Error, Result};

/// File header magic for uncompressed 16-beat raw VT captures.
pub const MAGIC_RAW_BEAT: &[u8; 8] = b"PNRAW001";
pub const HEADER_LEN: usize = 16;

pub const REC_VT_OUT: u8 = 0x01;
pub const REC_RESIZE: u8 = 0x02;
pub const REC_INPUT: u8 = 0x03;
pub const REC_BEAT: u8 = 0xB0;
pub const REC_END: u8 = 0xFF;

/// Maximum allowed single chunk length when decoding a `.pnraw` file (16 MiB).
const MAX_CHUNK_LEN: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawBeatRecord {
    Beat,
    VtOut { subbeat: u8, bytes: Vec<u8> },
    Resize { subbeat: u8, rows: u16, cols: u16 },
    Input { subbeat: u8, bytes: Vec<u8> },
    End { exit_code: i32 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawBeatStats {
    pub beats: u64,
    pub active_beats: u64,
    pub vt_chunks: u64,
    pub vt_bytes: u64,
    pub input_chunks: u64,
    pub input_bytes: u64,
    pub resizes: u64,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawBeatStream {
    pub rows: u16,
    pub cols: u16,
    pub beat_hz: u16,
    pub subbeats_per_beat: u16,
    pub records: Vec<RawBeatRecord>,
}

/// Append-only writer emitting verbatim PTY bytes and literal `0xB0` beat markers.
pub struct RawBeatWriter {
    buf: Vec<u8>,
    pub stats: RawBeatStats,
    beat_had_vt: bool,
}

impl RawBeatWriter {
    pub fn new(rows: u16, cols: u16) -> Self {
        let mut buf = Vec::with_capacity(64 * 1024);
        buf.extend_from_slice(MAGIC_RAW_BEAT);
        buf.extend_from_slice(&rows.to_le_bytes());
        buf.extend_from_slice(&cols.to_le_bytes());
        buf.extend_from_slice(&(BEAT_HZ as u16).to_le_bytes());
        buf.extend_from_slice(&(SUB_TICKS as u16).to_le_bytes());
        Self { buf, stats: RawBeatStats::default(), beat_had_vt: false }
    }

    pub fn write_beat(&mut self) {
        self.buf.push(REC_BEAT);
        self.stats.beats += 1;
        if self.beat_had_vt {
            self.stats.active_beats += 1;
            self.beat_had_vt = false;
        }
    }

    pub fn write_vt_out(&mut self, subbeat: u8, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.buf.push(REC_VT_OUT);
        self.buf.push(subbeat & 63);
        self.buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(bytes);
        self.stats.vt_chunks += 1;
        self.stats.vt_bytes += bytes.len() as u64;
        self.beat_had_vt = true;
    }

    pub fn write_resize(&mut self, subbeat: u8, rows: u16, cols: u16) {
        self.buf.push(REC_RESIZE);
        self.buf.push(subbeat & 63);
        self.buf.extend_from_slice(&rows.to_le_bytes());
        self.buf.extend_from_slice(&cols.to_le_bytes());
        self.stats.resizes += 1;
    }

    pub fn write_input(&mut self, subbeat: u8, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.buf.push(REC_INPUT);
        self.buf.push(subbeat & 63);
        self.buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(bytes);
        self.stats.input_chunks += 1;
        self.stats.input_bytes += bytes.len() as u64;
    }

    pub fn write_end(&mut self, exit_code: i32) {
        self.buf.push(REC_END);
        self.buf.extend_from_slice(&exit_code.to_le_bytes());
        self.stats.exit_code = Some(exit_code);
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

impl RawBeatStream {
    pub fn decode(data: &[u8]) -> Result<Self> {
        if data.len() < HEADER_LEN || &data[..8] != MAGIC_RAW_BEAT {
            return Err(Error::Corrupt);
        }
        let rows = u16::from_le_bytes([data[8], data[9]]);
        let cols = u16::from_le_bytes([data[10], data[11]]);
        let beat_hz = u16::from_le_bytes([data[12], data[13]]);
        let subbeats_per_beat = u16::from_le_bytes([data[14], data[15]]);
        if rows == 0 || cols == 0 || beat_hz == 0 || subbeats_per_beat == 0 {
            return Err(Error::Corrupt);
        }
        let mut records = Vec::new();
        let mut pos = HEADER_LEN;
        while pos < data.len() {
            let tag = data[pos];
            pos += 1;
            match tag {
                REC_BEAT => records.push(RawBeatRecord::Beat),
                REC_VT_OUT | REC_INPUT => {
                    if pos + 5 > data.len() {
                        return Err(Error::Corrupt);
                    }
                    let subbeat = data[pos];
                    let len = u32::from_le_bytes([
                        data[pos + 1], data[pos + 2], data[pos + 3], data[pos + 4],
                    ]) as usize;
                    pos += 5;
                    if len > MAX_CHUNK_LEN || pos + len > data.len() {
                        return Err(Error::Corrupt);
                    }
                    let bytes = data[pos..pos + len].to_vec();
                    pos += len;
                    if tag == REC_VT_OUT {
                        records.push(RawBeatRecord::VtOut { subbeat, bytes });
                    } else {
                        records.push(RawBeatRecord::Input { subbeat, bytes });
                    }
                }
                REC_RESIZE => {
                    if pos + 5 > data.len() {
                        return Err(Error::Corrupt);
                    }
                    let subbeat = data[pos];
                    let r = u16::from_le_bytes([data[pos + 1], data[pos + 2]]);
                    let c = u16::from_le_bytes([data[pos + 3], data[pos + 4]]);
                    pos += 5;
                    records.push(RawBeatRecord::Resize { subbeat, rows: r, cols: c });
                }
                REC_END => {
                    if pos + 4 > data.len() {
                        return Err(Error::Corrupt);
                    }
                    let code = i32::from_le_bytes([
                        data[pos], data[pos + 1], data[pos + 2], data[pos + 3],
                    ]);
                    pos += 4;
                    records.push(RawBeatRecord::End { exit_code: code });
                }
                _ => return Err(Error::Corrupt),
            }
        }
        Ok(Self { rows, cols, beat_hz, subbeats_per_beat, records })
    }

    pub fn stats(&self) -> RawBeatStats {
        let mut s = RawBeatStats::default();
        let mut beat_had_vt = false;
        for rec in &self.records {
            match rec {
                RawBeatRecord::Beat => {
                    s.beats += 1;
                    if beat_had_vt {
                        s.active_beats += 1;
                        beat_had_vt = false;
                    }
                }
                RawBeatRecord::VtOut { bytes, .. } => {
                    s.vt_chunks += 1;
                    s.vt_bytes += bytes.len() as u64;
                    beat_had_vt = true;
                }
                RawBeatRecord::Input { bytes, .. } => {
                    s.input_chunks += 1;
                    s.input_bytes += bytes.len() as u64;
                }
                RawBeatRecord::Resize { .. } => s.resizes += 1,
                RawBeatRecord::End { exit_code } => s.exit_code = Some(*exit_code),
            }
        }
        s
    }

    /// Deterministically replay verbatim VT chunks through `PinotVt` + `PinotRecorder`
    /// committing strictly at `REC_BEAT` (`0xB0`) 16 Hz boundaries.
    pub fn replay_into_pinot(&self, codec: Codec) -> (PinotArchive, u64) {
        let mut rec = PinotRecorder::new(self.rows, self.cols, codec);
        let mut vt = PinotVt::new(self.rows, self.cols);
        let mut beat = 0u64;
        let mut last_committed = 0u64;
        let mut dirty = false;
        for item in &self.records {
            match item {
                RawBeatRecord::VtOut { bytes, .. } => {
                    vt.feed(&mut rec, bytes);
                    dirty = true;
                }
                RawBeatRecord::Resize { rows, cols, .. } => {
                    vt.on_resize(&mut rec, *rows, *cols);
                    dirty = true;
                }
                RawBeatRecord::Beat => {
                    if vt.on_beat_boundary(&mut rec) {
                        if dirty {
                            rec.commit_beat(beat);
                            last_committed = beat;
                            dirty = false;
                        }
                        beat += 1;
                    }
                }
                RawBeatRecord::Input { .. } => {}
                RawBeatRecord::End { .. } => {
                    vt.release_clear_hold(&mut rec);
                    if dirty {
                        rec.commit_beat(beat);
                        last_committed = beat;
                        dirty = false;
                    }
                }
            }
        }
        vt.release_clear_hold(&mut rec);
        if dirty || beat == 0 {
            rec.commit_beat(beat);
            last_committed = beat;
        }
        (rec.finish(), last_committed)
    }
}

/// Zero-dependency FIPS 180-4 SHA-256 digest returned as lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(hex, "{word:08x}");
    }
    hex
}
