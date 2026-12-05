//! A recording as one HTML file that plays in a browser, with no server
//! and no other file.
//!
//! The page holds the player (`web/`), and each chunk as its own block of
//! base64. The player reads a block when its chunk is played, so a long
//! recording opens as fast as a short one.

use std::io::Write;

use super::chunk::{pack, Chunk};
use super::file::Recording;
use super::CHUNK_BEATS;
use crate::{Error, Result, BEAT_NS};

const MARKUP: &str = include_str!("../../web/player.html");
const INFLATE: &str = include_str!("../../web/fzstd.js");
const READER: &str = include_str!("../../web/reader.js");
const PLAYER: &str = include_str!("../../web/player.js");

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
    /// Compress each chunk again at this Zstandard level; None keeps the
    /// chunks as the file has them.
    pub level: Option<i32>,
    /// False: only the `<section>` that plays, to put in a page of your own.
    pub page: bool,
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
    /// Writes the recording as HTML.
    pub fn export_html(&mut self, what: &Export, out: &mut dyn Write) -> Result<()> {
        let io = |r: std::io::Result<()>| r.map_err(|_| Error::Io);
        let (origin, end) = (self.origin_ns(), self.end_ns()?);
        let (from, to) = match what.range_ns {
            Some((a, b)) => (a.clamp(origin, end), b.clamp(origin, end)),
            None => (origin, end),
        };
        if from > to {
            return Err(Error::InvalidArg);
        }
        // The chunks the range touches, the chunk that holds the screen as
        // the range begins, and the chunks those lean on.
        let chunk_ns = CHUNK_BEATS * BEAT_NS;
        let starts = self.starts();
        let before = starts.iter().copied().filter(|&s| s <= from).last();
        let mut keep: Vec<u64> = starts.iter().copied().filter(|&s| Some(s) == before || (s > from && s <= to)).collect();
        if keep.is_empty() {
            keep.extend(starts.first());
        }
        let mut records = Vec::new();
        let mut i = 0;
        while i < keep.len() {
            let record = self.record(keep[i])?;
            if let Some((base, _)) = Chunk::parse(&record)?.0.base() {
                if !keep.contains(&base) {
                    keep.push(base);
                }
            }
            records.push((keep[i], match what.level {
                Some(level) => pack(&Chunk::parse(&record)?.0.record()?, level)?,
                None => record,
            }));
            i += 1;
        }
        records.sort_by_key(|r| r.0);

        let seconds = |ns: u64| (ns - origin) as f64 / 1e9;
        let mut theme = Vec::with_capacity(6 + 768);
        theme.extend_from_slice(&what.theme.foreground);
        theme.extend_from_slice(&what.theme.background);
        theme.extend(what.theme.palette.iter().flatten());
        if what.page {
            io(write!(out, "<!doctype html>\n<html lang=\"en\">\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<body data-th-standalone>\n", escape(what.title)))?;
        }
        io(out.write_all(MARKUP.as_bytes()))?;
        io(write!(out, "<script type=\"application/json\" data-th-head>{{\"from\":{},\"to\":{},\"theme\":\"", seconds(from), seconds(to)))?;
        io(base64(out, &theme))?;
        io(out.write_all(b"\"}</script>\n"))?;
        for (start, record) in &records {
            io(write!(out, "<script type=\"application/octet-stream\" data-th-chunk=\"{}\">", (start - origin) / chunk_ns))?;
            io(base64(out, record))?;
            io(out.write_all(b"</script>\n"))?;
        }
        io(write!(out, "<script>\n{INFLATE}\n{READER}\n{PLAYER}</script>\n</section>\n"))
    }
}
