//! Generate two synthetic Format 6 chapters for the offline player.
use std::path::Path;
use th::rec::{recorder::CellIn, save::FileRecorder};
use th::BEAT_NS;

const ORIGIN: u64 = 1_000_000_000;
const MINT: u32 = 0x82efc6;
const WHITE: u32 = 0xe4ecf5;
const DIM: u32 = 0x8395af;

fn line(r: &mut FileRecorder, t: u64, row: u16, text: &str, fg: u32, bg: u32) {
    let cells: Vec<_> = text
        .as_bytes()
        .chunks(1)
        .map(|text| CellIn { text, attr: 1 << 12, fg: fg + 257, bg, ..Default::default() })
        .collect();
    r.recorder().write(t, row, 3, &cells).unwrap();
}

fn chapter(path: &Path, rows: u16) {
    let mut r = FileRecorder::create(path, rows, 64, ORIGIN, 1).unwrap();
    r.recorder().begin_change();
    r.recorder().cursor_flags(ORIGIN, 0).unwrap();
    let title = if rows == 18 { "LANDSCAPE" } else { "PORTRAIT" };
    line(&mut r, ORIGIN, 1, &format!("backmux   /   {title}"), MINT, 0);
    line(&mut r, ORIGIN, 3, "Synthetic data   /   Pointer selection", WHITE, 0);
    line(&mut r, ORIGIN, 5, "    ROW      SAMPLE                              LENGTH", DIM, 0);
    let mut samples = Vec::new();
    for i in 0..rows - 10 {
        let amplitude = (16.0 + (f64::from(i) * 0.78).sin() * 11.0).round() as usize;
        let bar = "=".repeat(amplitude);
        let text = format!("    {i:04}     {bar:<36}{amplitude:>4} cells");
        line(&mut r, ORIGIN, 6 + i, &text, if i % 4 == 0 { WHITE } else { DIM }, 0);
        samples.push(text);
    }
    r.recorder().try_end_change().unwrap();
    let mut next = 6;
    for beat in 0..=72 {
        let t = ORIGIN + beat * BEAT_NS;
        let y = 6 + ((beat as u16).saturating_sub(32).min(40) * (rows - 11) / 40);
        let x = 5 + beat.min(32) as u16;
        let (ctrl, action) = match beat {
            0..=31 => (0x0b, "move"),
            32 => (0, "press"),
            33..=71 => (8, "drag"),
            72 => (4, "release"),
            _ => unreachable!(),
        };
        r.recorder().mouse(t, ctrl, x, y).unwrap();
        // A selection changes the style of existing rows in one redraw.
        r.recorder().begin_change();
        while beat >= 32 && next <= y {
            line(&mut r, t, next, &samples[usize::from(next - 6)], MINT, 0x183f39 + 257);
            next += 1;
        }
        let status = format!("    {action:<9}x {x:02}     y {y:02}                 16 Hz");
        line(&mut r, t, rows - 2, &status, MINT, 0);
        r.recorder().try_end_change().unwrap();
    }
    r.finish(ORIGIN + 96 * BEAT_NS).unwrap();
}

fn main() {
    let dir = std::env::args_os().nth(1).expect("output directory");
    chapter(&Path::new(&dir).join("landscape.th5"), 18);
    chapter(&Path::new(&dir).join("portrait.th5"), 56);
}
