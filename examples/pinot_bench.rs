//! Pinot v2.0 (`PINOT002` Quad-Stream Split-Plane) 6-scene benchmark battery
//! comparing stored & Zstd sizes directly against raw PTY bytes and the Pi v1 baseline.

use th::pinot::recorder::PinotRecorder;
use th::pinot::vt::PinotVt;
use th::pinot::Codec;

fn bench_workload(name: &str, run: impl Fn(&mut PinotRecorder, &mut PinotVt) -> usize) -> (usize, usize, usize) {
    let mut rec_s = PinotRecorder::new(40, 120, Codec::Stored);
    let mut vt_s = PinotVt::new(40, 120);
    let pty_bytes = run(&mut rec_s, &mut vt_s);
    let stored = rec_s.finish().encode().unwrap().len();

    let mut rec_z = PinotRecorder::new(40, 120, Codec::Zstd);
    let mut vt_z = PinotVt::new(40, 120);
    let _ = run(&mut rec_z, &mut vt_z);
    let zstd = rec_z.finish().encode().unwrap().len();

    println!(
        "{name:<24} pty={pty_bytes:>7} B  v2_stored={stored:>7} B ({:.2}x)  v2_zstd={zstd:>7} B ({:.2}x)",
        pty_bytes as f64 / stored.max(1) as f64,
        pty_bytes as f64 / zstd.max(1) as f64,
    );
    (pty_bytes, stored, zstd)
}

fn main() {
    let mut total_pty = 0usize;
    let mut total_stored = 0usize;
    let mut total_zstd = 0usize;

    let mut add = |t: (usize, usize, usize)| {
        total_pty += t.0;
        total_stored += t.1;
        total_zstd += t.2;
    };

    add(bench_workload("idle_blink_64beats", |rec, vt| {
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
    }));

    add(bench_workload("scroll_200_lines", |rec, vt| {
        let mut raw = 0;
        for b in 0..200u64 {
            let line = format!("[{b:04}] building crate item-{b} ok\r\n");
            vt.feed(rec, line.as_bytes());
            raw += line.len();
            rec.commit_beat(b);
        }
        raw
    }));

    // ~31 KB bursty scroll flood matching Pi v1 baseline (31,232 B PTY -> 70,594 B v1 stored).
    add(bench_workload("live_scroll_flood", |rec, vt| {
        let mut raw = 0;
        for b in 0..32u64 {
            let mut batch = String::new();
            for j in 0..16u64 {
                let n = b * 16 + j;
                batch.push_str(&format!("[{n:04}] compiling target/release/mod_{n:03}.rs ... ok (12ms)\r\n"));
            }
            vt.feed(rec, batch.as_bytes());
            raw += batch.len();
            rec.commit_beat(b);
        }
        raw
    }));

    add(bench_workload("fake_damage_100beats", |rec, vt| {
        let mut raw = 0;
        let bar = "=".repeat(110);
        vt.feed(rec, bar.as_bytes());
        raw += bar.len();
        rec.commit_beat(0);
        for b in 1..100u64 {
            let s = format!("\r\x1b[K{bar}{}", b % 10);
            vt.feed(rec, s.as_bytes());
            raw += s.len();
            rec.commit_beat(b);
        }
        raw
    }));

    add(bench_workload("hybrid_composer_60b", |rec, vt| {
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
    }));

    add(bench_workload("agy_bubbletea_inline", |rec, vt| {
        let mut raw = 0;
        let init = b"user> explain split plane\r\nThinking...\r\n";
        vt.feed(rec, init);
        raw += init.len();
        rec.commit_beat(0);
        for b in 1..40u64 {
            let s = format!("\x1b[?2026h\x1b[1A\rDrafting token {b:02}...\x1b[K\r\nfooter: {b:02}/40\x1b[K\x1b[?2026l");
            vt.feed(rec, s.as_bytes());
            raw += s.len();
            rec.commit_beat(b);
        }
        raw
    }));

    println!(
        "{:<24} pty={total_pty:>7} B  v2_stored={total_stored:>7} B ({:.2}x)  v2_zstd={total_zstd:>7} B ({:.2}x)",
        "TOTAL (6 scenes)",
        total_pty as f64 / total_stored.max(1) as f64,
        total_pty as f64 / total_zstd.max(1) as f64,
    );
}
