use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use th::rec::file::Recording;
use th::rec::playhead::Playhead;
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::rec::CHUNK_BEATS;

// Keep the original 15- and 30-second seek targets inside one chunk.
const INTERVAL: u64 = 15 * 16;
use th::BEAT_NS;

fn temp(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!("th-rec6-ph-{}-{}-{name}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

fn build_multi_chunk_recording(path: &Path, origin: u64) -> u64 {
    let mut fr = FileRecorder::create(path, 8, 20, origin, 1).unwrap();
    let r = fr.recorder();

    // First interval: writes, cursor moves, OP_ONE grouped changes, scroll, extra, cursor flags.
    r.write(origin, 0, 0, &[CellIn { text: b"H", fg: 2, ..Default::default() }, CellIn { text: b"i", fg: 3, ..Default::default() }]).unwrap();
    r.extra(origin + BEAT_NS, b"title-1").unwrap();
    r.cursor_flags(origin + BEAT_NS, 7).unwrap();

    // Multiple moves + OP_ONE inside beat 2 (exercises spread = true sub-beat seeking).
    let t2 = origin + 2 * BEAT_NS;
    r.write(t2, 1, 0, &[CellIn { text: b"a", ..Default::default() }]).unwrap();
    r.begin_change();
    r.write(t2, 1, 1, &[CellIn { text: b"b", bg: 4, ..Default::default() }]).unwrap();
    r.write(t2, 1, 2, &[CellIn { text: b"c", bg: 5, ..Default::default() }]).unwrap();
    r.end_change();
    r.write(t2, 1, 3, &[CellIn { text: b"d", ..Default::default() }]).unwrap();
    r.scroll(t2, 0, 7, 1).unwrap();
    r.write(t2, 7, 0, &[CellIn { text: b"z", ..Default::default() }]).unwrap();

    // Alternate screen switch and back in beat 5.
    let t5 = origin + 5 * BEAT_NS;
    r.screen(t5, true).unwrap();
    r.write(t5, 0, 0, &[CellIn { text: b"A", ..Default::default() }]).unwrap();
    r.screen(t5 + BEAT_NS, false).unwrap();

    // Second interval (diff keyframe): resize mid-slice + writes.
    let s1 = origin + INTERVAL * BEAT_NS;
    r.write(s1 + BEAT_NS, 2, 0, &[CellIn { text: b"S", ..Default::default() }, CellIn { text: b"1", ..Default::default() }]).unwrap();
    r.resize(s1 + 3 * BEAT_NS, 10, 24).unwrap();
    r.write(s1 + 4 * BEAT_NS, 9, 0, &[CellIn { text: b"R", ..Default::default() }]).unwrap();
    r.extra(s1 + 5 * BEAT_NS, b"title-2").unwrap();

    // Third interval (another diff keyframe).
    let s2 = origin + 2 * INTERVAL * BEAT_NS;
    r.write(s2, 0, 5, &[CellIn { text: b"2", ..Default::default() }]).unwrap();
    r.write(s2 + 10 * BEAT_NS, 3, 3, &[CellIn { text: b"X", fg: 9, ..Default::default() }]).unwrap();

    // Chunk 2 (leans on chunk 1 with only small changes).
    let c2 = origin + CHUNK_BEATS * BEAT_NS;
    r.write(c2, 0, 0, &[CellIn { text: b"C", ..Default::default() }, CellIn { text: b"2", ..Default::default() }]).unwrap();
    r.write(c2 + 2 * BEAT_NS, 4, 4, &[CellIn { text: b"!", ..Default::default() }]).unwrap();
    // Chunk 2 second interval.
    let c2_s1 = c2 + INTERVAL * BEAT_NS;
    r.write(c2_s1 + BEAT_NS, 5, 5, &[CellIn { text: b"E", ..Default::default() }]).unwrap();

    let end = c2_s1 + 4 * BEAT_NS;
    fr.finish(end).unwrap();
    end
}

#[test]
fn playhead_matches_stateless_seek_forward_and_backward() {
    let path = temp("seek.th6");
    let origin = 1_000_000_000u64;
    let end = build_multi_chunk_recording(&path, origin);

    let mut stateful_rec = Recording::open(&path).unwrap();
    let mut stateless_rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();

    let s1 = origin + INTERVAL * BEAT_NS;
    let s2 = origin + 2 * INTERVAL * BEAT_NS;
    let c2 = origin + CHUNK_BEATS * BEAT_NS;
    let c2_s1 = c2 + INTERVAL * BEAT_NS;

    // Timestamps covering: before origin, beat 0, sub-beats inside beat 2, idle gaps,
    // resize at 15 s, 30 s, chunk 2, 15 s into chunk 2, and past end.
    let mut times = vec![origin - BEAT_NS, origin, origin + BEAT_NS];
    for frac in 0..=8u64 {
        times.push(origin + 2 * BEAT_NS + frac * (BEAT_NS / 8));
    }
    times.extend([
        origin + 4 * BEAT_NS,
        origin + 5 * BEAT_NS,
        origin + 5 * BEAT_NS + BEAT_NS / 2,
        origin + 6 * BEAT_NS,
        origin + 20 * BEAT_NS,
        s1,
        s1 + BEAT_NS,
        s1 + 2 * BEAT_NS,
        s1 + 3 * BEAT_NS,
        s1 + 4 * BEAT_NS,
        s1 + 5 * BEAT_NS,
        s1 + 200 * BEAT_NS,
        s2,
        s2 + 5 * BEAT_NS,
        s2 + 10 * BEAT_NS,
        s2 + 100 * BEAT_NS,
        c2,
        c2 + BEAT_NS,
        c2 + 2 * BEAT_NS,
        c2_s1,
        c2_s1 + BEAT_NS,
        end,
        end + 10 * BEAT_NS,
    ]);

    for spread in [false, true] {
        ph.reset();
        // Forward sweep.
        for &t in &times {
            let got = ph.seek(&mut stateful_rec, t, spread).unwrap().clone();
            let want = if spread { stateless_rec.seek_spread(t, None).unwrap() } else { stateless_rec.seek(t, None).unwrap() };
            assert_eq!(got, want, "forward mismatch at t={t} spread={spread}");
        }
        // Backward sweep (unwinds via Note undo stack within slices and across slice/chunk boundaries).
        for &t in times.iter().rev() {
            let got = ph.seek(&mut stateful_rec, t, spread).unwrap().clone();
            let want = if spread { stateless_rec.seek_spread(t, None).unwrap() } else { stateless_rec.seek(t, None).unwrap() };
            assert_eq!(got, want, "backward mismatch at t={t} spread={spread}");
        }
        // Sub-beat ping-pong within beat 2 (forward -> backward -> forward -> 0).
        let ping_pong = [
            origin + 2 * BEAT_NS + BEAT_NS * 7 / 8,
            origin + 2 * BEAT_NS + BEAT_NS * 2 / 8,
            origin + 2 * BEAT_NS + BEAT_NS * 5 / 8,
            origin + 2 * BEAT_NS,
            origin + 2 * BEAT_NS + BEAT_NS * 6 / 8,
        ];
        for &t in &ping_pong {
            let got = ph.seek(&mut stateful_rec, t, spread).unwrap().clone();
            let want = if spread { stateless_rec.seek_spread(t, None).unwrap() } else { stateless_rec.seek(t, None).unwrap() };
            assert_eq!(got, want, "ping-pong mismatch at t={t} spread={spread}");
        }
    }

    let _ = fs::remove_file(path);
}

#[test]
fn refresh_preserves_cache_when_unchanged_and_reloads_on_growth() {
    let path = temp("refresh.th6");
    let origin = 2_000_000u64;
    let mut fr = FileRecorder::create(&path, 4, 10, origin, 1).unwrap();
    fr.recorder().write(origin, 0, 0, &[CellIn { text: b"1", ..Default::default() }]).unwrap();
    // Advance into chunk 3 and flush: chunk 1 is synchronously collected into `.th6`
    // (cached on seek), chunk 2 is in `.closing`, and chunk 3 lives in `.tail`.
    let c2 = origin + CHUNK_BEATS * BEAT_NS;
    let c3 = origin + 2 * CHUNK_BEATS * BEAT_NS;
    fr.recorder().write(c2, 0, 0, &[CellIn { text: b"2", ..Default::default() }]).unwrap();
    fr.flush().unwrap();
    fr.recorder().write(c3, 0, 0, &[CellIn { text: b"3", ..Default::default() }]).unwrap();
    fr.flush().unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let _ = rec.seek(origin, None).unwrap();
    assert_eq!(rec.cached_chunks(), 1, "closed chunk 1 should be cached");
    assert_eq!(rec.shown(), Some(origin));

    // Unchanged files on disk: refresh must be a no-op and keep cache + shown.
    assert!(!rec.refresh_changed().unwrap(), "unchanged recording should not reload");
    assert_eq!(rec.cached_chunks(), 1, "cache must not be wiped when unchanged");
    assert_eq!(rec.shown(), Some(origin));

    rec.refresh().unwrap();
    assert_eq!(rec.cached_chunks(), 1, "refresh() must preserve cache when unchanged");

    // Grow `.tail` and flush: refresh must detect the change and expose the new beat.
    let c3_later = c3 + 2 * BEAT_NS;
    fr.recorder().write(c3_later, 0, 1, &[CellIn { text: b"4", ..Default::default() }]).unwrap();
    fr.flush().unwrap();

    assert!(rec.refresh_changed().unwrap(), "growing .tail must trigger reload");
    let f = rec.seek(c3_later, None).unwrap();
    let g = f.screens[0].cell(f.index(0, 1))[th::rec::L_GLYPH];
    assert_eq!(rec.text(g), Some(&b"4"[..]));

    fr.finish(c3_later + BEAT_NS).unwrap();
    assert!(rec.refresh_changed().unwrap(), "finishing recording must trigger reload");

    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(format!("{}.tail", path.display()));
    let _ = fs::remove_file(format!("{}.closing", path.display()));
}
