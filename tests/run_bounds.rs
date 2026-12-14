//! A clean relaunch inside the last beat starts a separate screen timeline.
use th::rec::{file::Recording, recorder::CellIn, save::FileRecorder, L_GLYPH};
use th::BEAT_NS;

#[test]
fn several_runs_fit_in_one_beat() {
    let path = std::env::temp_dir().join(format!("th-relaunch-{}.th5", std::process::id()));
    let gap = BEAT_NS / 8;
    for n in 1..=5 {
        let at = gap * n;
        let mut f = if n == 1 {
            FileRecorder::create(&path, 5, 10, at, 1).unwrap()
        } else {
            FileRecorder::append(&path, 5, 10, at, 1).unwrap()
        };
        assert_eq!(f.run_start_ns(), at);
        let glyph = [b'0' + n as u8];
        f.recorder()
            .write(
                at + 1,
                2,
                3,
                &[CellIn {
                    text: &glyph,
                    ..Default::default()
                }],
            )
            .unwrap();
        f.finish(at + 10).unwrap();
    }
    let mut rec = Recording::open(&path).unwrap();
    for n in (1..=5).rev() {
        let frame = rec.seek(gap * n + 10, None).unwrap();
        assert_eq!(
            rec.text(frame.screens[0].cell(frame.index(2, 3))[L_GLYPH]),
            Some(&[b'0' + n as u8][..])
        );
    }
    std::fs::remove_file(path).unwrap();
}
