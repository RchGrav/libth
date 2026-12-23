//! One diagonal hue sweep over 49 rows of two-column phones.
//! Measure the recorder before opening the archive in the reader.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
#[cfg(unix)]
use th::pinot::{
    block::BeatOp,
    chunks::{read_chunks, ChunkWriter},
    layers::CursorState,
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    wire::WireFrame,
    Codec,
};
struct Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
#[global_allocator]
static ALLOC: Meter = Meter;
// SAFETY: allocation and deallocation use matching System calls.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            PEAK.fetch_max(LIVE.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[cfg(unix)]
fn main() {
    let path = std::path::PathBuf::from(std::env::args().nth(1).expect("new output directory"));
    let start = LIVE.load(Relaxed);
    PEAK.store(start, Relaxed);
    let mut r = PinotRecorder::new(50, 200, Codec::Stored);
    let mut vt = PinotVt::new(50, 200);
    let mut w = ChunkWriter::create(&path).unwrap();
    vt.feed(&mut r, b"\x1b[?1049h");
    for row in 0..49 {
        for x in 0..100 {
            let hue = (row + x) * 1536 / 148;
            let v = hue % 256;
            let u = 255 - v;
            let [a, b, c] = [
                [255, v, 0],
                [u, 255, 0],
                [0, 255, v],
                [0, u, 255],
                [v, 0, 255],
                [255, 0, u],
            ][hue / 256];
            vt.feed(&mut r, format!("\x1b[48;2;{a};{b};{c}m📱").as_bytes());
        }
    }
    vt.feed(&mut r, b"\x1b[0m\x1b[50;1H");
    let (base, grid, glyph) = {
        let f = r.commit_beat(0).unwrap();
        w.append(&r, &f).unwrap();
        let mut full = vec![];
        f.encode(&mut full);
        let mut dict = vec![];
        if let Some(g) = f.glyphs {
            g.encode(&mut dict);
        }
        (
            full.len(),
            f.keyframe.unwrap().spatial_snapshot.len(),
            dict.len(),
        )
    };
    let input = b"AaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRrSsTtUuVvWwXxYyZz";
    let (mut steps, mut wire, mut direct, mut records) = (0, 0, 0, 0);
    for (i, &c) in input.iter().enumerate() {
        vt.feed(&mut r, &[c]);
        let f = r.commit_beat((i as u64 + 1) * 960).unwrap();
        assert!(matches!(f.cursor,CursorState::Spatial{row:49,col,..} if col as usize==i+1));
        assert!(f.glyphs.is_none() && f.glyph_adds.is_empty());
        let [BeatOp::SpatialXor(delta)] = f.ops.as_slice() else {
            panic!()
        };
        assert_eq!(
            delta,
            &[
                0xf1,
                ((9800 + i) & 255) as u8,
                ((9800 + i) >> 8) as u8,
                c,
                0xff
            ]
        );
        steps += delta.len();
        let mut live = vec![];
        f.encode(&mut live);
        wire += WireFrame::Frame(live).encode().len();
        let d = &f.differential.as_ref().unwrap().diff_from_kf;
        direct += d.len();
        let mut stored = vec![];
        f.archived_copy().encode(&mut stored);
        records += stored.len();
        w.append(&r, &f).unwrap();
    }
    w.seal().unwrap();
    let heap = LIVE.load(Relaxed) - start;
    let peak = PEAK.load(Relaxed) - start;
    drop((r, vt, w));
    let (mut disk, mut files, mut bm) = (0, 0, 0);
    let (mut actual, mut stored_payload, mut count) = (0, 0, 0);
    let mut sequential = 0;
    fn take(src: &mut &[u8]) -> usize {
        let (v, n) = th::pinot::get_varint(src).unwrap();
        *src = &src[n..];
        v as usize
    }
    for entry in std::fs::read_dir(&path).unwrap() {
        let f = std::fs::read(entry.unwrap().path()).unwrap();
        disk += f.len();
        let mut src = &f[48..];
        loop {
            let n = take(&mut src);
            if n == 0 {
                break;
            }
            let mut body = &src[..n];
            src = &src[n..];
            take(&mut body);
            assert_eq!(take(&mut body), 0); // no geometry undo
            assert_eq!(take(&mut body), 0); // no links
            let len = body.len();
            assert_ne!(body[0], 0, "no shared prefix chain");
            let (frame, used) = th::pinot::block::BeatRecord::decode(body, 0).unwrap();
            assert_eq!(used, body.len());
            if let Some(d) = frame.differential {
                actual += len;
                match frame.ops.as_slice() {
                    [BeatOp::SpatialXor(step)] => {
                        assert!(d.diff_from_kf.is_empty());
                        assert_eq!(step.len(), 5, "step payload must stay 5 bytes: {step:?}");
                        sequential += 1;
                        stored_payload += step.len();
                    }
                    [] => {
                        assert!(!d.diff_from_kf.is_empty());
                        stored_payload += d.diff_from_kf.len();
                    }
                    other => panic!("unexpected stored instructions {other:?}"),
                }
                count += 1;
            } else {
                assert_eq!(len, base);
            }
        }
        files += 1;
        assert!(f.ends_with(b"PNBM"));
        let n = f.len();
        bm += u16::from_le_bytes([f[n - 6], f[n - 5]]) as usize;
    }
    let cumulative_direct: usize = (0..input.len()).map(|i| 6 + i).sum();
    let _ = direct;
    assert_eq!(count, input.len());
    assert!(sequential >= 2, "expected LIVE_STEP transport steps across anchors, got {sequential}");
    assert!(
        stored_payload < cumulative_direct,
        "anchor stream reset should beat cumulative direct diffs: {stored_payload} vs {cumulative_direct}"
    );
    // Each sequential LIVE_STEP adds 2 bytes (op tag + length) over a direct anchor.
    assert_eq!(actual, stored_payload + count * 14 + sequential * 2);
    println!("disk_change_records={actual} disk_cell_bytes={stored_payload}");
    let headers = 48 * files;
    let footers = 7 * files;
    println!(
        "peak_heap={peak} retained_heap={heap} base={base} grid={grid} glyph_definition={glyph}"
    );
    println!("letters={} live_cell_bytes={steps} dn_frame_bytes={wire} expanded_direct={direct} expanded_records={records} coordinates={} cursor_flags={}",input.len(),input.len()*2,input.len());
    println!("disk={disk} files={files} headers={headers} bitmap={bm} footer_fields={footers} wrappers={}",disk-headers-bm-footers-base-actual);
    let mut p = PinotPlayer::from_archive(read_chunks(&path).unwrap());
    for i in (0..=52).rev() {
        p.seek_beat(i * 960).unwrap();
        for j in 0..52 {
            let id = p.spatial.grid.get_cell(49, j)[0];
            assert_eq!(
                id,
                if u64::from(j) < i {
                    u32::from(input[j as usize] - 31)
                } else {
                    0
                }
            );
        }
        assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(48, 198)[0]), "📱");
    }
    println!("53 reverse seeks verified");
}

#[cfg(not(unix))]
fn main() {
    panic!("requires Unix chunk storage")
}
