//! Programmatic presentation authoring and multi-recording HTML composition.
//!
//! Composes one or more recordings (or clips) with independent start/end bounds,
//! playback speed, CRT display profiles, transition effects, control visibility,
//! and presentation-clock actions into a single self-contained HTML file.

use std::io::Write;

use super::file::Recording;
use super::html::{
    base64, extract_segment, json_string, safe_json_script, write_markup, write_page_open,
    HtmlOptions, Theme,
};
use crate::{Error, Result};

/// How playback controls are shown during and after an orchestrated presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlVisibility {
    Always,
    Button,
    OnComplete,
    Hidden,
}

impl ControlVisibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Button => "button",
            Self::OnComplete => "on-complete",
            Self::Hidden => "hidden",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "always" => Some(Self::Always),
            "button" => Some(Self::Button),
            "on-complete" | "on_complete" => Some(Self::OnComplete),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }
}

/// Display aspect ratio modes for the HTML player and CRT generator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AspectRatio {
    #[default]
    FourByThree,
    SixteenByNine,
    FitBrowser,
}

impl AspectRatio {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SixteenByNine => "16:9",
            Self::FourByThree => "4:3",
            Self::FitBrowser => "fit-browser",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "16:9" | "16x9" => Some(Self::SixteenByNine),
            "4:3" | "4x3" | "auto" => Some(Self::FourByThree),
            "fit-browser" | "browser" | "fill" => Some(Self::FitBrowser),
            _ => None,
        }
    }
}

/// Twelve era-specific CRT, mainframe, and digital display presets (`web/crt_profiles.js`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrtProfile {
    Modern,
    Classic,
    Ibm3278,
    Ibm3279,
    Green,
    Amber,
    White,
    Rgb15Khz,
    Composite,
    Rf,
    Vga,
    Svga,
}

impl CrtProfile {
    pub const ALL: [Self; 12] = [
        Self::Modern,
        Self::Classic,
        Self::Ibm3278,
        Self::Ibm3279,
        Self::Green,
        Self::Amber,
        Self::White,
        Self::Rgb15Khz,
        Self::Composite,
        Self::Rf,
        Self::Vga,
        Self::Svga,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Modern => "modern",
            Self::Classic => "classic",
            Self::Ibm3278 => "ibm-3278",
            Self::Ibm3279 => "ibm-3279",
            Self::Green => "green",
            Self::Amber => "amber",
            Self::White => "white",
            Self::Rgb15Khz => "rgb-15khz",
            Self::Composite => "composite",
            Self::Rf => "rf",
            Self::Vga => "vga",
            Self::Svga => "svga",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let key = s.trim().to_ascii_lowercase();
        if let Some(p) = Self::ALL.into_iter().find(|p| p.as_str() == key) {
            return Some(p);
        }
        match key.as_str() {
            "15khz" | "rgb" | "broadcast" | "cga" => Some(Self::Rgb15Khz),
            "rf-modulator" => Some(Self::Rf),
            "ibm-mono" | "3278" | "long-persistence" => Some(Self::Ibm3278),
            "3279" => Some(Self::Ibm3279),
            "oscilloscope" => Some(Self::Green),
            "ega" => Some(Self::Vga),
            _ => None,
        }
    }
}

/// Optional visual effect when transitioning into a presentation segment.
#[derive(Clone, Debug)]
pub struct SegmentTransition {
    /// `"cut"`, `"static"`, `"sync-glitch"`, or `"power-cycle"`.
    pub kind: String,
    pub duration_sec: f64,
}

/// Action executed on the presentation clock (independent of recording playback time).
#[derive(Clone, Debug)]
pub enum PresentationAction {
    Play,
    Pause,
    Speed(f64),
    Jog(f64),
    Seek(f64),
    Controls(bool),
    ControlsMode(ControlVisibility),
    Aspect(AspectRatio),
    Scene { view: String, angle: f64, zoom: f64, duration_sec: f64 },
    Crt(bool),
    CrtProfile { profile: CrtProfile, duration_sec: f64, params_json: Option<String> },
    CrtParams { params_json: String, duration_sec: f64 },
    CrtPowerOn { profile: Option<CrtProfile>, duration_sec: f64 },
    CrtPowerOff { duration_sec: f64 },
    Glitch { duration_sec: f64 },
    StaticBurst { duration_sec: f64 },
    Segment(usize),
    SearchOpen(Option<(u16,u16)>),
    SearchType(String),
    SearchKey(String),
    SearchSelect(u64),
    SearchClose,
    Handoff,
}

/// One scheduled cue on the presentation timeline.
#[derive(Clone, Debug)]
pub struct PresentationCue {
    pub at_sec: f64,
    pub action: PresentationAction,
}

impl PresentationCue {
    pub fn new(at_sec: f64, action: PresentationAction) -> Self {
        Self { at_sec, action }
    }

    fn to_json(&self) -> String {
        let mut s = format!("{{\"at\":{}", self.at_sec);
        match &self.action {
            PresentationAction::Play => s.push_str(",\"action\":\"play\""),
            PresentationAction::Pause => s.push_str(",\"action\":\"pause\""),
            PresentationAction::Speed(r) => s.push_str(&format!(",\"action\":\"speed\",\"rate\":{r}")),
            PresentationAction::Jog(r) => s.push_str(&format!(",\"action\":\"jog\",\"rate\":{r}")),
            PresentationAction::Seek(t) => s.push_str(&format!(",\"action\":\"seek\",\"time\":{t}")),
            PresentationAction::Controls(v) => s.push_str(&format!(",\"action\":\"controls\",\"visible\":{v}")),
            PresentationAction::ControlsMode(m) => {
                s.push_str(&format!(",\"action\":\"controls\",\"mode\":{}", json_string(m.as_str())))
            }
            PresentationAction::Aspect(a) => {
                s.push_str(&format!(",\"action\":\"aspect\",\"mode\":{}", json_string(a.as_str())))
            }
            PresentationAction::Scene { view, angle, zoom, duration_sec } => {
                s.push_str(&format!(",\"action\":\"scene\",\"view\":{},\"angle\":{angle},\"zoom\":{zoom},\"duration\":{duration_sec}",
                    json_string(view)));
            }
            PresentationAction::Crt(e) => s.push_str(&format!(",\"action\":\"crt\",\"enabled\":{e}")),
            PresentationAction::CrtProfile { profile, duration_sec, params_json } => {
                s.push_str(&format!(
                    ",\"action\":\"crt-profile\",\"profile\":{},\"duration\":{duration_sec}",
                    json_string(profile.as_str())
                ));
                if let Some(p) = params_json {
                    s.push_str(&format!(",\"params\":{p}"));
                }
            }
            PresentationAction::CrtParams { params_json, duration_sec } => {
                s.push_str(&format!(",\"action\":\"crt-params\",\"duration\":{duration_sec},\"params\":{params_json}"));
            }
            PresentationAction::CrtPowerOn { profile, duration_sec } => {
                s.push_str(&format!(",\"action\":\"crt-power-on\",\"duration\":{duration_sec}"));
                if let Some(p) = profile {
                    s.push_str(&format!(",\"profile\":{}", json_string(p.as_str())));
                }
            }
            PresentationAction::CrtPowerOff { duration_sec } => {
                s.push_str(&format!(",\"action\":\"crt-power-off\",\"duration\":{duration_sec}"));
            }
            PresentationAction::Glitch { duration_sec } => {
                s.push_str(&format!(",\"action\":\"glitch\",\"duration\":{duration_sec}"));
            }
            PresentationAction::StaticBurst { duration_sec } => {
                s.push_str(&format!(",\"action\":\"static\",\"duration\":{duration_sec}"));
            }
            PresentationAction::Segment(idx) => {
                s.push_str(&format!(",\"action\":\"segment\",\"index\":{idx}"));
            }
            PresentationAction::SearchOpen(cell) => {
                s.push_str(",\"action\":\"search-open\"");
                if let Some((row,col)) = cell { s.push_str(&format!(",\"row\":{row},\"col\":{col}")); }
            }
            PresentationAction::SearchType(text) => s.push_str(&format!(",\"action\":\"search-type\",\"text\":{}",json_string(text))),
            PresentationAction::SearchKey(key) => s.push_str(&format!(",\"action\":\"search-key\",\"key\":{}",json_string(key))),
            PresentationAction::SearchSelect(line) => s.push_str(&format!(",\"action\":\"search-select\",\"line\":{line}")),
            PresentationAction::SearchClose => s.push_str(",\"action\":\"search-close\""),
            PresentationAction::Handoff => s.push_str(",\"action\":\"handoff\""),
        }
        s.push('}');
        s
    }
}

/// Configuration for one recording segment in a composed HTML presentation.
#[derive(Clone, Debug)]
pub struct SegmentSpec {
    pub id: String,
    pub start_sec: Option<f64>,
    pub end_sec: Option<f64>,
    pub speed: f64,
    pub loop_segment: bool,
    pub crt_profile: Option<CrtProfile>,
    pub crt_params_json: Option<String>,
    pub aspect: Option<AspectRatio>,
    pub control_visibility: Option<ControlVisibility>,
    pub transition: Option<SegmentTransition>,
    pub actions: Vec<PresentationCue>,
}

impl Default for SegmentSpec {
    fn default() -> Self {
        Self {
            id: String::new(),
            start_sec: None,
            end_sec: None,
            speed: 1.0,
            loop_segment: false,
            crt_profile: None,
            crt_params_json: None,
            aspect: None,
            control_visibility: None,
            transition: None,
            actions: Vec::new(),
        }
    }
}

impl SegmentSpec {
    fn to_json(&self) -> String {
        let mut s = format!("{{\"id\":{},\"speed\":{}", json_string(&self.id), self.speed);
        if let Some(v) = self.start_sec {
            s.push_str(&format!(",\"startSec\":{v}"));
        }
        if let Some(v) = self.end_sec {
            s.push_str(&format!(",\"endSec\":{v}"));
        }
        if self.loop_segment {
            s.push_str(",\"loop\":true");
        }
        if let Some(p) = self.crt_profile {
            s.push_str(&format!(",\"crtProfile\":{}", json_string(p.as_str())));
        }
        if let Some(ref pj) = self.crt_params_json {
            s.push_str(&format!(",\"crtParams\":{pj}"));
        }
        if let Some(a) = self.aspect {
            s.push_str(&format!(",\"aspect\":{}", json_string(a.as_str())));
        }
        if let Some(vis) = self.control_visibility {
            s.push_str(&format!(",\"controlVisibility\":{}", json_string(vis.as_str())));
        }
        if let Some(ref tr) = self.transition {
            s.push_str(&format!(
                ",\"transition\":{{\"type\":{},\"durationSec\":{}}}",
                json_string(&tr.kind),
                tr.duration_sec
            ));
        }
        if !self.actions.is_empty() {
            s.push_str(",\"actions\":[");
            for (i, c) in self.actions.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&c.to_json());
            }
            s.push(']');
        }
        s.push('}');
        s
    }
}

/// Complete presentation timeline and composition specification.
#[derive(Clone, Debug)]
pub struct PresentationSpec {
    pub control_visibility: ControlVisibility,
    pub autoplay: bool,
    pub loop_presentation: bool,
    pub segments: Vec<SegmentSpec>,
    pub actions: Vec<PresentationCue>,
}

impl Default for PresentationSpec {
    fn default() -> Self {
        Self {
            control_visibility: ControlVisibility::Always,
            autoplay: true,
            loop_presentation: false,
            segments: Vec::new(),
            actions: Vec::new(),
        }
    }
}

impl PresentationSpec {
    pub fn to_json(&self) -> String {
        let mut s = format!(
            "{{\"controlVisibility\":{},\"autoplay\":{},\"loop\":{}",
            json_string(self.control_visibility.as_str()),
            self.autoplay,
            self.loop_presentation,
        );
        if !self.segments.is_empty() {
            s.push_str(",\"segments\":[");
            for (i, seg) in self.segments.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&seg.to_json());
            }
            s.push(']');
        }
        if !self.actions.is_empty() {
            s.push_str(",\"actions\":[");
            for (i, cue) in self.actions.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&cue.to_json());
            }
            s.push(']');
        }
        s.push('}');
        s
    }
}

/// Input recording bound to a segment in `export_presentation_html`.
pub struct SegmentInput<'a> {
    pub recording: &'a mut Recording,
    pub theme: &'a Theme,
    pub range_ns: Option<(u64, u64)>,
    pub level: Option<i32>,
    pub cols: Option<u16>,
    pub spec: SegmentSpec,
}

/// Composes one or more recordings into a single self-contained orchestrated HTML presentation.
pub fn export_presentation_html(
    title: &str,
    page: bool,
    opts: &HtmlOptions,
    spec: &PresentationSpec,
    inputs: &mut [SegmentInput<'_>],
    out: &mut dyn Write,
) -> Result<()> {
    if inputs.is_empty() {
        return Err(Error::InvalidArg);
    }
    let io = |r: std::io::Result<()>| r.map_err(|_| Error::Io);
    let mut extracted = Vec::with_capacity(inputs.len());
    let mut merged_spec = spec.clone();
    merged_spec.segments.clear();
    for (idx, inp) in inputs.iter_mut().enumerate() {
        let seg = extract_segment(inp.recording, inp.range_ns, inp.level, inp.cols, None)?;
        extracted.push((seg, inp.theme.pack_bytes()));
        let mut s = inp.spec.clone();
        if s.id.is_empty() {
            s.id = format!("segment-{idx}");
        }
        merged_spec.segments.push(s);
    }

    let mut page_opts = opts.clone();
    if page_opts.views == 0 && merged_spec.segments.iter().any(|s| s.aspect == Some(AspectRatio::SixteenByNine)) {
        page_opts.views = super::html::VIEW_TERMINAL | super::html::VIEW_CLASSIC | super::html::VIEW_WIDE;
    }
    page_opts.control_visibility = Some(merged_spec.control_visibility.as_str().to_string());
    let first_crt = merged_spec
        .segments
        .first()
        .and_then(|s| s.crt_profile)
        .is_some_and(|p| p != CrtProfile::Modern);

    write_page_open(out, page, title)?;
    write_markup(out, first_crt, &page_opts)?;

    // Head metadata includes primary segment bounds plus per-segment metadata array.
    let (seg0, theme0) = &extracted[0];
    let sec0 = |ns: u64| (ns - seg0.origin) as f64 / 1e9;
    io(write!(
        out,
        "<script type=\"application/json\" data-th-head>{{\"from\":{},\"to\":{},\"theme\":\"",
        sec0(seg0.from),
        sec0(seg0.to),
    ))?;
    io(base64(out, theme0))?;
    io(out.write_all(b"\",\"segments\":["))?;
    for (idx, (seg, th)) in extracted.iter().enumerate() {
        let s = |ns: u64| (ns - seg.origin) as f64 / 1e9;
        io(write!(out, "{}{{\"originMs\":{},\"from\":{},\"to\":{},\"theme\":\"", if idx == 0 { "" } else { "," }, seg.origin / 1_000_000, s(seg.from), s(seg.to)))?;
        io(base64(out, th))?;
        io(out.write_all(b"\""))?;
        if seg.clipped {
            io(out.write_all(b",\"clipped\":true"))?;
        }
        if !seg.widths.is_empty() {
            io(out.write_all(b",\"widths\":["))?;
            for (wi, &(t, w)) in seg.widths.iter().enumerate() {
                io(write!(out, "{}[{},{}]", if wi == 0 { "" } else { "," }, s(t), w))?;
            }
            io(out.write_all(b"]"))?;
        }
        io(out.write_all(b"}"))?;
    }
    io(writeln!(
        out,
        "],\"controlVisibility\":{}}}</script>",
        json_string(merged_spec.control_visibility.as_str()),
    ))?;
    io(writeln!(
        out,
        "<script type=\"application/json\" data-th-presentation>{}</script>",
        safe_json_script(&merged_spec.to_json()),
    ))?;

    for (idx, (seg, _)) in extracted.iter().enumerate() {
        for (start, record) in &seg.records {
            io(write!(
                out,
                "<script type=\"application/octet-stream\" data-th-seg=\"{idx}\" data-th-chunk=\"{}\">",
                start - seg.origin,
            ))?;
            io(base64(out, record))?;
            io(out.write_all(b"</script>\n"))?;
        }
    }
    super::player::write_scripts(out, &page_opts)
}
