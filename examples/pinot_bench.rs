//! Pinot (`PINOT001`) raw vs Zstd benchmark across idle, scrolling, redraw,
//! and fake-destruction workloads (compared against BM-9 Format 6 baselines).

use th::pinot::recorder::PinotRecorder;
use th::pinot::vt::PinotVt;
use th::pinot::Codec;

fn bench_workload(name: &str, run: impl Fn(&mut PinotRecorder, &mut PinotVt) -> usize) {
    let mut rec_s = PinotRecorder::new(40, 120, Codec::Stored);
    let mut vt_s = PinotVt::new(40, 120);
    let pty_bytes = run(&mut rec_s, &mut vt_s);
    let stored = rec_s.finish().encode().unwrap().len();

    let mut rec_z = PinotRecorder::new(40, 120, Codec::Zstd);
    let mut vt_z = PinotVt::new(40, 120);
    let _ = run(&mut rec_z, &mut vt_z);
    let zstd = rec_z.finish().encode().unwrap().len();

    println!(
        "{name:<22} pty={pty_bytes:>7} B  pinot_stored={stored:>7} B  pinot_zstd={zstd:>7} B  ratio={:.2}x",
        pty_bytes as f64 / zstd.max(1) as f64
    );
}

fn main() {
    bench_workload("idle_blink_64beats", |rec, vt| {
        let mut raw = 0;
        let init = b"ready> ";
        vt.feed(rec, init);
        raw += init.len();
        rec.commit_beat(0);
        for b in 1..64u64 {
            let seq = if b % 2 == 0 { b"\x1b[?25h" } else { b"\x1b[?25l" };
            vt.feed(rec, seq);
            raw += seq.len();
            rec.commit_beat(b);
        }
        raw
    });

    bench_workload("scroll_200_lines", |rec, vt| {
        let mut raw = 0;
        for b in 0..200u64 {
            let line = format!("[{b:04}] building crate item-{b} ok\r\n");
            vt.feed(rec, line.as_bytes());
            raw += line.len();
            rec.commit_beat(b);
        }
        raw
    });

    bench_workload("fake_damage_100beats", |rec, vt| {
        let mut raw = 0;
        let bar = "=".repeat(110);
        vt.feed(rec, bar.as_bytes());
        raw += bar.len();
        rec.commit_beat(0);
        for b in 1..100u64 {
            let s = format!("\r\x1b[K{bar}{}", (b % 10));
            vt.feed(rec, s.as_bytes());
            raw += s.len();
            rec.commit_beat(b);
        }
        raw
    });

    bench_workload("hybrid_composer_60b", |rec, vt| {
        let mut raw = 0;
        let hdr = b"\x1b[1;38r\x1b[39;1H> prompt\x1b[40;1Hstatus: live";
        vt.feed(rec, hdr);
        raw += hdr.len();
        rec.commit_beat(0);
        for b in 1..60u64 {
            let s = format!("\x1b[38;1H\ntranscript line {b:03} output\x1b[40;1Hstatus: tick {b:02}");
            vt.feed(rec, s.as_bytes());
            raw += s.len();
            rec.commit_beat(b);
        }
        raw
    });
}
