//! Standalone executable recording bundles (`THBIN006` trailer and raw `.th6` append).
//!
//! Supports turning any Format 6 recording (plus optional `.runs` run index
//! and player options) into a single self-contained runnable binary in two ways:
//! 1. Structured export (`pack_bundle` / `export_standalone_binary`), appending
//!    `[th6][runs][options][lengths][crc32c]["THBIN006"]` onto a compiled runner binary.
//! 2. Raw concatenation (`cat thplay recording.th6 > my_demo && chmod +x my_demo`),
//!    detected automatically by scanning for a trailing `THREC006` stream whose
//!    chunk records and `THIX` index reach exact EOF.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use super::chunk::{LeadIn, LEAD_IN};
use super::file::{FILE_MAGIC, HEADER};
use super::{put_var, Rd};
use crate::crc::crc32c;
use crate::{Error, Result};

/// 8-byte trailer magic at the end of a structured standalone recording binary.
pub const BUNDLE_MAGIC: &[u8; 8] = b"THBIN006";
const TRAILER_LEN: usize = 8 + 8 + 4 + 4 + 8; // th6_len + runs_len + opts_len + crc32c + magic = 32
const INDEX_MAGIC: &[u8; 4] = b"THIX";

/// Playback and feature options embedded in a standalone recording binary.
#[derive(Clone, Debug, PartialEq)]
pub struct BundleOptions {
    pub title: String,
    pub initial_speed: f64,
    pub loop_playback: bool,
    /// When false, disables the interactive log filter at runtime even if the
    /// runner binary was compiled with the `log-filter` Cargo feature.
    pub filter_enabled: bool,
}

impl Default for BundleOptions {
    fn default() -> Self {
        Self {
            title: String::new(),
            initial_speed: 1.0,
            loop_playback: false,
            filter_enabled: true,
        }
    }
}

impl BundleOptions {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(1); // options schema version 1
        let flags = u8::from(self.loop_playback) | (u8::from(self.filter_enabled) << 1);
        out.push(flags);
        let speed = if self.initial_speed.is_finite() && self.initial_speed != 0.0 {
            self.initial_speed.clamp(-64.0, 64.0)
        } else {
            1.0
        };
        out.extend_from_slice(&speed.to_le_bytes());
        let title_bytes = self.title.as_bytes();
        put_var(&mut out, title_bytes.len() as u64);
        out.extend_from_slice(title_bytes);
        out
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Ok(Self::default());
        }
        let mut rd = Rd::new(bytes);
        let ver = rd.byte()?;
        if ver != 1 {
            return Err(Error::Unsupported);
        }
        let flags = rd.byte()?;
        let speed = f64::from_le_bytes(rd.take(8)?.try_into().unwrap());
        let tlen = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let title = std::str::from_utf8(rd.take(tlen)?)
            .map_err(|_| Error::Corrupt)?
            .to_owned();
        if !rd.end() {
            return Err(Error::Corrupt);
        }
        Ok(Self {
            title,
            initial_speed: if speed.is_finite() && speed != 0.0 { speed } else { 1.0 },
            loop_playback: flags & 1 != 0,
            filter_enabled: flags & 2 != 0,
        })
    }
}

/// Extracted recording payload found at the end of a standalone executable.
#[derive(Clone, Debug)]
pub struct BundlePayload {
    /// Bytes of the `.th6` spatial recording.
    pub th6: Vec<u8>,
    /// Optional bytes of the `.runs` run index.
    pub runs: Option<Vec<u8>>,
    /// Embedded playback and filter configuration.
    pub options: BundleOptions,
    /// True when the recording was raw-appended (`cat runner rec.th6 > out`)
    /// rather than wrapped in a `THBIN006` trailer.
    pub raw_appended: bool,
}

/// Encodes `[th6][runs][opts][32-byte THBIN006 trailer]` ready to append onto a binary.
pub fn pack_bundle_trailer(
    th6: &[u8],
    runs: Option<&[u8]>,
    opts: &BundleOptions,
) -> Result<Vec<u8>> {
    if th6.len() < HEADER as usize || &th6[..8] != FILE_MAGIC {
        return Err(Error::InvalidArg);
    }
    let runs_bytes = runs.unwrap_or(&[]);
    let opts_bytes = opts.encode();
    let opts_len = u32::try_from(opts_bytes.len()).map_err(|_| Error::BudgetExceeded)?;

    let payload_len = th6
        .len()
        .checked_add(runs_bytes.len())
        .and_then(|n| n.checked_add(opts_bytes.len()))
        .and_then(|n| n.checked_add(TRAILER_LEN))
        .ok_or(Error::BudgetExceeded)?;

    let mut out = Vec::with_capacity(payload_len);
    out.extend_from_slice(th6);
    out.extend_from_slice(runs_bytes);
    out.extend_from_slice(&opts_bytes);
    out.extend_from_slice(&(th6.len() as u64).to_le_bytes());
    out.extend_from_slice(&(runs_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&opts_len.to_le_bytes());
    let sum = crc32c(&out);
    out.extend_from_slice(&sum.to_le_bytes());
    out.extend_from_slice(BUNDLE_MAGIC);
    Ok(out)
}

/// Returns the byte offset where an existing appended bundle (either `THBIN006`
/// or raw `.th6`) begins inside `exe_bytes`, or `None` if `exe_bytes` is a plain runner.
pub fn find_bundle_offset(exe_bytes: &[u8]) -> Result<Option<usize>> {
    if exe_bytes.len() >= TRAILER_LEN && &exe_bytes[exe_bytes.len() - 8..] == BUNDLE_MAGIC {
        let foot = &exe_bytes[exe_bytes.len() - TRAILER_LEN..];
        let th6_len = usize::try_from(u64::from_le_bytes(foot[0..8].try_into().unwrap()))
            .map_err(|_| Error::Corrupt)?;
        let runs_len = usize::try_from(u64::from_le_bytes(foot[8..16].try_into().unwrap()))
            .map_err(|_| Error::Corrupt)?;
        let opts_len = u32::from_le_bytes(foot[16..20].try_into().unwrap()) as usize;
        let total = th6_len
            .checked_add(runs_len)
            .and_then(|n| n.checked_add(opts_len))
            .and_then(|n| n.checked_add(TRAILER_LEN))
            .ok_or(Error::Corrupt)?;
        if total > exe_bytes.len() {
            return Err(Error::Corrupt);
        }
        return Ok(Some(exe_bytes.len() - total));
    }
    Ok(find_raw_th6_offset(exe_bytes))
}

/// Extracts an embedded recording from `exe_bytes` if one is appended (`THBIN006`
/// or raw `.th6`), returning `Ok(None)` when `exe_bytes` is an unbundled binary.
/// Returns `Err(Error::Corrupt)` if a `THBIN006` trailer is present with a bad CRC or length.
pub fn unpack_from_bytes(exe_bytes: &[u8]) -> Result<Option<BundlePayload>> {
    if exe_bytes.len() >= TRAILER_LEN && &exe_bytes[exe_bytes.len() - 8..] == BUNDLE_MAGIC {
        let foot_start = exe_bytes.len() - TRAILER_LEN;
        let foot = &exe_bytes[foot_start..];
        let th6_len = usize::try_from(u64::from_le_bytes(foot[0..8].try_into().unwrap()))
            .map_err(|_| Error::Corrupt)?;
        let runs_len = usize::try_from(u64::from_le_bytes(foot[8..16].try_into().unwrap()))
            .map_err(|_| Error::Corrupt)?;
        let opts_len = u32::from_le_bytes(foot[16..20].try_into().unwrap()) as usize;
        let expected_crc = u32::from_le_bytes(foot[20..24].try_into().unwrap());
        let data_len = th6_len
            .checked_add(runs_len)
            .and_then(|n| n.checked_add(opts_len))
            .ok_or(Error::Corrupt)?;
        let start = foot_start.checked_sub(data_len).ok_or(Error::Corrupt)?;
        let crc_end = exe_bytes.len() - 12; // up through th6_len + runs_len + opts_len
        if crc32c(&exe_bytes[start..crc_end]) != expected_crc {
            return Err(Error::Corrupt);
        }
        let th6_end = start + th6_len;
        let runs_end = th6_end + runs_len;
        let th6 = exe_bytes[start..th6_end].to_vec();
        if th6.len() < HEADER as usize || &th6[..8] != FILE_MAGIC {
            return Err(Error::Corrupt);
        }
        let runs = (runs_len > 0).then(|| exe_bytes[th6_end..runs_end].to_vec());
        let options = BundleOptions::decode(&exe_bytes[runs_end..foot_start])?;
        return Ok(Some(BundlePayload {
            th6,
            runs,
            options,
            raw_appended: false,
        }));
    }

    if let Some(off) = find_raw_th6_offset(exe_bytes) {
        return Ok(Some(BundlePayload {
            th6: exe_bytes[off..].to_vec(),
            runs: None,
            options: BundleOptions::default(),
            raw_appended: true,
        }));
    }
    Ok(None)
}

/// Reopen the running binary even if installation replaced its directory entry
/// during the recording. A resolved pathname can point at a different build.
pub fn runner_path() -> std::io::Result<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    if Path::new("/proc/self/exe").exists() {
        return Ok("/proc/self/exe".into());
    }
    std::env::current_exe()
}

/// Checks the running binary for an appended recording bundle.
pub fn detect_self_bundle() -> Result<Option<BundlePayload>> {
    let exe = runner_path().map_err(|_| Error::Io)?;
    let bytes = fs::read(exe).map_err(|_| Error::Io)?;
    unpack_from_bytes(&bytes)
}

/// Builds a standalone runnable recording binary at `out_exe` by copying `runner_exe`
/// (stripping any previously appended bundle) and appending a `THBIN006` recording trailer.
pub fn export_standalone_binary(
    runner_exe: &Path,
    th6: &[u8],
    runs: Option<&[u8]>,
    opts: &BundleOptions,
    out_exe: &Path,
) -> Result<u64> {
    let runner = fs::read(runner_exe).map_err(|_| Error::Io)?;
    let base_len = match find_bundle_offset(&runner)? {
        Some(off) if off > 0 => off,
        _ => runner.len(),
    };
    let trailer = pack_bundle_trailer(th6, runs, opts)?;
    let mut f = File::create(out_exe).map_err(|_| Error::Io)?;
    f.write_all(&runner[..base_len]).map_err(|_| Error::Io)?;
    f.write_all(&trailer).map_err(|_| Error::Io)?;
    f.flush().map_err(|_| Error::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(0o755)).map_err(|_| Error::Io)?;
    }
    Ok((base_len + trailer.len()) as u64)
}

fn find_raw_th6_offset(bytes: &[u8]) -> Option<usize> {
    // Do not treat a standalone `.th6` file itself (offset 0) as an executable bundle;
    // a runner binary always has at least an executable header ahead of `THREC006`.
    if bytes.len() <= HEADER as usize + 4 {
        return None;
    }
    let mut search_end = bytes.len() - HEADER as usize;
    while search_end > 4 {
        let pos = bytes[..=search_end]
            .windows(8)
            .rposition(|w| w == FILE_MAGIC)?;
        if pos > 0 && is_exact_th6_to_eof(&bytes[pos..]) {
            return Some(pos);
        }
        search_end = pos.saturating_sub(1);
    }
    None
}

fn is_exact_th6_to_eof(slice: &[u8]) -> bool {
    if slice.len() < HEADER as usize || &slice[..8] != FILE_MAGIC {
        return false;
    }
    let mut cur = HEADER as usize;
    let mut chunks = 0usize;
    while cur + LEAD_IN <= slice.len() {
        if &slice[cur..cur + 4] == INDEX_MAGIC {
            break;
        }
        let Ok(lead) = LeadIn::parse(&slice[cur..]) else {
            return false;
        };
        let Some(next) = cur.checked_add(lead.len()) else {
            return false;
        };
        if next > slice.len() {
            return false;
        }
        cur = next;
        chunks += 1;
    }
    if cur == slice.len() {
        return chunks > 0;
    }
    // Check for exact `THIX` index footer reaching `slice.len()`.
    if slice.len() < cur + 20 || &slice[cur..cur + 4] != INDEX_MAGIC || &slice[slice.len() - 4..] != INDEX_MAGIC {
        return false;
    }
    let n = u32::from_le_bytes(slice[slice.len() - 8..slice.len() - 4].try_into().unwrap()) as usize;
    cur + 4 + n * 18 + 16 == slice.len()
}
