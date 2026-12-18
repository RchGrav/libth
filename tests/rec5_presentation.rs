//! Integration tests for HTML presentation controls, 12 era-specific CRT/mainframe profiles,
//! aspect-ratio modes, optional embedded log filter, JS orchestration, and web live streaming.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use th::rec::file::Recording;
use th::rec::html::{Export, HtmlOptions, Theme, HTML_CTRL_ALL};
use th::rec::presentation::{
    export_presentation_html, AspectRatio, ControlVisibility, CrtProfile, PresentationAction,
    PresentationCue, PresentationSpec, SegmentInput, SegmentSpec, SegmentTransition,
};
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::rec::stream::{
    decode_packet, encode_packet, ClientHello, InputEvent, KeyCode, KeyModifiers, MouseButton,
    MouseKind, StreamHost, StreamPacket, CAP_INPUT_KEYS, CAP_INPUT_MOUSE, STREAM_MAGIC,
};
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
fn crt_profiles_and_aspect_ratios_parse_canonical_and_aliases() {
    for p in CrtProfile::ALL {
        assert_eq!(CrtProfile::parse(p.as_str()), Some(p));
    }
    assert_eq!(CrtProfile::parse("ibm-mono"), Some(CrtProfile::Ibm3278));
    assert_eq!(CrtProfile::parse("15khz"), Some(CrtProfile::Rgb15Khz));
    assert_eq!(CrtProfile::parse("rf-modulator"), Some(CrtProfile::Rf));
    assert_eq!(AspectRatio::parse("16x9"), Some(AspectRatio::SixteenByNine));
    assert_eq!(AspectRatio::parse("4x3"), Some(AspectRatio::FourByThree));
    assert_eq!(AspectRatio::parse("4:3"), Some(AspectRatio::FourByThree));
    assert_eq!(AspectRatio::parse("auto"), Some(AspectRatio::FourByThree));
    assert_eq!(AspectRatio::parse("fit browser"), Some(AspectRatio::FitBrowser));
}

// Decode the shipped frames with the same decoder the browser uses.
fn player_source(html: &str) -> String {
    let path = temp_file("player.html");
    std::fs::write(&path, html).unwrap();
    let js = r#"const html=require('fs').readFileSync(process.argv[1],'utf8');
        const bytes=Buffer.from(/const packed='([^']+)'/.exec(html)[1], 'base64');
        process.stdout.write(require('./web/fzstd.js').decompress(bytes));"#;
    let out = Command::new("node").args(["-e", js]).arg(&path).output().unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn html_player_controls_crt_aspect_and_optional_log_filter() {
    let path = temp_file("single.th5");
    let mut rec = make_recording(&path, "BACKMUX", 16);

    let opts = HtmlOptions {
        initial_speed: 2.0,
        initial_font: Some(0),
        controls: HTML_CTRL_ALL,
        autoplay: true,
        loop_playback: true,
        crt_profile: Some(CrtProfile::Ibm3278.as_str().to_string()),
        crt_params_json: Some("{\"persistence\":0.10,\"bezel\":0.6}".to_string()),
        control_visibility: Some(ControlVisibility::Button.as_str().to_string()),
        aspect_ratio: Some(AspectRatio::FourByThree.as_str().to_string()),
        embed_filter: true,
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
    let mut html_with_filter = Vec::new();
    rec.export_html_with_options(&export, &opts, &mut html_with_filter).unwrap();
    let html = String::from_utf8(html_with_filter).unwrap();

    for speed in ["0.25", "0.5", "1", "2", "4", "8", "16"] {
        assert!(html.contains(&format!("value=\"{speed}\"")), "missing speed option {speed}");
    }
    for aspect in ["4:3", "16:9", "fit-browser"] {
        assert!(html.contains(&format!("value=\"{aspect}\"")), "missing aspect option {aspect}");
    }
    assert!(!html.contains("value=\"fit-video\""), "fit-video must not be offered");
    let js = player_source(&html);
    assert!(js.contains("thMonitorSvg"));
    assert!(html.contains("data-show-controls"));
    assert!(html.contains("data-crt-profile"));
    assert!(html.contains("data-aspect"));
    assert!(html.contains("data-crt-panel"));
    assert!(html.contains("\"crtProfile\":\"ibm-3278\""));
    assert!(html.contains("\"bezel\":0.6"));
    assert!(html.contains("\"aspect\":\"4:3\""));
    assert!(html.contains("\"controlVisibility\":\"button\""));
    assert!(js.contains("thCrtProfiles"));
    assert!(js.contains("thOrchestrator"));
    assert!(js.contains("thPlayerController"));
    assert!(js.contains("thStream"));
    assert!(js.contains("function thSearchWorker()"));

    // The filter and worker share one optional compressed frame.
    let mut opts_no_filter = opts.clone();
    opts_no_filter.embed_filter = false;
    let mut html_no_filter = Vec::new();
    rec.export_html_with_options(&export, &opts_no_filter, &mut html_no_filter).unwrap();
    let plain = String::from_utf8(html_no_filter).unwrap();
    assert!(!player_source(&plain).contains("function thSearchWorker()"));
    assert!(plain.contains("<button type=\"button\" data-find hidden "));
    assert!(plain.contains("\"filter\":false"));
    assert!(html.len() > plain.len() + 8_000);
    let mut last_len = 0;
    for views in ["terminal", "terminal,classic", "terminal,classic,studio", "all"] {
        let mask = th::rec::html::parse_views(views).unwrap();
        let mut data = Vec::new();
        let options = HtmlOptions { views: mask, aspect_ratio: None, ..opts.clone() };
        rec.export_html_with_options(&export, &options, &mut data).unwrap();
        let text = String::from_utf8(data).unwrap();
        let source = player_source(&text);
        assert_eq!(source.contains("function thCrt("), mask != 1);
        for (name, bit) in [("classic", 2), ("studio", 4), ("wide", 8)] {
            assert_eq!(source.contains(&format!("cases.set('{name}'")), mask & bit != 0);
        }
        assert!(text.len() > last_len);
        last_len = text.len();
    }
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
                    profile: Some(CrtProfile::Ibm3278),
                    duration_sec: 2.0,
                },
            ),
            PresentationCue::new(0.0, PresentationAction::Aspect(AspectRatio::FourByThree)),
            PresentationCue::new(
                2.5,
                PresentationAction::CrtProfile {
                    profile: CrtProfile::Composite,
                    duration_sec: 0.8,
                    params_json: None,
                },
            ),
            PresentationCue::new(4.0, PresentationAction::Controls(true)),
            PresentationCue::new(4.0, PresentationAction::Jog(-4.0)),
            PresentationCue::new(6.0, PresentationAction::Aspect(AspectRatio::FitBrowser)),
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
                id: "mainframe".to_string(),
                speed: 1.0,
                crt_profile: Some(CrtProfile::Ibm3278),
                aspect: Some(AspectRatio::FourByThree),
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
                id: "svga".to_string(),
                speed: 2.0,
                crt_profile: Some(CrtProfile::Svga),
                aspect: Some(AspectRatio::FitBrowser),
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
    assert!(html.contains("\"action\":\"aspect\",\"mode\":\"4:3\""));
    assert!(html.contains("\"action\":\"handoff\""));
    assert!(html.contains("\"type\":\"sync-glitch\""));
    assert!(html.contains("<nav aria-label=\"Recording controls\" hidden>"));
}

#[test]
fn web_crt_orchestrator_and_live_stream_parity_pass() {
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

    // Verify full Rust StreamHost <-> web/stream.js binary THSTRM06 + backchannel parity!
    let bin_path = temp_file("server_stream.bin");
    let exp_path = temp_file("expected_stream.json");
    let back_path = temp_file("client_backchannel.bin");

    let origin = 50_000_000_000u64;
    let mut recorder = th::rec::recorder::Recorder::new(6, 28, origin);
    let mut host = StreamHost::new(CAP_INPUT_KEYS | CAP_INPUT_MOUSE, "WebTTY");
    let mut sub = th::rec::stream::Subscriber::new();

    // Write initial frame before client attaches so Bootstrap + subsequent TailDelta + Unicode glyphs are exercised
    let row0: Vec<CellIn<'_>> = b"BOOT-LINE-0".iter().map(|c| CellIn { text: std::slice::from_ref(c), attr: 1 << 12, ..Default::default() }).collect();
    recorder.write(origin + BEAT_NS, 0, 0, &row0).unwrap();
    recorder.extra(origin + BEAT_NS, b"\0BM6T\x02WebTTY").unwrap();

    let mut wire = Vec::from(STREAM_MAGIC);
    wire.extend_from_slice(&encode_packet(&host.hello(&recorder), Some(3)).unwrap());
    wire.extend_from_slice(&encode_packet(&host.bootstrap(&recorder, &mut sub), Some(3)).unwrap());

    // Now emit incremental live delta including multi-byte UTF-8 glyph definition (OP_DEFINE)
    let utf_glyph = "▶".as_bytes();
    let mut row2 = vec![CellIn { text: utf_glyph, attr: 1 << 12, ..Default::default() }];
    for b in b" LIVE-DELTA" {
        row2.push(CellIn { text: std::slice::from_ref(b), attr: 1 << 12, ..Default::default() });
    }
    recorder.write(origin + 3 * BEAT_NS, 2, 0, &row2).unwrap();
    for pkt in host.poll_subscriber(&recorder, &mut sub).unwrap() {
        wire.extend_from_slice(&encode_packet(&pkt, None).unwrap());
    }
    // No tail publication between this glyph and the seal.
    recorder.write(origin + 4 * BEAT_NS, 4, 0, &[CellIn { text: "λ".as_bytes(), ..Default::default() }]).unwrap();
    recorder.finish().unwrap();
    host.harvest_recorder(&mut recorder).unwrap();
    for pkt in host.poll_subscriber(&recorder, &mut sub).unwrap() {
        wire.extend_from_slice(&encode_packet(&pkt, Some(1)).unwrap());
    }
    std::fs::write(&bin_path, &wire).unwrap();
    std::fs::write(
        &exp_path,
        r#"{"rows":6,"cols":28,"mouseReporting":true,"lines":["BOOT-LINE-0","","▶ LIVE-DELTA","","λ",""]}"#,
    )
    .unwrap();

    let out = Command::new("node")
        .arg(web.join("check_stream.js"))
        .arg(&bin_path)
        .arg(&exp_path)
        .arg(&back_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "check_stream.js failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );

    // Decode every upstream backchannel packet produced by web/stream.js in Rust!
    let back_bytes = std::fs::read(&back_path).unwrap();
    let mut pos = 0;
    let mut decoded = Vec::new();
    while pos < back_bytes.len() {
        let (pkt, n) = decode_packet(&back_bytes[pos..]).unwrap();
        decoded.push(pkt);
        pos += n;
    }
    assert_eq!(
        decoded,
        vec![
            StreamPacket::ClientHello(ClientHello { want_bootstrap: true, readonly: false, rows: 24, cols: 80 }),
            StreamPacket::Input(InputEvent::Key {
                code: KeyCode::Char('a'),
                mods: KeyModifiers { shift: false, alt: false, ctrl: true },
            }),
            StreamPacket::Input(InputEvent::Key {
                code: KeyCode::Up,
                mods: KeyModifiers { shift: true, alt: false, ctrl: false },
            }),
            StreamPacket::Input(InputEvent::Mouse(th::rec::stream::MouseEvent {
                kind: MouseKind::Press(MouseButton::Left),
                col: 12,
                row: 5,
                mods: KeyModifiers::default(),
            })),
            StreamPacket::Input(InputEvent::Mouse(th::rec::stream::MouseEvent {
                kind: MouseKind::WheelUp,
                col: 12,
                row: 5,
                mods: KeyModifiers::default(),
            })),
            StreamPacket::Input(InputEvent::Paste(b"hello stream".to_vec())),
            StreamPacket::Input(InputEvent::Resize { rows: 30, cols: 100 }),
        ]
    );
}
