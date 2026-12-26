//! Section 9 exports: real WebGL self-contained `.html` (gated on
//! `feature = "player"`), real `.mp4` rasterization via `ffmpeg` pipe,
//! and `--binary` standalone executable with `PINBIN01` trailer.

use super::archive::PinotArchive;
#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
#[path = "export_clip.rs"]
mod export_clip;
use super::MAGIC_BIN_TRAILER;
#[cfg(not(all(feature = "player", not(target_arch = "wasm32"))))]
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

/// Extract an embedded `PINOT002` archive from a `PINBIN01` executable trailer.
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

/// Export a self-contained WebGL HTML page reusing `crates/libth`'s real player bundle.
/// Returns `Error::Unsupported` when the `player` feature is disabled.
#[cfg(not(all(feature = "player", not(target_arch = "wasm32"))))]
pub fn export_html(_archive: &PinotArchive, _title: &str) -> Result<String> {
    Err(Error::Unsupported)
}

#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub fn export_html(archive: &PinotArchive, title: &str) -> Result<String> {
    use crate::html::{HtmlOptions, Theme};
    export_options(archive,title,&Theme::default(),false,&HtmlOptions::default())
}

#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) fn export_options(archive: &PinotArchive, title: &str, theme: &crate::html::Theme,
    crt: bool, opts: &crate::html::HtmlOptions) -> Result<String> {
    export_chapter(archive, title, theme, crt, opts, None, (0, 1, ""))
}

#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) fn export_chapter(
    archive: &PinotArchive,
    title: &str,
    theme: &crate::html::Theme,
    crt: bool,
    opts: &crate::html::HtmlOptions,
    range_s: Option<(f64, f64)>,
    chapter: (usize, usize, &str),
) -> Result<String> {
    use crate::html::{json_string, safe_json_script, write_markup, write_options, write_scripts};
    use std::io::Write as _;

    let (clipped, from_s, to_s) = export_clip::clip_archive(archive, range_s)?;
    let archive = clipped.as_ref();
    let encoded = if archive.codec == super::Codec::Stored {
        let mut z = archive.clone();
        z.codec = super::Codec::Zstd;
        z.encode()?
    } else {
        archive.encode()?
    };
    let b64 = super_b64(&encoded);
    let theme_b64 = super_b64(&theme.pack_bytes());
    let escaped = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let (index, count, ch_name) = chapter;
    let name_json = if ch_name.is_empty() {
        String::new()
    } else {
        format!(",\"name\":{}", json_string(ch_name))
    };
    let options = if index == 0 {
        let mut buf = Vec::new();
        write_options(&mut buf, crt, opts)?;
        String::from_utf8(buf).map_err(|_| crate::Error::Io)?
    } else {
        String::new()
    };
    let head_json = format!(
        "{{\"theme\":\"{theme_b64}\",\"from\":{from_s:.4},\"to\":{to_s:.4},\"widths\":[[0,{}]],\"format\":\"pinot002\"{name_json}{options}}}",
        archive.initial_cols
    );

    let mut out = Vec::new();
    if index == 0 {
        let _ = writeln!(out, "<!doctype html><html><head><meta charset=\"utf-8\"><title>{escaped}</title></head><body data-th-standalone>");
        write_markup(&mut out, crt, opts)?;
    }
    let _ = writeln!(out, "<script type=\"application/json\" data-th-head>{head_json}</script>");
    if index == 0 {
        if let Some(ref pres) = opts.presentation_json {
            let _ = writeln!(
                out,
                "<script type=\"application/json\" data-th-presentation>{}</script>",
                safe_json_script(pres)
            );
        }
    }
    let _ = writeln!(
        out,
        "<script type=\"text/plain\" data-pinot-archive=\"{escaped}\" data-th-seg=\"{index}\" data-pinot-rows=\"{}\" data-pinot-cols=\"{}\" data-pinot-beats=\"{}\">{b64}</script>",
        archive.initial_rows, archive.initial_cols, archive.total_beats
    );
    if index + 1 >= count.max(1) {
        write_scripts(&mut out, opts)?;
        let _ = writeln!(out, "</body></html>");
    }
    String::from_utf8(out).map_err(|_| crate::Error::Io)
}

#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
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

/// Pipe arguments for `ffmpeg -c:v libx264 -movflags +faststart`.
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

/// Stream RGB24 frames for every beat `0..archive.total_beats`, repeating the
/// last rendered frame across silent beat gaps so playback duration matches wall time.
pub fn write_mp4_frames<W: std::io::Write>(
    archive: &PinotArchive,
    mut w: W,
) -> std::result::Result<u64, String> {
    use super::player::PinotPlayer;
    use super::raster::rasterize_rgb24_at;

    let mut player = PinotPlayer::from_archive(archive.clone());
    let mut last_rgb = rasterize_rgb24_at(&player.compose_native(), &player.glyphs, 0).2;
    let mut next_beat = 0u64;
    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(super::BLOCK_BEATS);
        for rec in &blk.records {
            let abs = base + u64::from(rec.beat_in_block);
            while next_beat < abs {
                w.write_all(&last_rgb).map_err(|e| format!("ffmpeg pipe error: {e}"))?;
                next_beat += 1;
            }
            player.apply_forward(rec).map_err(|e| format!("decode error: {e:?}"))?;
            let view = player.compose_native();
            last_rgb = rasterize_rgb24_at(&view, &player.glyphs, abs.saturating_mul(super::BEAT_NS)).2;
            w.write_all(&last_rgb).map_err(|e| format!("ffmpeg pipe error: {e}"))?;
            next_beat = abs.saturating_add(1);
        }
    }
    while next_beat < archive.total_beats {
        w.write_all(&last_rgb).map_err(|e| format!("ffmpeg pipe error: {e}"))?;
        next_beat += 1;
    }
    Ok(next_beat)
}

/// Rasterize every beat in `archive` and pipe RGB24 frames into `ffmpeg`.
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub fn export_mp4(archive: &PinotArchive, out_path: &std::path::Path) -> std::result::Result<(), String> {
    use super::raster::frame_pixel_size;
    use std::process::{Command, Stdio};

    let (w, h) = frame_pixel_size(archive.initial_rows, archive.initial_cols);
    let args = export_mp4_command(&out_path.display().to_string(), w, h, super::BEAT_HZ);
    let mut child = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to launch ffmpeg (is ffmpeg installed?): {e}"))?;
    let mut stdin = child.stdin.take().ok_or("ffmpeg stdin unavailable")?;
    write_mp4_frames(archive, &mut stdin)?;
    drop(stdin);
    let out = child.wait_with_output().map_err(|e| format!("ffmpeg wait failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffmpeg exited {}: {}", out.status, err.trim()));
    }
    Ok(())
}
