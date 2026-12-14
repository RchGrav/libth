//! Generates a self-contained orchestrated HTML presentation inspired by the
//! backmux.com opening sequence (CRT warm-up -> green phosphor -> amber glitch ->
//! color VGA weather -> rewind with visible controls -> flatten to modern terminal -> handoff).
//!
//! Run with:
//!   cargo run --manifest-path crates/libth/Cargo.toml --example backmux_opening_demo -- /tmp/backmux_opening.html

use std::fs::File;
use std::io::BufWriter;

use th::rec::file::Recording;
use th::rec::html::{HtmlOptions, Theme};
use th::rec::presentation::{
    export_presentation_html, ControlVisibility, CrtProfile, PresentationAction, PresentationCue,
    PresentationSpec, SegmentInput, SegmentSpec, SegmentTransition,
};
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::BEAT_NS;

fn write_char(fr: &mut FileRecorder, t: u64, (row, col): (u16, u16), ch: char, fg: u32, bg: u32, bold: bool) {
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    let c = CellIn {
        text: s.as_bytes(),
        fg,
        bg,
        attr: (1 << 12) | if bold { 1 } else { 0 },
        ..Default::default()
    };
    fr.recorder().write(t, row, col, &[c]).unwrap();
}

fn write_line(fr: &mut FileRecorder, t: u64, (row, col): (u16, u16), text: &str, fg: u32, bg: u32, bold: bool) {
    for (i, ch) in text.chars().enumerate() {
        write_char(fr, t, (row, col + i as u16), ch, fg, bg, bold);
    }
}

fn build_intro(path: &std::path::Path) -> Recording {
    let origin = 1_000_000_000u64;
    let mut rec = FileRecorder::create(path, 24, 80, origin, 6).unwrap();
    rec.recorder().cursor_flags(origin, 3).unwrap(); // shown + blinking block
    rec.recorder().cursor(origin, 2, 2).unwrap();

    let banner = [
        " ____    _    ____ _  ____  __ _   ___  __",
        "| __ )  / \\  / ___| |/ /  \\/  | | | \\ \\/ /",
        "|  _ \\ / _ \\| |   | ' /| |\\/| | | | |\\  / ",
        "| |_) / ___ \\ |___| . \\| |  | | |_| |/  \\ ",
        "|____/_/   \\_\\____|_|\\_\\_|  |_|\\___//_/\\_\\",
    ];
    let mut beat = 48u64; // ~3.0s
    for (i, line) in banner.iter().enumerate() {
        for (c, ch) in line.chars().enumerate() {
            if c % 3 == 0 {
                beat += 1;
            }
            let t = origin + beat * BEAT_NS;
            write_char(&mut rec, t, (4 + i as u16, 18 + c as u16), ch, 1 + 10, 0, true);
            rec.recorder().cursor(t, 4 + i as u16, 19 + c as u16).unwrap();
        }
    }
    beat = 192; // 12.0s: split panes & agents
    let t = origin + beat * BEAT_NS;
    for r in 11..22u16 {
        write_char(&mut rec, t, (r, 40), '│', 1 + 8, 0, false);
    }
    write_line(&mut rec, origin + 200 * BEAT_NS, (12, 3), "[pane 1] research: scanning...", 1 + 11, 0, true);
    write_line(&mut rec, origin + 220 * BEAT_NS, (12, 43), "[pane 2] builder: compiling...", 1 + 14, 0, true);
    write_line(&mut rec, origin + 250 * BEAT_NS, (14, 3), "  48,474 rows verified (0 diffs)", 1 + 10, 0, false);
    write_line(&mut rec, origin + 275 * BEAT_NS, (14, 43), "  zstd chunk: 1.42 MB -> 94 KB", 1 + 10, 0, false);
    rec.finish(origin + 320 * BEAT_NS).unwrap(); // 20.0s
    Recording::open(path).unwrap()
}

fn build_weather_and_outro(path: &std::path::Path) -> Recording {
    let origin = 1_000_000_000u64;
    let mut rec = FileRecorder::create(path, 24, 80, origin, 6).unwrap();
    let storm = [
        "          .--.         .--.            .--.     ",
        "       .-(    ).    .-(    ).       .-(    ).   ",
        "      (___.__)__)  (___.__)__)     (___.__)__)  ",
        "        /  /  /      /  /  /         /  /  /    ",
    ];
    for frame in 0..160u64 {
        let t = origin + frame * BEAT_NS;
        let flash = frame % 29 == 14 || frame % 29 == 15;
        let cloud_fg = if flash { 257 + 0xffffff } else { 257 + 0x7aa2f7 };
        for (i, line) in storm.iter().enumerate() {
            write_line(&mut rec, t, (3 + i as u16, 12 + (frame % 8) as u16), line, cloud_fg, 0, flash);
        }
        if flash {
            write_line(&mut rec, t, (7, 36), "  //  ", 257 + 0xfff3a0, 0, true);
            write_line(&mut rec, t, (8, 35), " //   ", 257 + 0xfff3a0, 0, true);
        } else {
            write_line(&mut rec, t, (7, 36), "      ", 0, 0, false);
            write_line(&mut rec, t, (8, 35), "      ", 0, 0, false);
        }
    }
    let msg = "Your terminal remembers everything.";
    for (i, ch) in msg.chars().enumerate() {
        let t = origin + (165 + i as u64 * 2) * BEAT_NS;
        write_char(&mut rec, t, (16, 22 + i as u16), ch, 257 + 0xe5e9f0, 0, true);
        rec.recorder().cursor(t, 16, 23 + i as u16).unwrap();
    }
    rec.finish(origin + 320 * BEAT_NS).unwrap(); // 20.0s
    Recording::open(path).unwrap()
}

fn main() {
    let out_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/backmux_opening.html".to_string());
    let dir = std::env::temp_dir();
    let p1 = dir.join(format!("backmux_demo_intro_{}.th5", std::process::id()));
    let p2 = dir.join(format!("backmux_demo_weather_{}.th5", std::process::id()));
    let _ = std::fs::remove_file(&p1);
    let _ = std::fs::remove_file(&p2);
    let mut rec1 = build_intro(&p1);
    let mut rec2 = build_weather_and_outro(&p2);
    let theme = Theme::default();

    let spec = PresentationSpec {
        control_visibility: ControlVisibility::OnComplete,
        autoplay: true,
        loop_presentation: false,
        segments: Vec::new(),
        actions: vec![
            PresentationCue::new(
                0.0,
                PresentationAction::CrtPowerOn {
                    profile: Some(CrtProfile::Green),
                    duration_sec: 2.5,
                },
            ),
            PresentationCue::new(2.6, PresentationAction::StaticBurst { duration_sec: 0.4 }),
            PresentationCue::new(9.0, PresentationAction::Glitch { duration_sec: 0.45 }),
            PresentationCue::new(
                9.1,
                PresentationAction::CrtProfile {
                    profile: CrtProfile::Amber,
                    duration_sec: 0.7,
                    params_json: None,
                },
            ),
            PresentationCue::new(
                20.0,
                PresentationAction::CrtProfile {
                    profile: CrtProfile::Vga,
                    duration_sec: 1.5,
                    params_json: None,
                },
            ),
            PresentationCue::new(30.0, PresentationAction::Controls(true)),
            PresentationCue::new(30.0, PresentationAction::Jog(-3.0)),
            PresentationCue::new(32.5, PresentationAction::Jog(1.0)),
            PresentationCue::new(32.6, PresentationAction::Seek(10.0)),
            PresentationCue::new(
                35.0,
                PresentationAction::CrtProfile {
                    profile: CrtProfile::Modern,
                    duration_sec: 2.5,
                    params_json: None,
                },
            ),
            PresentationCue::new(40.0, PresentationAction::Handoff),
        ],
    };

    let mut inputs = [
        SegmentInput {
            recording: &mut rec1,
            theme: &theme,
            range_ns: None,
            level: Some(6),
            cols: Some(80),
            spec: SegmentSpec {
                id: "intro".to_string(),
                speed: 1.0,
                crt_profile: Some(CrtProfile::Green),
                ..SegmentSpec::default()
            },
        },
        SegmentInput {
            recording: &mut rec2,
            theme: &theme,
            range_ns: None,
            level: Some(6),
            cols: Some(80),
            spec: SegmentSpec {
                id: "weather-and-outro".to_string(),
                speed: 1.0,
                crt_profile: Some(CrtProfile::Vga),
                transition: Some(SegmentTransition {
                    kind: "sync-glitch".to_string(),
                    duration_sec: 0.35,
                }),
                ..SegmentSpec::default()
            },
        },
    ];

    let mut file = BufWriter::new(File::create(&out_path).unwrap());
    export_presentation_html(
        "Backmux — Your terminal remembers everything",
        true,
        &HtmlOptions::default(),
        &spec,
        &mut inputs,
        &mut file,
    )
    .unwrap();
    println!("Wrote orchestrated HTML presentation to {out_path}");
}
