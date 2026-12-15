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
pub use super::player::{parse_views, ALL as VIEWS_ALL, CLASSIC as VIEW_CLASSIC, STUDIO as VIEW_STUDIO,
                        TERMINAL as VIEW_TERMINAL, WIDE as VIEW_WIDE, LCD as VIEW_LCD};
use super::player::{views, write_scripts};

/// Bitmask constants for visible HTML player controls.
pub const HTML_CTRL_PLAYBACK: u32 = 1 << 0;
pub const HTML_CTRL_SCRUB: u32 = 1 << 1;
pub const HTML_CTRL_SPEED: u32 = 1 << 2;
pub const HTML_CTRL_JOG: u32 = 1 << 3;
pub const HTML_CTRL_FONT_SIZE: u32 = 1 << 4;
pub const HTML_CTRL_TIME: u32 = 1 << 5;
pub const HTML_CTRL_CRT: u32 = 1 << 6;
pub const HTML_CTRL_ALL: u32 = 0x7f;
/// Optional modules outside the visible controls mask.
pub const HTML_STREAM: u32 = 128;
pub const HTML_NO_POINTER: u32 = 256;

/// Initial playback, control visibility, CRT, and presentation metadata for HTML export.
#[derive(Clone)]
pub struct HtmlOptions {
    /// Bitwise union of VIEW_* constants. Zero includes the terminal and classic CRT.
    pub views: u32,
    pub initial_speed: f64,
    pub initial_font: Option<u16>,
    pub controls: u32,
    pub autoplay: bool,
    pub loop_playback: bool,
    pub agent_harness: bool,
    pub mouse_reporting: bool,
    /// Optional CRT display profile identifier (e.g. `"classic"`, `"green"`, `"vga"`, `"modern"`).
    pub crt_profile: Option<String>,
    /// Optional JSON object overriding individual CRT parameters.
    pub crt_params_json: Option<String>,
    /// Optional control visibility mode: `"always"`, `"button"`, `"on-complete"`, or `"hidden"`.
    pub control_visibility: Option<String>,
    /// Optional JSON presentation timeline (see `rec::presentation`).
    pub presentation_json: Option<String>,
    /// Optional display aspect ratio: `"4:3"` (default), `"16:9"` or `"fit-browser"`.
    pub aspect_ratio: Option<String>,
    /// True (default) to embed the interactive log filter (`web/search*.js`).
    pub embed_filter: bool,
}

impl Default for HtmlOptions {
    fn default() -> Self {
        Self {
            views: 0,
            initial_speed: 1.0,
            initial_font: None,
            controls: HTML_CTRL_ALL,
            autoplay: false,
            loop_playback: false,
            agent_harness: false,
            mouse_reporting: false,
            crt_profile: None,
            crt_params_json: None,
            control_visibility: None,
            presentation_json: None,
            aspect_ratio: None,
            embed_filter: true,
        }
    }
}

/// The Zstandard level of the lines when the export gives none.
pub(crate) const LINES_LEVEL: i32 = 12;
/// Of the export's progress, the part that reading the lines takes.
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

impl Theme {
    pub(crate) fn pack_bytes(&self) -> Vec<u8> {
        let mut theme = Vec::with_capacity(6 + 768);
        theme.extend_from_slice(&self.foreground);
        theme.extend_from_slice(&self.background);
        theme.extend(self.palette.iter().flatten());
        theme
    }
}

/// What to export.
pub struct Export<'a> {
    /// The page's title.
    pub title: &'a str,
    pub theme: &'a Theme,
    /// The part of the recording to show; None for all of it.
    pub range_ns: Option<(u64, u64)>,
    /// Compress each chunk again at this Zstandard level; None keeps existing chunks.
    pub level: Option<i32>,
    /// False: only the `<section>` that plays, to put in a page of your own.
    pub page: bool,
    /// True: open the page with the CRT view turned on.
    pub crt: bool,
    /// Terminal width in columns when the recording has no screen chunks.
    pub cols: Option<u16>,
    /// Called with export progress 0..=99 percent; None for no report.
    pub progress: Option<&'a dyn Fn(u32)>,
}

pub(crate) fn base64(out: &mut dyn Write, bytes: &[u8]) -> std::io::Result<()> {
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

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub(crate) fn safe_json_script(json: &str) -> String {
    json.replace("</", "<\\/")
}

pub(crate) fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            '<' => out.push_str("\\u003c"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn write_page_open(out: &mut dyn Write, page: bool, title: &str) -> Result<()> {
    if page {
        write!(
            out,
            "<!doctype html>\n<html lang=\"en\">\n<meta charset=\"utf-8\">\n\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
             <title>{}</title>\n<body data-th-standalone>\n",
            escape(title),
        )
        .map_err(|_| Error::Io)?;
    }
    Ok(())
}

pub(crate) fn write_markup(out: &mut dyn Write, crt: bool, opts: &HtmlOptions) -> Result<()> {
    let mask = views(opts)?;
    let mut markup = MARKUP.replacen(
        "<section data-th-recording>",
        &format!(
            "<section data-th-recording data-agent-harness=\"{}\" data-mouse-reporting=\"{}\" data-views=\"{mask}\">",
            if opts.agent_harness { "yes" } else { "no" },
            if opts.mouse_reporting { "on" } else { "off" },
        ),
        1,
    );
    let crt_on = mask & VIEW_TERMINAL == 0
        || (mask != VIEW_TERMINAL && opts.crt_profile.as_deref().map_or(crt, |p| p != "modern"));
    if crt_on {
        markup = markup.replacen(
            "<input type=\"checkbox\" disabled> CRT",
            "<input type=\"checkbox\" checked disabled> CRT",
            1,
        );
    }
    let c = opts.controls & HTML_CTRL_ALL;
    let hide_nav = c == 0
        || matches!(
            opts.control_visibility.as_deref(),
            Some("hidden" | "button" | "on-complete")
        );
    if hide_nav {
        markup = markup.replacen(
            "<nav aria-label=\"Recording controls\">",
            "<nav aria-label=\"Recording controls\" hidden>",
            1,
        );
    }
    if (c & (HTML_CTRL_PLAYBACK | HTML_CTRL_JOG | HTML_CTRL_SPEED | HTML_CTRL_FONT_SIZE | HTML_CTRL_CRT | HTML_CTRL_TIME)) == 0 {
        markup = markup.replacen("<div data-controls-row>", "<div data-controls-row hidden>", 1);
    }
    if (c & HTML_CTRL_PLAYBACK) == 0 {
        markup = markup.replacen("<button type=\"button\" data-playback disabled>", "<button type=\"button\" data-playback hidden disabled>", 1);
    }
    if !opts.embed_filter {
        markup = markup.replacen("<button type=\"button\" data-find ", "<button type=\"button\" data-find hidden ", 1);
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
    for line in markup.lines() {
        writeln!(out, "{}", line.trim()).map_err(|_| Error::Io)?;
    }
    Ok(())
}

pub(crate) struct ExtractedSegment {
    pub origin: u64,
    pub from: u64,
    pub to: u64,
    pub clipped: bool,
    pub records: Vec<(u64, Vec<u8>)>,
    pub widths: Vec<(u64, u16)>,
}

pub(crate) fn extract_segment(
    rec: &mut Recording,
    range_ns: Option<(u64, u64)>,
    level: Option<i32>,
    cols: Option<u16>,
    extra_end_ns: Option<u64>,
) -> Result<ExtractedSegment> {
    let origin = rec.origin_ns();
    let mut end = rec.end_ns()?;
    if let Some(e) = extra_end_ns {
        end = end.max(e);
    }
    let (from, to) = match range_ns {
        Some((a, b)) => (a.clamp(origin, end), b.clamp(origin, end)),
        None => (origin, end),
    };
    if from > to {
        return Err(Error::InvalidArg);
    }
    let starts = rec.starts();
    let before = starts.iter().copied().rfind(|&s| s <= from);
    let mut keep: Vec<u64> = starts
        .iter()
        .copied()
        .filter(|&s| Some(s) == before || (s > from && s <= to))
        .collect();
    if keep.is_empty() {
        keep.extend(starts.first());
    }
    let mut raw_records = Vec::new();
    let mut i = 0;
    while i < keep.len() {
        let record = rec.record(keep[i])?;
        let chunk = Chunk::parse(&record)?.0;
        if let Some((base, _)) = chunk.base() {
            if !keep.contains(&base) {
                keep.push(base);
            }
        }
        let widths = chunk.widths()?;
        let packed = match level {
            Some(lvl) => pack(&chunk.record()?, lvl)?,
            None if LeadIn::parse(&record)?.is_compressed() => record,
            None => pack(&record, LINES_LEVEL)?,
        };
        raw_records.push((keep[i], widths, packed));
        i += 1;
    }
    raw_records.sort_by_key(|r| r.0);

    let mut initial = None;
    let mut changes = Vec::new();
    let mut first_chunk_cols = None;
    for (_, ws, _) in &raw_records {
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
    let start_cols = initial.or_else(|| cols.filter(|&c| c > 0)).or(first_chunk_cols);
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
    let records = raw_records.into_iter().map(|(s, _, p)| (s, p)).collect();
    Ok(ExtractedSegment { origin, from, to, clipped: to < end, records, widths })
}

impl Recording {
    /// Writes the recording's screens as HTML.
    pub fn export_html(&mut self, what: &Export, out: &mut dyn Write) -> Result<()> {
        self.export_page(what, &HtmlOptions::default(), None::<&mut Reader<MemStorage>>, out)
    }

    /// Writes the recording as HTML with the lines of `archive`.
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

    fn export_page<S: Storage>(&mut self, what: &Export, opts: &HtmlOptions, archive: Option<&mut Reader<S>>, out: &mut dyn Write) -> Result<()> {
        self.export_chapter(what, opts, archive, (0, 1, ""), out)
    }

    /// Write chapters sequentially to one output with identical player options and theme.
    pub fn export_chapter<S: Storage>(&mut self, what: &Export, opts: &HtmlOptions,
        mut archive: Option<&mut Reader<S>>, chapter: (usize, usize, &str), out: &mut dyn Write) -> Result<()> {
        let (index,count,name) = chapter;
        if index >= count { return Err(Error::InvalidArg); }
        let tag = if count > 1 { format!(" data-th-seg=\"{index}\"") } else { String::new() };
        let io = |r: std::io::Result<()>| r.map_err(|_| Error::Io);
        let extra_end = archive.as_deref_mut().map(|a| a.committed_through_ns());
        let seg = extract_segment(self, what.range_ns, what.level, what.cols, extra_end)?;
        let seconds = |ns: u64| (ns - seg.origin) as f64 / 1e9;
        let theme = what.theme.pack_bytes();

        if index == 0 {
            write_page_open(out, what.page, what.title)?;
            write_markup(out, what.crt, opts)?;
        }

        io(write!(out, "<script type=\"application/json\" data-th-head{tag}>{{\"originMs\":{},\"from\":{},\"to\":{}", seg.origin / 1_000_000, seconds(seg.from), seconds(seg.to)))?;
        if index == 0 {
            io(out.write_all(b",\"theme\":\""))?;
            io(base64(out, &theme))?;
            io(out.write_all(b"\""))?;
        }
        if count > 1 || !name.is_empty() {
            io(write!(out, ",\"agent\":{},\"reporting\":{},\"name\":{}", opts.agent_harness, opts.mouse_reporting, json_string(name)))?;
        }
        if seg.clipped {
            io(out.write_all(b",\"clipped\":true"))?;
        }
        if !seg.widths.is_empty() {
            io(out.write_all(b",\"widths\":["))?;
            for (idx, &(t, w)) in seg.widths.iter().enumerate() {
                io(write!(out, "{}[{},{}]", if idx == 0 { "" } else { "," }, seconds(t), w))?;
            }
            io(out.write_all(b"]"))?;
        }
        if index == 0 {
            if what.crt && views(opts)? & VIEW_LCD != 0 { io(out.write_all(b",\"startLcd\":true"))?; }
            let c = opts.controls & HTML_CTRL_ALL;
            let speed = if opts.initial_speed.is_finite() { opts.initial_speed.clamp(-100.0, 100.0) } else { 1.0 };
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
            if let Some(ref prof) = opts.crt_profile {
                io(write!(out, ",\"crtProfile\":{}", json_string(prof)))?;
            }
            if let Some(ref params_json) = opts.crt_params_json {
                io(write!(out, ",\"crtParams\":{}", safe_json_script(params_json)))?;
            }
            if let Some(ref vis) = opts.control_visibility {
                io(write!(out, ",\"controlVisibility\":{}", json_string(vis)))?;
            }
            if let Some(ref aspect) = opts.aspect_ratio {
                io(write!(out, ",\"aspect\":{}", json_string(aspect)))?;
            }
            if !opts.embed_filter {
                io(out.write_all(b",\"filter\":false"))?;
            }
        }
        io(out.write_all(b"}</script>\n"))?;
        if let Some(pres_json) = opts.presentation_json.as_ref().filter(|_| index == 0) {
            io(writeln!(out, "<script type=\"application/json\" data-th-presentation>{}</script>", safe_json_script(pres_json)))?;
        }
        for (start, record) in &seg.records {
            io(write!(out, "<script type=\"application/octet-stream\"{tag} data-th-chunk=\"{}\">", start - seg.origin))?;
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
            let block = page_lines(a, seg.origin, seg.from, seg.to, self.window, &mut |done, total| report(done * READING_PERCENT / total.max(1)))?;
            let level = what.level.unwrap_or(LINES_LEVEL);
            let squeezed = compress_stepped(&block, level, &mut |done, total| {
                report(READING_PERCENT + (done as u64) * (100 - READING_PERCENT) / (total.max(1) as u64))
            })?;
            let (kind, bytes) = match squeezed {
                Some(z) => ("zstd", z),
                None => ("stored", block),
            };
            io(write!(out, "<script type=\"application/octet-stream\"{tag} data-th-lines=\"{kind}\">"))?;
            io(base64(out, &bytes))?;
            io(out.write_all(b"</script>\n"))?;
        }
        if index + 1 == count { write_scripts(out, opts)?; }
        Ok(())
    }
}
