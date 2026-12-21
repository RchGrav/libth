//! Section 9 exports: self-contained `.html` (gated on `feature = "player"`),
//! `.mp4` via `ffmpeg` pipe, and `--binary` standalone executable with
//! `PINBIN01` trailer.

use super::archive::PinotArchive;
use super::MAGIC_BIN_TRAILER;
#[cfg(not(feature = "player"))]
use crate::Error;
use crate::Result;

/// Trailer appended to `--binary` self-contained playback executables:
/// `<exe_bytes><archive_bytes><archive_len: u64 LE><"PINBIN01">`.
pub fn pack_binary_bundle(exe_bytes: &[u8], archive_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(exe_bytes.len() + archive_bytes.len() + 16);
    out.extend_from_slice(exe_bytes);
    out.extend_from_slice(archive_bytes);
    out.extend_from_slice(&(archive_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(MAGIC_BIN_TRAILER);
    out
}

/// Extract an embedded `PINOT001` archive from a `PINBIN01` executable trailer.
pub fn unpack_binary_bundle(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 16 || &bytes[bytes.len() - 8..] != MAGIC_BIN_TRAILER {
        return None;
    }
    let len = u64::from_le_bytes(bytes[bytes.len() - 16..bytes.len() - 8].try_into().ok()?) as usize;
    let end = bytes.len() - 16;
    if len > end {
        return None;
    }
    Some(&bytes[end - len..end])
}

/// Export a self-contained HTML page (returns `Error::Unsupported` if `player` feature is off).
#[cfg(not(feature = "player"))]
pub fn export_html(_archive: &PinotArchive, _title: &str) -> Result<String> {
    Err(Error::Unsupported)
}

#[cfg(feature = "player")]
pub fn export_html(archive: &PinotArchive, title: &str) -> Result<String> {
    let encoded = archive.encode()?;
    let b64 = super_b64(&encoded);
    let escaped = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    Ok(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{escaped}</title></head>\
<body><section data-pinot-title=\"{escaped}\" data-pinot-beats=\"{}\" \
data-pinot-rows=\"{}\" data-pinot-cols=\"{}\" data-pinot-archive=\"{b64}\"></section>\
<script>console.log('PINOT001 loaded:',document.querySelector('[data-pinot-archive]').dataset);</script>\
</body></html>\n",
        archive.total_beats, archive.initial_rows, archive.initial_cols
    ))
}

#[cfg(feature = "player")]
fn super_b64(src: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(src.len().div_ceil(3) * 4);
    for c in src.chunks(3) {
        let n = ((c[0] as u32) << 16)
            | ((c.get(1).copied().unwrap_or(0) as u32) << 8)
            | (c.get(2).copied().unwrap_or(0) as u32);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Pipe raw RGB frames to `ffmpeg -c:v libx264 -movflags +faststart`.
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub fn export_mp4_command(out_path: &str, width: u32, height: u32, fps: u32) -> Vec<String> {
    vec![
        "-y".into(),
        "-f".into(), "rawvideo".into(),
        "-pix_fmt".into(), "rgb24".into(),
        "-s".into(), format!("{width}x{height}"),
        "-r".into(), fps.to_string(),
        "-i".into(), "-".into(),
        "-c:v".into(), "libx264".into(),
        "-movflags".into(), "+faststart".into(),
        "-pix_fmt".into(), "yuv420p".into(),
        out_path.into(),
    ]
}
