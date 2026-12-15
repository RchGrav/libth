//! `th export`: exports Format 5/6 (`.th5` + optional `.thst`) recordings into
//! self-contained HTML players, standalone single-file executable binaries
//! (`THBIN006`), or plain-text snapshots.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use th::io::FileStorage;
use th::reader::Reader;
use th::rec::bundle::{export_standalone_binary, BundleOptions};
use th::rec::file::Recording;
use th::rec::html::{Export, HtmlOptions, Theme, HTML_CTRL_ALL};
use th::rec::native_player::{NativePlayer, PlayerConfig};
use th::rec::presentation::{AspectRatio, CrtProfile};

const USAGE: &str = "usage: th export <INPUT.th5> -o <OUTPUT> [options]

Exports a .th5 recording to self-contained HTML, a standalone executable binary, or text.
  -o, --output PATH       Output path (.html, binary path, or .txt)
  -f, --format FMT        html | binary | text (auto-detected from -o / --binary if omitted)
  --binary                Export as a standalone runnable binary (appending THBIN006 trailer)
  --runner EXE            Runner executable to bundle (default: this `th` executable)
  --thst FILE.thst        Optional logical archive to embed alongside .th5
  -t, --title TITLE       Title embedded in HTML or standalone binary
  --crt / --no-crt        Enable or disable CRT emulation on HTML open (default: on)
  --profile NAME          CRT preset: modern, classic, ibm-3278, ibm-3279, green, amber,
                          white, rgb-15khz, composite, rf, vga, svga
  --aspect MODE           Display aspect: 4:3 (default), 16:9 or fit-browser
  --chapter NAME          Name the current chapter (after the input or --clip)
  --clip PATH             Append another screen recording as a chapter (repeatable)
  --no-pointer            Omit the recorded pointer overlay
  --stream                Include the live stream client
  --views LIST            Include terminal,classic,studio,wide,lcd or all (comma-separated)
  --presentation FILE     Read HTML playback and camera cues from JSON
  --fragment              Write only the embeddable HTML section
  --filter / --no-filter  Include or omit the embedded interactive log filter (default: on)
  -s, --speed RATE        Initial playback speed (default: 1.0)
  --autoplay              Start HTML playback automatically
  -l, --loop              Loop playback continuously";

pub fn run(args: &[String]) -> Result<i32, String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut format: Option<String> = None;
    let mut runner: Option<PathBuf> = None;
    let mut thst: Option<PathBuf> = None;
    let mut title: Option<String> = None;
    let mut crt = true;
    let mut profile: Option<CrtProfile> = None;
    let mut aspect: Option<AspectRatio> = None;
    let mut views = 0;
    let mut clips = Vec::new();
    let mut names = vec![String::new()];
    let mut modules = 0;
    let mut presentation = None;
    let mut page = true;
    let mut embed_filter = true;
    let mut speed = 1.0f64;
    let mut autoplay = false;
    let mut loop_playback = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => { println!("{USAGE}"); return Ok(0); }
            "-o" | "--output" => { i += 1; output = Some(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            "-f" | "--format" => { i += 1; format = Some(args.get(i).ok_or(USAGE)?.to_ascii_lowercase()); }
            "--binary" => format = Some("binary".into()),
            "--runner" => { i += 1; runner = Some(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            "--thst" => { i += 1; thst = Some(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            "-t" | "--title" => { i += 1; title = Some(args.get(i).ok_or(USAGE)?.clone()); }
            "--crt" => crt = true,
            "--no-crt" => crt = false,
            "--profile" | "--crt-profile" => {
                i += 1;
                let name = args.get(i).ok_or(USAGE)?;
                profile = Some(CrtProfile::parse(name).ok_or_else(|| format!("unknown CRT profile '{name}'"))?);
            }
            "--aspect" => {
                i += 1;
                let m = args.get(i).ok_or(USAGE)?;
                aspect = Some(AspectRatio::parse(m).ok_or_else(|| format!("unknown aspect ratio '{m}'"))?);
            }
            "--chapter" => { i += 1; *names.last_mut().unwrap() = args.get(i).ok_or(USAGE)?.clone(); }
            "--clip" => { names.push(String::new()); i += 1; clips.push(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            "--stream" => modules |= th::rec::html::HTML_STREAM,
            "--no-pointer" => modules |= th::rec::html::HTML_NO_POINTER,
            "--views" => {
                i += 1;
                views = th::rec::html::parse_views(args.get(i).ok_or(USAGE)?).ok_or("invalid --views")?;
            }
            "--fragment" => page = false,
            "--presentation" => {
                i += 1;
                presentation = Some(std::fs::read_to_string(args.get(i).ok_or(USAGE)?).map_err(|e| e.to_string())?);
            }
            "--filter" => embed_filter = true,
            "--no-filter" => embed_filter = false,
            "-s" | "--speed" => { i += 1; speed = args.get(i).ok_or(USAGE)?.parse().map_err(|_| "invalid --speed")?; }
            "--autoplay" => autoplay = true,
            "-l" | "--loop" => loop_playback = true,
            s if s.starts_with('-') => return Err(format!("unknown flag '{s}'\n\n{USAGE}")),
            s if input.is_none() => input = Some(PathBuf::from(s)),
            s if output.is_none() => output = Some(PathBuf::from(s)),
            _ => return Err(USAGE.into()),
        }
        i += 1;
    }

    let in_path = input.ok_or(USAGE)?;
    let out_path = output.ok_or("missing -o <OUTPUT>")?;
    let inferred_thst = thst.or_else(|| {
        let p = in_path.with_extension("thst");
        p.exists().then_some(p)
    });
    let fmt = format.unwrap_or_else(|| detect_format(&out_path));
    if fmt != "html" && (views != 0 || modules != 0 || !clips.is_empty() || !page || presentation.is_some()) {
        return Err("--views, --fragment and --presentation require HTML output".into());
    }
    if views != 0 {
        use th::rec::html::{VIEW_CLASSIC, VIEW_STUDIO, VIEW_WIDE};
        if (aspect == Some(AspectRatio::SixteenByNine) && views & VIEW_WIDE == 0)
            || (aspect == Some(AspectRatio::FourByThree) && views & (VIEW_CLASSIC | VIEW_STUDIO) == 0)
        {
            return Err("--views does not include the requested --aspect".into());
        }
    }
    let resolved_title = title.unwrap_or_else(|| {
        in_path.file_stem().and_then(|s| s.to_str()).unwrap_or("Format 6 Recording").to_string()
    });

    match fmt.as_str() {
        "html" => {
            let mut rec = Recording::open(&in_path).map_err(|e| format!("open {}: {e:?}", in_path.display()))?;
            let what = Export {
                title: &resolved_title,
                theme: &Theme::default(),
                range_ns: None,
                level: None,
                page,
                crt,
                cols: None,
                progress: None,
            };
            let opts = HtmlOptions {
                views,
                presentation_json: presentation,
                initial_speed: speed,
                initial_font: None,
                controls: HTML_CTRL_ALL | modules,
                autoplay,
                loop_playback,
                crt_profile: profile.map(|p| p.as_str().to_string()),
                aspect_ratio: aspect.map(|a| a.as_str().to_string()),
                embed_filter,
                ..HtmlOptions::default()
            };
            let count = clips.len() + 1;
            for path in clips.iter().chain([&in_path]).chain(inferred_thst.iter()) {
                if path == &out_path || out_path.canonicalize().is_ok_and(|dest| path.canonicalize().ok() == Some(dest)) {
                    return Err("output is also an input".into());
                }
            }
            let mut writer = BufWriter::new(File::create(&out_path).map_err(|e| format!("create {}: {e}", out_path.display()))?);
            if let Some(ref tp) = inferred_thst {
                let tf = File::open(tp).map_err(|e| format!("open {}: {e}", tp.display()))?;
                let mut reader = Reader::open(FileStorage::new(tf)).map_err(|e| format!("thst: {e:?}"))?;
                rec.export_chapter(&what, &opts, Some(&mut reader), (0, count, &names[0]), &mut writer)
                    .map_err(|e| format!("export html: {e:?}"))?;
            } else {
                rec.export_chapter::<FileStorage>(&what, &opts, None, (0, count, &names[0]), &mut writer)
                    .map_err(|e| format!("export html: {e:?}"))?;
            }
            for (i, path) in clips.iter().enumerate() {
                let mut clip = Recording::open(path).map_err(|e| format!("open {}: {e:?}", path.display()))?;
                let mut archive = match File::open(path.with_extension("thst")) {
                    Ok(f) => Some(Reader::open(FileStorage::new(f)).map_err(|e| format!("thst: {e:?}"))?),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e.to_string()),
                };
                clip.export_chapter(&what, &opts, archive.as_mut(), (i+1, count, &names[i+1]), &mut writer)
                    .map_err(|e| format!("export chapter: {e:?}"))?;
            }
            writer.flush().map_err(|e| e.to_string())?;
        }
        "binary" | "bin" | "exe" => {
            let runner_exe = match runner {
                Some(p) => p,
                None => std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?,
            };
            let th5_bytes = std::fs::read(&in_path).map_err(|e| format!("read {}: {e}", in_path.display()))?;
            let thst_bytes = inferred_thst
                .as_ref()
                .and_then(|p| std::fs::read(p).ok());
            let bopts = BundleOptions {
                title: resolved_title,
                initial_speed: speed,
                loop_playback,
                filter_enabled: embed_filter,
            };
            export_standalone_binary(&runner_exe, &th5_bytes, thst_bytes.as_deref(), &bopts, &out_path)
                .map_err(|e| format!("export binary: {e:?}"))?;
        }
        "text" | "txt" => {
            let cfg = PlayerConfig { autoplay: false, show_hud: false, filter_enabled: false, ..PlayerConfig::default() };
            let mut player = NativePlayer::open_files(&in_path, None, cfg)
                .map_err(|e| format!("open {}: {e:?}", in_path.display()))?;
            player.seek_ns(player.end_ns()).map_err(|e| format!("{e:?}"))?;
            let mut f = BufWriter::new(File::create(&out_path).map_err(|e| e.to_string())?);
            for line in player.plain_lines() {
                writeln!(f, "{line}").map_err(|e| e.to_string())?;
            }
            f.flush().map_err(|e| e.to_string())?;
        }
        other => return Err(format!("unsupported export format '{other}' (use html, binary, or text)")),
    }
    Ok(0)
}

fn detect_format(path: &Path) -> String {
    match path.extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "html".into(),
        Some("txt" | "log") => "text".into(),
        _ => "binary".into(),
    }
}
