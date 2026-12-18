//! Compare raw chunks for a repeated sweep on an 80 by 16 grid.
//! The clock covers staging and sealing before Zstandard.
use th::rec::recorder::Recorder;
use th::BEAT_NS;

fn cpu() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: The process clock writes one timespec.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) },
        0
    );
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn main() {
    for count in [1, 32, 256] {
        let mut runs = [0; 31];
        let mut size = 0;
        for elapsed in &mut runs {
            let mut rec = Recorder::new(16, 80, 0);
            let now = cpu();
            for beat in 0..128u64 {
                for i in 0..count {
                    let x = (beat * count + i) % 158;
                    let col = x.min(158 - x);
                    let _ = rec.mouse(beat * BEAT_NS, 11, col as u16, 6).unwrap();
                }
            }
            rec.finish().unwrap();
            *elapsed = cpu() - now;
            size = rec.take_chunks().iter().map(Vec::len).sum::<usize>();
        }
        runs.sort_unstable();
        println!(
            "{count} reports/beat, {size} raw bytes, {} us CPU",
            runs[15] / 1000
        );
    }
}
