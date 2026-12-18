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
