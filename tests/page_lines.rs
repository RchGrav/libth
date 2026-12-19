//! HTML and native reflow use the same screen beats, including when the
//! recording changes between a terminal and a frozen application.
use std::fs::{self, File};
use std::process::Command;
use th::calls::Calls;
use th::gop::TRANSPORT_PTY;
use th::io::FileStorage;
use th::lifetimes::Runs;
use th::rec::file::Recording;
use th::rec::html::{Export, Theme};
use th::rec::native_player::{NativePlayer, PlayerConfig};
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::BEAT_NS;

#[test]
fn terminal_reflow_and_frozen_screen_across_page_sizes() {
    let file = std::env::temp_dir().join(format!("th-page-{}.th6", std::process::id()));
    let index = file.with_extension("runs");
    let page = file.with_extension("html");
    let want = file.with_extension("want");
    let mut runs = Runs::open(FileStorage::new(
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&index)
            .unwrap(),
    ))
    .unwrap();
    let first = BEAT_NS;
    let stop = first + 7 * BEAT_NS;
    runs.begin_run(first, TRANSPORT_PTY, b"terminal").unwrap();
    let mut fr = FileRecorder::create(&file, 10, 40, first, 3).unwrap();
    let rec = fr.recorder();
    rec.extra(first, b"\0BM6T\xa0\x02\x00\x03\x00").unwrap();
    rec.begin_change();
    for (row, value) in [b"a".as_slice(), b"b", "λ".as_bytes()].iter().enumerate() {
        let cells = vec![
            CellIn {
                text: value,
                fg: 16,
                attr: 1 << 12,
                ..Default::default()
            };
            40
        ];
        rec.write(first, row as u16, 0, &cells).unwrap();
    }
    rec.try_end_change().unwrap();
    rec.screen(first + BEAT_NS, true).unwrap();
    rec.write(
        first + BEAT_NS,
        0,
        0,
        &[CellIn {
            text: b"V",
            ..Default::default()
        }],
    )
    .unwrap();
    rec.screen(first + 2 * BEAT_NS, false).unwrap();
    rec.cursor(first + 2 * BEAT_NS, 2, 10).unwrap();
    fr.finish(stop).unwrap();
    runs.end_run(stop, 1, 0).unwrap();
    runs.commit().unwrap();

    let mut viewer =
        NativePlayer::open_files(&file, Some(&index), PlayerConfig::default()).unwrap();
    let mut expected = String::new();
    for beat in [0, 1, 2, 5, 1, 0] {
        for (cols, rows) in [(80, 25), (100, 30), (120, 30), (132, 43)] {
            viewer.snapshot(first + beat * BEAT_NS, cols, rows).unwrap();
            let lines = viewer.plain_lines();
            if beat == 1 {
                assert_eq!(viewer.state().dims(), (40, 10));
                assert_eq!(lines[0], "V");
            } else {
                assert_eq!(viewer.state().dims(), (cols, rows));
                assert_eq!(
                    lines.concat(),
                    "a".repeat(40) + &"b".repeat(40) + &"λ".repeat(40)
                );
            }
            expected += &format!("{beat} {cols} {rows} {}\n", lines.join("|"));
        }
    }
    fs::write(&want, expected).unwrap();
    let what = Export {
        title: "beat reflow",
        theme: &Theme::default(),
        range_ns: None,
        level: None,
        page: true,
        crt: false,
        cols: None,
        progress: None,
    };
    Recording::open(&file)
        .unwrap()
        .export_html(&what, &mut File::create(&page).unwrap())
        .unwrap();
    let output = Command::new("node")
        .arg("web/check_lines.js")
        .arg(&page)
        .arg(&want)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for path in [want, file, page, index] {
        fs::remove_file(path).unwrap();
    }
}
