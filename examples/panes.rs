//! Record two independently scrolling panes and an ordinary terminal.
use th::rec::{recorder::CellIn, regions::RegionChange, save::FileRecorder};
use th::BEAT_NS as B;

fn write(file: &mut FileRecorder, t: u64, row: u16, col: u16, s: &str, fg: u32) {
    let cells: Vec<_> = s
        .as_bytes()
        .chunks(1)
        .map(|text| CellIn {
            text,
            fg: fg + 257,
            attr: 1 << 12,
            ..Default::default()
        })
        .collect();
    file.recorder().write(t, row, col, &cells).unwrap();
}

fn main() {
    let dir = std::path::PathBuf::from(std::env::args_os().nth(1).expect("output directory"));
    let mut f = FileRecorder::create(&dir.join("panes.th5"), 22, 80, B, 1).unwrap();
    // The host already supplies exact rectangle movements.
    f.recorder().set_motion_compensation(false);
    let mint = 0x92f4ca;
    let blue = 0x95c6ff;
    let white = 0xe0e6ec;
    f.recorder().extra(B, b"\0BM6T\x02").unwrap();
    f.recorder().cursor_flags(B, 0).unwrap();
    write(
        &mut f,
        B,
        1,
        2,
        "BACKMUX    /    INDEPENDENT REGIONS                       SYNTHETIC LOG",
        white,
    );
    write(&mut f, B, 3, 2, "01    INGEST", mint);
    write(&mut f, B, 3, 42, "02    PLAYBACK", blue);
    write(
        &mut f,
        B,
        20,
        2,
        "FORMAT 6      80 x 22      16 Hz                                 ONLINE",
        white,
    );
    for step in 0..=40u16 {
        let t = (1 + 4 * u64::from(step)) * B;
        for i in 0..2u16 {
            if i == 1 && step % 2 == 1 {
                continue;
            }
            let left = i * 40;
            let n = step / (1 + i);
            if step > 0 {
                f.recorder()
                    .region(
                        t,
                        &RegionChange {
                            id: i + 1,
                            top: 5,
                            bottom: 18,
                            left,
                            right: left + 39,
                            rows_up: 1,
                            action: 0,
                        },
                    )
                    .unwrap();
                f.recorder().extra(t, b"\0BM6T\x02").unwrap();
            }
            f.recorder().begin_change();
            for j in 0..14 {
                let r = n + j;
                let msg = if i == 0 {
                    "capture frame"
                } else {
                    "replay frame "
                };
                let text = format!("  {r:04}   {msg}      {:03} ms", 3 + (r * 19 + i * 13) % 57);
                let color = if j == 13 {
                    white
                } else if i == 0 {
                    mint
                } else {
                    blue
                };
                write(&mut f, t, 5 + j, left, &text, color);
            }
            f.recorder().try_end_change().unwrap();
        }
        // The log ticks every four beats. Record the crossing independently
        // so it never hits the 125 ms idle threshold at either turn.
        for i in 0..if step == 40 { 1 } else { 4 } {
            let a = (f64::from(step * 4 + i) - 84.) * std::f64::consts::TAU / 128.;
            let x = (39.5 - 32. * a.cos()).round() as u16;
            let y = (11.5 + 6. * (2. * a).sin()).round() as u16;
            f.recorder().mouse(t + u64::from(i) * B, 11, x, y).unwrap();
        }
    }
    f.finish(193 * B).unwrap();

    let mut f = FileRecorder::create(&dir.join("shell.th5"), 22, 80, B, 1).unwrap();
    f.recorder().extra(B, b"\0BM6T\x00").unwrap();
    f.recorder().cursor_flags(B, 0).unwrap();
    for i in 0..60u16 {
        let t = (1 + 4 * u64::from(i.saturating_sub(18))) * B;
        if i > 18 {
            f.recorder().scroll(t, 0, 18, 1).unwrap();
        }
        let text = format!("  {i:04}   terminal output     /     synthetic frame");
        write(&mut f, t, i.min(18), 0, &text, blue);
        if i == 0 {
            write(&mut f, t, 20, 2, "backmux  >  ready", mint);
        }
    }
    f.finish(193 * B).unwrap();
}
