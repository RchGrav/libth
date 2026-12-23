//! Clean human-readable UTF-8 transcript extraction from raw VT byte streams.
//!
//! Feeds VT bytes through the authoritative `PinotVt` + `PinotRecorder` state
//! machine so `\r` spinner overwrites, `\x08` backspaces, `CSI K`/`2J` erases,
//! cursor jumps, `ED 3` resize redumps, and `?1049h` alternate-screen frames
//! resolve into clean readable text.

use super::recorder::PinotRecorder;
use super::search_pinot::dump_screen_text;
use super::vt::PinotVt;
use super::Codec;
use std::borrow::Cow;

const MAX_CELLS: usize = 262_144;

fn normalize_bare_lf(raw: &[u8], is_pty: bool) -> Cow<'_, [u8]> {
    if is_pty && raw.contains(&b'\r') {
        return Cow::Borrowed(raw);
    }
    let mut needs = false;
    for (i, &b) in raw.iter().enumerate() {
        if b == b'\n' && (i == 0 || raw[i - 1] != b'\r') {
            needs = true;
            break;
        }
    }
    if !needs {
        return Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 32 + 16);
    for (i, &b) in raw.iter().enumerate() {
        if b == b'\n' && (i == 0 || raw[i - 1] != b'\r') {
            out.push(b'\r');
        }
        out.push(b);
    }
    Cow::Owned(out)
}

/// Find the byte offset of the next DEC private reset (`CSI ? ... l`) that
/// disables alternate screen (`47`, `1047`, or `1049`).
fn find_alt_exit(data: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0usize;
    while i + 4 < data.len() {
        if data[i] == 0x1b && data[i + 1] == b'[' && data[i + 2] == b'?' {
            let mut j = i + 3;
            let mut num = 0u32;
            let mut has_num = false;
            let mut matches_alt = false;
            while j < data.len() {
                let c = data[j];
                if c.is_ascii_digit() {
                    num = num.saturating_mul(10).saturating_add(u32::from(c - b'0'));
                    has_num = true;
                    j += 1;
                } else if c == b';' {
                    if has_num && matches!(num, 47 | 1047 | 1049) {
                        matches_alt = true;
                    }
                    num = 0;
                    has_num = false;
                    j += 1;
                } else if c == b'l' {
                    if has_num && matches!(num, 47 | 1047 | 1049) {
                        matches_alt = true;
                    }
                    if matches_alt {
                        return Some((i, j + 1));
                    }
                    i = j + 1;
                    break;
                } else {
                    i = j + 1;
                    break;
                }
            }
            if j >= data.len() {
                break;
            }
        } else {
            i += 1;
        }
    }
    None
}

fn trim_trailing_blank_lines(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        String::new()
    } else {
        let mut s = lines.join("\n");
        s.push('\n');
        s
    }
}

fn strip_residual_controls(text: String) -> String {
    if !text
        .bytes()
        .any(|b| b < 0x20 && b != b'\n' && b != b'\t')
    {
        return text;
    }
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

/// Convert a raw VT byte stream into clean, human-readable UTF-8 text.
pub fn clean_vt_bytes(raw: &[u8], rows: u16, cols: u16, is_pty: bool) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let cols = if cols > 0 { cols.min(1024) } else { 200 };
    let mut rows = if rows > 0 { rows.min(1024) } else { 50 };
    if usize::from(rows) * usize::from(cols) > MAX_CELLS {
        rows = (MAX_CELLS / usize::from(cols)).max(1) as u16;
    }

    let input = normalize_bare_lf(raw, is_pty);
    let mut rec = PinotRecorder::new(rows, cols, Codec::Stored);
    let mut vt = PinotVt::new(rows, cols);
    let mut last_alt_text = String::new();
    let mut rest: &[u8] = &input;

    while let Some((start, end)) = find_alt_exit(rest) {
        if start > 0 {
            vt.feed(&mut rec, &rest[..start]);
        }
        if vt.is_alt_screen() {
            vt.sync_active_glyphs(&mut rec.glyphs);
            let snap = trim_trailing_blank_lines(&dump_screen_text(vt.active_screen(), &rec.glyphs));
            if !snap.is_empty() {
                last_alt_text = snap;
            }
        }
        vt.feed(&mut rec, &rest[start..end]);
        rest = &rest[end..];
    }
    if !rest.is_empty() {
        vt.feed(&mut rec, rest);
    }
    vt.finish(&mut rec);

    let mut out = String::new();
    let lines = &rec.logical.lines;
    let skip = usize::from(rec.logical.inherited_rows).min(lines.len());
    for (idx, line) in lines.iter().enumerate().skip(skip) {
        if line.truncated {
            continue;
        }
        let clean = line.text.trim_end_matches('\r');
        if idx + 1 == lines.len() && !line.hard_newline && clean.is_empty() {
            continue;
        }
        out.push_str(clean);
        out.push('\n');
    }
    if rec.spatial_curr.h_spatial > 0 {
        let sp = trim_trailing_blank_lines(&dump_screen_text(&rec.spatial_curr.grid, &rec.glyphs));
        if !sp.is_empty() {
            out.push_str(&sp);
        }
    }
    if out.trim().is_empty() && !last_alt_text.is_empty() {
        out.push_str(&last_alt_text);
    }
    strip_residual_controls(out)
}

#[cfg(test)]
mod tests {
    use super::clean_vt_bytes;

    #[test]
    fn resolves_spinner_cr_overwrites() {
        let raw = "⠋ Working...\r⠙ Working...\r✓ Done!\x1b[K\r\n".as_bytes();
        assert_eq!(clean_vt_bytes(raw, 24, 80, true), "✓ Done!\n");
        let longer = "spin-1\rspin-2\rFINAL-CLEAN\r\n".as_bytes();
        assert_eq!(clean_vt_bytes(longer, 24, 80, true), "FINAL-CLEAN\n");
    }

    #[test]
    fn resolves_backspace_and_erase_in_line() {
        let raw = b"abc\x08\x08XY\r\nfoobar\rbaz\x1b[K\r\n";
        assert_eq!(clean_vt_bytes(raw, 24, 80, true), "aXY\nbaz\n");
    }

    #[test]
    fn normalizes_non_pty_bare_lf_with_sgr() {
        let raw = b"\x1b[32;44mEditor run\x1b[0m\nSecond run\n";
        assert_eq!(clean_vt_bytes(raw, 24, 80, false), "Editor run\nSecond run\n");
    }

    #[test]
    fn captures_alt_screen_active_and_exited() {
        let active = b"\x1b[?1049h\x1b[2J\x1b[12;24H\x1b[1;37mCENTER CRT TEST\x1b[0m";
        let txt = clean_vt_bytes(active, 24, 80, true);
        assert!(txt.contains("CENTER CRT TEST"), "got: {txt:?}");
        assert!(!txt.contains('\x1b'));

        let exited = b"\x1b[?1049h\x1b[2J\x1b[5;10HALT ONLY TEXT\x1b[?1049l";
        let txt2 = clean_vt_bytes(exited, 24, 80, true);
        assert!(txt2.contains("ALT ONLY TEXT"), "got: {txt2:?}");
        assert!(!txt2.contains('\x1b'));
    }

    #[test]
    fn deduplicates_ed3_resize_redump() {
        let mut raw = Vec::new();
        for i in 0..8 {
            raw.extend_from_slice(format!("Header line {i}\r\n").as_bytes());
        }
        raw.extend_from_slice(b"\x1b[2J\x1b[3J\x1b[H");
        for i in 0..8 {
            raw.extend_from_slice(format!("Header line {i}\r\n").as_bytes());
        }
        raw.extend_from_slice(b"After resize\r\n");
        let txt = clean_vt_bytes(&raw, 24, 80, true);
        assert_eq!(txt.matches("Header line 0").count(), 1, "got: {txt:?}");
        assert!(txt.contains("After resize"), "got: {txt:?}");
    }
}
