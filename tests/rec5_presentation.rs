//! Integration tests for HTML presentation controls, 12 CRT display profiles,
//! orchestrated playback, and multi-recording composition.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use th::rec::file::Recording;
use th::rec::html::{Export, HtmlOptions, Theme, HTML_CTRL_ALL};
use th::rec::presentation::{
    export_presentation_html, ControlVisibility, CrtProfile, PresentationAction, PresentationCue,
    PresentationSpec, SegmentInput, SegmentSpec, SegmentTransition,
};
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::BEAT_NS;

fn temp_file(name: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("th_pres_test_{}_{}_{}", std::process::id(), n, name));
    let _ = std::fs::remove_file(&p);
    p
}

fn make_recording(path: &std::path::Path, text: &str, beats: u64) -> Recording {
    let origin = 10_000_000_000u64;
    let mut fr = FileRecorder::create(path, 10, 40, origin, 3).unwrap();
    let bytes: Vec<[u8; 4]> = text
        .chars()
        .map(|ch| {
            let mut b = [0u8; 4];
            ch.encode_utf8(&mut b);
            b
        })
        .collect();
    let lens: Vec<usize> = text.chars().map(|ch| ch.len_utf8()).collect();
    for b in 0..beats {
        let cells: Vec<CellIn<'_>> = bytes
            .iter()
            .zip(lens.iter())
            .map(|(buf, &len)| CellIn {
                text: &buf[..len],
                attr: 1 << 12,
                ..Default::default()
            })
            .collect();
        fr.recorder().write(origin + b * BEAT_NS, (b % 10) as u16, 0, &cells).unwrap();
    }
    fr.finish(origin + beats * BEAT_NS).unwrap();
    Recording::open(path).unwrap()
}

#[test]
fn html_player_controls_and_crt_options() {
    let path = temp_file("single.th5");
    let mut rec = make_recording(&path, "BACKMUX", 16);

    let opts = HtmlOptions {
        initial_speed: 2.0,
        initial_font: Some(0),
        controls: HTML_CTRL_ALL,
        autoplay: true,
        loop_playback: true,
        crt_profile: Some(CrtProfile::Green.as_str().to_string()),
        crt_params_json: Some("{\"persistence\":0.42,\"bloom\":0.5}".to_string()),
        control_visibility: Some(ControlVisibility::Button.as_str().to_string()),
        ..HtmlOptions::default()
    };
    let export = Export {
        title: "CRT Presentation",
        theme: &Theme::default(),
        range_ns: None,
        level: Some(3),
        page: true,
        crt: true,
        cols: Some(40),
        progress: None,
    };
    let mut html = Vec::new();
    rec.export_html_with_options(&export, &opts, &mut html).unwrap();
    let html = String::from_utf8(html).unwrap();

    // Speed dropdown options: 0.25x..16x
    for speed in ["0.25", "0.5", "1", "2", "4", "8", "16"] {
        assert!(html.contains(&format!("value=\"{speed}\"")), "missing speed option {speed}");
    }
    // Compact centered jog + Show Controls + CRT profile/tuning UI
    assert!(html.contains("width: min(100%, 240px)"));
    assert!(html.contains("data-show-controls"));
    assert!(html.contains("data-crt-profile"));
    assert!(html.contains("data-crt-panel"));
    // Embedded metadata
    assert!(html.contains("\"crtProfile\":\"green\""));
    assert!(html.contains("\"persistence\":0.42"));
    assert!(html.contains("\"controlVisibility\":\"button\""));
    assert!(html.contains("\"autoplay\":true"));
    assert!(html.contains("\"loop\":true"));
    // Embedded JS modules
    assert!(html.contains("thCrtProfiles"));
    assert!(html.contains("thOrchestrator"));
}

#[test]
fn multi_recording_presentation_composition_exports_self_contained_html() {
    let p1 = temp_file("seg1.th5");
    let p2 = temp_file("seg2.th5");
    let mut rec1 = make_recording(&p1, "SEGMENT ONE", 24);
    let mut rec2 = make_recording(&p2, "SEGMENT TWO", 24);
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
                    duration_sec: 2.0,
                },
            ),
            PresentationCue::new(
                2.5,
                PresentationAction::CrtProfile {
                    profile: CrtProfile::Amber,
                    duration_sec: 0.8,
                    params_json: None,
                },
            ),
            PresentationCue::new(4.0, PresentationAction::Controls(true)),
            PresentationCue::new(4.0, PresentationAction::Jog(-4.0)),
            PresentationCue::new(
                6.0,
                PresentationAction::CrtProfile {
                    profile: CrtProfile::Modern,
                    duration_sec: 1.5,
                    params_json: None,
                },
            ),
            PresentationCue::new(8.0, PresentationAction::Handoff),
        ],
    };

    let mut inputs = [
        SegmentInput {
            recording: &mut rec1,
            theme: &theme,
            range_ns: None,
            level: Some(3),
            cols: Some(40),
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
            level: Some(3),
            cols: Some(40),
            spec: SegmentSpec {
                id: "weather".to_string(),
                speed: 2.0,
                crt_profile: Some(CrtProfile::Vga),
                transition: Some(SegmentTransition {
                    kind: "sync-glitch".to_string(),
                    duration_sec: 0.4,
                }),
                ..SegmentSpec::default()
            },
        },
    ];

    let mut html = Vec::new();
    export_presentation_html("Backmux Opening", true, &HtmlOptions::default(), &spec, &mut inputs, &mut html).unwrap();
    let html = String::from_utf8(html).unwrap();

    assert!(html.contains("data-th-presentation"));
    assert!(html.contains("data-th-seg=\"0\""));
    assert!(html.contains("data-th-seg=\"1\""));
    assert!(html.contains("\"controlVisibility\":\"on-complete\""));
    assert!(html.contains("\"action\":\"crt-power-on\""));
    assert!(html.contains("\"action\":\"handoff\""));
    assert!(html.contains("\"type\":\"sync-glitch\""));
    assert!(html.contains("<nav aria-label=\"Recording controls\" hidden>"));
}

#[test]
fn web_crt_profiles_and_orchestrator_unit_tests_pass() {
    let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    for script in ["check_jog.js", "check_crt_profiles.js", "check_orchestrator.js"] {
        let out = Command::new("node")
            .arg(web.join(script))
            .output()
            .expect("node must be available to run web unit checks");
        assert!(
            out.status.success(),
            "{script} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}
