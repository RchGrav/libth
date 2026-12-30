//! HTML player bundle, options, and markup shared by Pinot exports and live views.

use std::io::Write;

use crate::{Error, Result};

const MARKUP: &str = include_str!("../web/player.html");
pub mod player;
pub use player::{
    parse_views, write_scripts, ALL as VIEWS_ALL, CLASSIC as VIEW_CLASSIC,
    LCD as VIEW_LCD, STUDIO as VIEW_STUDIO, TERMINAL as VIEW_TERMINAL, WIDE as VIEW_WIDE,
};
pub(crate) use player::write_live_scripts;
use player::views;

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

#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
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

#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) fn write_options(out: &mut dyn Write, crt: bool, opts: &HtmlOptions) -> Result<()> {
    let io = |r: std::io::Result<()>| r.map_err(|_| Error::Io);
    if crt && views(opts)? & VIEW_LCD != 0 { io(out.write_all(b",\"startLcd\":true"))?; }
    let c = opts.controls & HTML_CTRL_ALL;
    let speed = opts.initial_speed;
    let speed = if speed.is_finite() && speed != 0.0 && (-100.0..=100.0).contains(&speed) {
        speed
    } else {
        1.0
    };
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
    Ok(())
}
