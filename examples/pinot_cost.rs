//! One uncompressed trace per process. Includes VT parsing and serialization in encode.
//! Run with cargo run --release --example pinot_cost -- recording.pnraw
use std::{fs, time::Instant};
use th::pinot::{archive::PinotArchive, player::PinotPlayer, raw_beat::RawBeatStream, Codec, BLOCK_BEATS};
#[cfg(unix)]
fn cpu_ns() -> u64 {
    unsafe {
        let mut t = std::mem::zeroed();
        assert_eq!(libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t), 0);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }
}
#[cfg(unix)]
fn main() {
    let path = std::env::args().nth(1).unwrap();
    let stream = RawBeatStream::decode(&fs::read(&path).unwrap()).unwrap();
    let vt = stream.stats().vt_bytes;
    let t = cpu_ns();
    let (archive, _) = stream.replay_into_pinot(Codec::Stored);
    let bytes = archive.encode().unwrap();
    let enc = cpu_ns() - t;
    drop(archive);
    let t = cpu_ns();
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    let dec = cpu_ns() - t;
    let mut beats = vec![];
    let mut full = 0;
    for b in &p.archive.blocks {
        for r in &b.records {
            beats.push(u64::from(b.block_index) * u64::from(BLOCK_BEATS) + u64::from(r.beat_in_block));
            full += usize::from(r.is_keyframe());
        }
    }
    let mut seed = 1u64;
    let mut max_ops = 0;
    let mut ns = vec![];
    let mut errors = 0;
    for _ in 0..2048 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let b = beats[(seed >> 32) as usize % beats.len()];
        let start = Instant::now();
        let ok = p.seek_beat(b).is_ok();
        let dt = start.elapsed().as_nanos();
        if ok {
            ns.push(dt);
            max_ops = max_ops.max(p.last_seek_ops);
        } else {
            errors += 1;
        }
    }
    ns.sort_unstable();
    let rss = unsafe {
        let mut u = std::mem::zeroed();
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, &mut u), 0);
        u.ru_maxrss
    };
    println!("{} vt={vt} stored={} enc_ns={enc} dec_ns={dec} peak_rss={rss} changes={} full={full} errors={errors} p50_ns={} p99_ns={} max_ops={max_ops}",std::path::Path::new(&path).file_name().unwrap().to_string_lossy(),bytes.len(),beats.len(),ns.get(ns.len()/2).unwrap_or(&0),ns.get(ns.len()*99/100).unwrap_or(&0));
    // Keep parity checks outside the timed and peak-memory samples.
    let mut sequential = PinotPlayer::from_archive(p.archive.clone());
    let archive = p.archive.clone();
    for block in &archive.blocks {
        for r in &block.records {
            let t = u64::from(block.block_index) * u64::from(BLOCK_BEATS) + u64::from(r.beat_in_block);
            sequential.apply_forward(r).unwrap();
            p.seek_beat(t).unwrap();
            assert_eq!(sequential.spatial.cursor, p.spatial.cursor, "cursor at {t}");
            assert_eq!(sequential.mouse_mode, p.mouse_mode, "mouse at {t}");
            assert!(sequential.spatial.grid == p.spatial.grid, "grid at {t}");
            assert!(
                sequential.compose_native() == p.compose_native(),
                "composed view at {t}"
            );
        }
    }
    if errors != 0 {
        std::process::exit(1)
    }
}
#[cfg(not(unix))]
fn main() {
    panic!("requires Unix process resource accounting")
}
