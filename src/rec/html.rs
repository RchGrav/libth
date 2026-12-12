//! A recording as one HTML file that plays in a browser, with no server
//! and no other file.
//!
//! The page holds the player (`web/`), and each chunk as its own block of
//! base64. The player reads a block when its chunk is played, so a long
//! recording opens as fast as a short one. With the archive of the same
//! terminal, the page also holds the archive's lines (`page_lines`), and
//! plays them for the moments the archive holds as lines of text.

use std::io::Write;

use super::chunk::{pack, Chunk, LeadIn};
use super::file::Recording;
use super::page_lines::page_lines;
use crate::io::{MemStorage, Storage};
use crate::reader::Reader;
use crate::zstd_native::compress_stepped;
use crate::{Error, Result};

const MARKUP: &str = include_str!("../../web/player.html");
const INFLATE: &str = include_str!("../../web/fzstd.js");
const READER: &str = include_str!("../../web/reader.js");
const LINES: &str = include_str!("../../web/lines.js");
const CRT: &str = include_str!("../../web/crt.js");
const JOG: &str = include_str!("../../web/jog.js");
const SHAPES: &str = include_str!("../../web/shapes.js");
const PLAYER: &str = include_str!("../../web/player.js");

/// Bitmask constants for visible HTML player controls.
pub const HTML_CTRL_PLAYBACK: u32 = 1 << 0;
pub const HTML_CTRL_SCRUB: u32 = 1 << 1;
pub const HTML_CTRL_SPEED: u32 = 1 << 2;
pub const HTML_CTRL_JOG: u32 = 1 << 3;
pub const HTML_CTRL_FONT_SIZE: u32 = 1 << 4;
pub const HTML_CTRL_TIME: u32 = 1 << 5;
pub const HTML_CTRL_CRT: u32 = 1 << 6;
pub const HTML_CTRL_ALL: u32 = 0x7f;

/// Initial playback, control visibility, and terminal behavior metadata for HTML export.
#[derive(Clone, Copy)]
pub struct HtmlOptions {
    pub initial_speed: f64,
    pub initial_font: Option<u16>,
    pub controls: u32,
    pub autoplay: bool,
    pub loop_playback: bool,
    pub agent_harness: bool,
    pub mouse_reporting: bool,
}

impl Default for HtmlOptions {
    fn default() -> Self {
        Self {
            initial_speed: 1.0,
            initial_font: None,
            controls: HTML_CTRL_ALL,
            autoplay: false,
            loop_playback: false,
            agent_harness: false,
            mouse_reporting: false,
        }
    }
}
/// The Zstandard level of the lines when the export gives none. Why 9 and
/// not 19, the level a chunk of moves is compressed at: a chunk is
/// compressed once, as it closes, while the lines are compressed while
/// the person waits. On 79 MB of lines (2026-12-08) level 19 took 31.6 s
/// for 8.9 MB, 12 took 1.8 s for 9.8 MB, and 9 took 0.9 s for 10.0 MB.
const LINES_LEVEL: i32 = 9;
/// Of the export's progress, the part that reading the lines takes; the
/// rest is compressing them. Both scale with the lines; reading is slower.
const READING_PERCENT: u64 = 90;

/// The colors a page draws with.
#[derive(Clone)]
pub struct Theme {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub palette: [[u8; 3]; 256],
}

impl Default for Theme {
    /// The xterm palette on a dark background.
    fn default() -> Theme {
        const BASE: [[u8; 3]; 16] = [
            [0, 0, 0], [205, 0, 0], [0, 205, 0], [205, 205, 0], [0, 0, 238], [205, 0, 205], [0, 205, 205], [229, 229, 229],
            [127, 127, 127], [255, 0, 0], [0, 255, 0], [255, 255, 0], [92, 92, 255], [255, 0, 255], [0, 255, 255], [255, 255, 255],
        ];
        let step = |v: usize| if v == 0 { 0 } else { (55 + 40 * v) as u8 };
        let palette = std::array::from_fn(|i| match i {
            0..=15 => BASE[i],
            16..=231 => [step((i - 16) / 36), step((i - 16) / 6 % 6), step((i - 16) % 6)],
            _ => [(8 + 10 * (i - 232)) as u8; 3],
        });
        Theme { foreground: [229, 229, 229], background: [22, 24, 29], palette }
    }
}

/// What to export.
pub struct Export<'a> {
    /// The page's title.
    pub title: &'a str,
    pub theme: &'a Theme,
    /// The part of the recording to show; None for all of it. The page
    /// holds whole chunks, so it may hold a little more than it shows.
    pub range_ns: Option<(u64, u64)>,
    /// Compress each chunk again at this Zstandard level; None keeps
    /// already-compressed chunks as the file has them and compresses
    /// uncompressed chunks (such as a live `.tail` chunk) at level 9.
    pub level: Option<i32>,
    /// False: only the `<section>` that plays, to put in a page of your own.
    pub page: bool,
    /// True: open the page with the CRT view turned on.
    pub crt: bool,
    /// Terminal width in columns when the recording has no screen chunks
    /// (for example a plain shell recording); None leaves Fit to the widest line.
    pub cols: Option<u16>,
    /// Called with how much of the export is done, 0 to 99 percent, as it
    /// rises; None for no report.
    pub progress: Option<&'a dyn Fn(u32)>,
}

fn base64(out: &mut dyn Write, bytes: &[u8]) -> std::io::Result<()> {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut line = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = u32::from(c[0]) << 16 | u32::from(*c.get(1).unwrap_or(&0)) << 8 | u32::from(*c.get(2).unwrap_or(&0));
        for k in 0..4 {
            line.push(if k <= c.len() { SET[(n >> (18 - 6 * k) & 63) as usize] } else { b'=' });
        }
    }
    out.write_all(&line)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl Recording {
    /// Writes the recording's screens as HTML.
    pub fn export_html(&mut self, what: &Export, out: &mut dyn Write) -> Result<()> {
        self.export_page(what, &HtmlOptions::default(), None::<&mut Reader<MemStorage>>, out)
    }

    /// Writes the recording as HTML with the lines of `archive`, the
    /// version 4 archive of the same terminal on the same clock.
    pub fn export_html_with_lines<S: Storage>(&mut self, what: &Export, archive: &mut Reader<S>, out: &mut dyn Write) -> Result<()> {
        self.export_page(what, &HtmlOptions::default(), Some(archive), out)
    }

    /// Writes the recording's screens as HTML with extended player options.
    pub fn export_html_with_options(&mut self, what: &Export, opts: &HtmlOptions, out: &mut dyn Write) -> Result<()> {
        self.export_page(what, opts, None::<&mut Reader<MemStorage>>, out)
    }

    /// Writes the recording and archive lines as HTML with extended player options.
    pub fn export_html_with_lines_options<S: Storage>(&mut self, what: &Export, opts: &HtmlOptions, archive: &mut Reader<S>, out: &mut dyn Write) -> Result<()> {
        self.export_page(what, opts, Some(archive), out)
    }

    fn export_page<S: Storage>(&mut self, what: &Export, opts: &HtmlOptions, mut archive: Option<&mut Reader<S>>, out: &mut dyn Write) -> Result<()> {
        let io = |r: std::io::Result<()>| r.map_err(|_| Error::Io);
        let origin = self.origin_ns();
        let mut end = self.end_ns()?;
        if let Some(a) = archive.as_deref_mut() {
            end = end.max(a.committed_through_ns());
        }
        let (from, to) = match what.range_ns {
            Some((a, b)) => (a.clamp(origin, end), b.clamp(origin, end)),
            None => (origin, end),
        };
        if from > to {
            return Err(Error::InvalidArg);
        }
        // The chunks the range touches, the chunk that holds the screen as
        // the range begins, and the chunks those lean on.
        let starts = self.starts();
        let before = starts.iter().copied().rfind(|&s| s <= from);
        let mut keep: Vec<u64> = starts.iter().copied().filter(|&s| Some(s) == before || (s > from && s <= to)).collect();
        if keep.is_empty() {
            keep.extend(starts.first());
        }
        let mut records = Vec::new();
        let mut i = 0;
        while i < keep.len() {
            let record = self.record(keep[i])?;
            let chunk = Chunk::parse(&record)?.0;
            if let Some((base, _)) = chunk.base() {
                if !keep.contains(&base) {
                    keep.push(base);
                }
            }
            let widths = chunk.widths()?;
            let packed = match what.level {
                Some(level) => pack(&chunk.record()?, level)?,
                None if LeadIn::parse(&record)?.is_compressed() => record,
                None => pack(&record, LINES_LEVEL)?,
            };
            records.push((keep[i], widths, packed));
            i += 1;
        }
        records.sort_by_key(|r| r.0);

        // Project width changes onto [from, to], falling back to `what.cols`
        // when no chunk covers the range start (e.g. a plain shell recording).
        let mut initial = None;
        let mut changes = Vec::new();
        let mut first_chunk_cols = None;
        for (_, ws, _) in &records {
            for &(t, w) in ws {
                if w == 0 {
                    continue;
                }
                if first_chunk_cols.is_none() {
                    first_chunk_cols = Some(w);
                }
                if t <= from {
                    initial = Some(w);
                } else if t <= to {
                    changes.push((t, w));
                }
            }
        }
        let mut widths: Vec<(u64, u16)> = Vec::new();
        let start_cols = initial.or_else(|| what.cols.filter(|&c| c > 0)).or(first_chunk_cols);
        if let Some(w) = start_cols {
            widths.push((from, w));
        }
        for (t, w) in changes {
            if widths.last().is_some_and(|&(pt, _)| pt == t) {
                widths.pop();
            }
            if widths.last().is_none_or(|&(_, prev)| prev != w) {
                widths.push((t, w));
            }
        }

        let seconds = |ns: u64| (ns - origin) as f64 / 1e9;
        let mut theme = Vec::with_capacity(6 + 768);
        theme.extend_from_slice(&what.theme.foreground);
        theme.extend_from_slice(&what.theme.background);
        theme.extend(what.theme.palette.iter().flatten());
        if what.page {
            io(write!(out, "<!doctype html>\n<html lang=\"en\">\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<body data-th-standalone>\n", escape(what.title)))?;
        }
        let mut markup = MARKUP.replacen(
            "<section data-th-recording>",
            &format!(
                "<section data-th-recording data-agent-harness=\"{}\" data-mouse-reporting=\"{}\">",
                if opts.agent_harness { "yes" } else { "no" },
                if opts.mouse_reporting { "on" } else { "off" },
            ),
            1,
        );
        if what.crt {
            markup = markup.replacen(
                "<input type=\"checkbox\" disabled> CRT",
                "<input type=\"checkbox\" checked disabled> CRT",
                1,
            );
        }
        let c = opts.controls & HTML_CTRL_ALL;
        if c == 0 {
            markup = markup.replacen("<nav aria-label=\"Recording controls\">", "<nav aria-label=\"Recording controls\" hidden>", 1);
        }
        if (c & (HTML_CTRL_PLAYBACK | HTML_CTRL_SPEED | HTML_CTRL_FONT_SIZE | HTML_CTRL_CRT | HTML_CTRL_TIME)) == 0 {
            markup = markup.replacen("<div data-controls-row>", "<div data-controls-row hidden>", 1);
        }
        if (c & HTML_CTRL_PLAYBACK) == 0 {
            markup = markup.replacen("<button type=\"button\" data-playback disabled>", "<button type=\"button\" data-playback hidden disabled>", 1);
        }
        if (c & HTML_CTRL_SPEED) == 0 {
            markup = markup.replacen("<label data-speed>", "<label data-speed hidden>", 1);
        }
        if (c & HTML_CTRL_FONT_SIZE) == 0 {
            markup = markup.replacen("<label data-size>", "<label data-size hidden>", 1);
        }
        if (c & HTML_CTRL_CRT) == 0 {
            markup = markup.replacen("<label data-crt ", "<label data-crt hidden ", 1);
        }
        if (c & HTML_CTRL_TIME) == 0 {
            markup = markup.replacen("<output data-time>", "<output data-time hidden>", 1);
        }
        if (c & HTML_CTRL_JOG) == 0 {
            markup = markup.replacen("<div data-th-jog>", "<div data-th-jog hidden>", 1);
        }
        if (c & HTML_CTRL_SCRUB) == 0 {
            markup = markup.replacen("<input type=\"range\" data-scrub ", "<input type=\"range\" data-scrub hidden ", 1);
        }
        io(out.write_all(markup.as_bytes()))?;
        io(write!(out, "<script type=\"application/json\" data-th-head>{{\"from\":{},\"to\":{},\"theme\":\"", seconds(from), seconds(to)))?;
        io(base64(out, &theme))?;
        io(out.write_all(b"\""))?;
        if !widths.is_empty() {
            io(out.write_all(b",\"widths\":["))?;
            for (idx, &(t, w)) in widths.iter().enumerate() {
                io(write!(out, "{}[{},{}]", if idx == 0 { "" } else { "," }, seconds(t), w))?;
            }
            io(out.write_all(b"]"))?;
        }
        let speed = if opts.initial_speed.is_finite() { opts.initial_speed.clamp(-1000.0, 1000.0) } else { 1.0 };
        io(write!(out, ",\"speed\":{speed},\"controls\":{c}"))?;
        if let Some(font) = opts.initial_font {
            if font == 0 {
                io(out.write_all(b",\"font\":\"fit\""))?;
            } else {
                io(write!(out, ",\"font\":{}", font.clamp(8, 128)))?;
            }
        }
        if opts.autoplay {
            io(out.write_all(b",\"autoplay\":true"))?;
        }
        if opts.loop_playback {
            io(out.write_all(b",\"loop\":true"))?;
        }
        io(out.write_all(b"}</script>\n"))?;
        for (start, _, record) in &records {
            // The chunk's start, in nanoseconds from the recording's first moment.
            io(write!(out, "<script type=\"application/octet-stream\" data-th-chunk=\"{}\">", start - origin))?;
            io(base64(out, record))?;
            io(out.write_all(b"</script>\n"))?;
        }
        if let Some(a) = archive {
            let mut reported = 0;
            let mut report = |percent: u64| {
                if let Some(progress) = what.progress {
                    let percent = percent.min(99) as u32;
                    if percent > reported {
                        reported = percent;
                        progress(percent);
                    }
                }
            };
            let block = page_lines(a, origin, from, to, &mut |done, total| report(done * READING_PERCENT / total.max(1)))?;
            let level = what.level.unwrap_or(LINES_LEVEL);
            let squeezed = compress_stepped(&block, level, &mut |done, total| {
                report(READING_PERCENT + (done as u64) * (100 - READING_PERCENT) / (total.max(1) as u64))
            })?;
            let (kind, bytes) = match squeezed {
                Some(z) => ("zstd", z),
                None => ("stored", block),
            };
            io(write!(out, "<script type=\"application/octet-stream\" data-th-lines=\"{kind}\">"))?;
            io(base64(out, &bytes))?;
            io(out.write_all(b"</script>\n"))?;
        }
        io(write!(out, "<script>\n{INFLATE}\n{READER}\n{LINES}\n{CRT}\n{JOG}\n{SHAPES}\n{PLAYER}</script>\n</section>\n"))
    }
}
