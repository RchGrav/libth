//! Playback must expose ordinary writes even when the process exits within a beat.
#![cfg(unix)]
use th::rec::{
    file::Recording,
    native_player::{NativePlayer, PlayerConfig, PlayerKey},
    recorder::CellIn,
    save::FileRecorder,
    L_GLYPH,
};
use th::BEAT_NS;

const T: u64 = 1_000_000_000;
const SPIN: &[u8] = b"|/-\\|/-\\|/-\\";

fn spinner(duration: u64) {
    let path = std::env::temp_dir().join(format!("th-spin-{}-{duration}.th5", std::process::id()));
    let mut file = FileRecorder::create(&path, 3, 20, T, 12).unwrap();
    for g in SPIN {
        file.recorder()
            .write(
                T + 1,
                0,
                0,
                &[CellIn {
                    text: std::slice::from_ref(g),
                    ..Default::default()
                }],
            )
            .unwrap();
    }
    file.finish(T + duration).unwrap();
    let mut view = NativePlayer::open_files(
        &path,
        None,
        PlayerConfig {
            initial_speed: 0.001,
            filter_enabled: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut file = Recording::open(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let cell = |v: &NativePlayer| v.state().cell(0, 0, 0).unwrap().text;
    let mut transitions = vec![];
    let mut last = vec![];
    while view.is_playing() {
        view.tick(16_000_000).unwrap();
        let text = cell(&view);
        if text == last {
            continue;
        }
        last = text;
        let at = view.position_ns();
        transitions.push((at, last[0]));
        if at < view.end_ns() {
            view.handle_key(PlayerKey::Char(' ')).unwrap();
            assert!(!view.is_playing());
            assert_eq!(cell(&view), last, "paused at {at}");
            view.handle_key(PlayerKey::Char(' ')).unwrap();
        }
    }
    assert_eq!(transitions.iter().map(|t| t.1).collect::<Vec<_>>(), SPIN);
    for (at, g) in transitions.into_iter().rev() {
        view.seek_ns(at).unwrap();
        assert_eq!(cell(&view), [g]);
        let f = file.seek_spread(at, None).unwrap();
        assert_eq!(
            file.text(f.screens[0].cell(0)[L_GLYPH]),
            Some([g].as_slice())
        );
    }
}

#[test]
fn no_delay_spinner_survives_pause_and_reverse_seek() {
    spinner(2 * BEAT_NS);
}
#[test]
fn early_exit_uses_the_available_interval() {
    spinner(BEAT_NS / 4);
}

use th::rec::{
    chunk::{pack, Chunk},
    recorder::Recorder,
};

fn write(rec: &mut Recorder, t: u64, r: u16, c: u16, text: &[u8]) {
    rec.write(
        t,
        r,
        c,
        &[CellIn {
            text,
            ..Default::default()
        }],
    )
    .unwrap();
}

fn seal(mut rec: Recorder) -> Chunk {
    rec.finish().unwrap();
    let raw = rec.take_chunks();
    assert_eq!(raw.len(), 1);
    Chunk::parse(&pack(&raw[0], 12).unwrap()).unwrap().0
}

#[test]
fn transient_glyphs_survive_even_if_the_final_row_is_unchanged() {
    let mut rec = Recorder::new(3, 8, 0);
    rec.begin_ordered();
    for text in ["界", "界", "⠙", ""] {
        write(&mut rec, 1, 0, 0, text.as_bytes());
    }
    rec.try_end_change().unwrap();
    let chunk = seal(rec);
    let mut seen = Vec::new();
    for i in 0..=100 {
        let f = chunk.seek_part(0, i as f64 / 100., None, None).unwrap();
        let g = f.screens[0].cell(0)[L_GLYPH];
        let text = chunk.glyphs().text(g).unwrap_or_default();
        if seen.last() != Some(&text) {
            seen.push(text);
        }
    }
    assert_eq!(seen, ["", "界", "⠙", ""].map(str::as_bytes));
}

#[test]
fn every_mutation_matches_direct_writes_including_repeats_and_false_damage() {
    let mut direct = Recorder::new(6, 32, 0);
    let mut ordered = Recorder::new(6, 32, 0);
    ordered.begin_ordered();
    for (r, row) in [(4, "abbba"), (0, "abc"), (4, "abxbc"), (2, "aaaaa")] {
        for (c, g) in row.as_bytes().iter().enumerate() {
            for rec in [&mut direct, &mut ordered] {
                write(rec, 1, r, c as u16, std::slice::from_ref(g));
            }
        }
    }
    let (a, b) = (seal(direct), seal(ordered));
    for i in 0..=200 {
        let at = i as f64 / 200.;
        assert_eq!(
            a.seek_part(0, at, None, None).unwrap(),
            b.seek_part(0, at, None, None).unwrap(),
            "at {at}"
        );
    }
}

#[test]
fn redraw_split_across_calls_retains_one_region_and_all_intermediate_writes() {
    let mut rec = Recorder::new(16, 32, 0);
    let mut seed = 7u32;
    let data: Vec<_> = (0..17 * 32)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            b'a' + ((seed >> 24) % 26) as u8
        })
        .collect();
    let mut screens = vec![];
    for beat in 0..2 {
        rec.begin_ordered();
        for r in (0..16).rev() {
            let start = (beat + r) * 32;
            for (c, g) in data[start..start + 32].iter().enumerate() {
                write(
                    &mut rec,
                    beat as u64 * BEAT_NS + 1,
                    r as u16,
                    c as u16,
                    std::slice::from_ref(g),
                );
            }
        }
        rec.try_end_change().unwrap();
        screens.push(rec.frame().clone());
    }
    let [region] = rec.motion_inferred_scrolls() else {
        panic!("{:?}", rec.motion_inferred_scrolls())
    };
    assert_eq!(
        (
            region.top,
            region.bottom,
            region.left,
            region.right,
            region.k
        ),
        (0, 15, 0, 31, 1)
    );
    let chunk = seal(rec);
    assert_eq!(chunk.seek(1, None, None).unwrap(), screens[1]);
    assert_eq!(chunk.seek(0, None, None).unwrap(), screens[0]);
    let part = chunk.seek_part(1, 0.1, None, None).unwrap();
    assert_eq!(part.screens[0].cell(0), screens[0].screens[0].cell(0));
    assert_eq!(
        part.screens[0].cell(15 * 32),
        screens[1].screens[0].cell(15 * 32)
    );
}

#[test]
fn incompatible_chunks_cannot_be_played_or_truncated_on_append() {
    use std::fs;
    let path = std::env::temp_dir().join(format!("th-unsupported-{}.th5", std::process::id()));
    let mut file = FileRecorder::create(&path, 3, 20, T, 1).unwrap();
    file.recorder()
        .write(
            T,
            0,
            0,
            &[CellIn {
                text: b"a",
                ..Default::default()
            }],
        )
        .unwrap();
    file.finish(T + 1).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[16..20], b"THK6");
    bytes[19] = b'5';
    let index = bytes.len() - 38;
    for data in [&bytes[..], &bytes[..index]] {
        fs::write(&path, data).unwrap();
        assert!(matches!(
            Recording::open(&path),
            Err(th::Error::Unsupported)
        ));
        assert!(matches!(
            FileRecorder::append(&path, 3, 20, T + 2, 1),
            Err(th::Error::Unsupported)
        ));
        assert_eq!(fs::read(&path).unwrap(), data);
    }
    fs::remove_file(&path).unwrap();
}

#[test]
fn a_sealed_overwrite_run_keeps_every_address_in_the_browser() {
    use std::{fs, process::Command};
    let mut rec = Recorder::new(16, 80, 0);
    for g in SPIN.iter().cycle().take(1536) {
        write(&mut rec, 1, 0, 0, std::slice::from_ref(g));
    }
    rec.finish().unwrap();
    let bytes = rec.take_chunks().pop().unwrap();
    assert!(bytes.len() < 256, "raw chunk {} bytes", bytes.len());
    let (c, _) = Chunk::parse(&bytes).unwrap();
    assert_eq!(c.record().unwrap(), bytes);
    if Command::new("node").arg("--version").output().is_ok() {
        let path = std::env::temp_dir().join(format!("th-run-{}.chunk", std::process::id()));
        fs::write(&path, pack(&bytes, 12).unwrap()).unwrap();
        let status = Command::new("node")
            .arg("web/check_overwrites.js")
            .arg(&path)
            .status()
            .unwrap();
        fs::remove_file(path).unwrap();
        assert!(status.success());
    }
}
