//! Compare identical 3 KiB terminal requests against a full read and a
//! local window. Byte and work budgets are deterministic, CPU time is evidence.
use super::{
    metrics::{snapshot, Stats},
    native::Native,
};
use crate::{
    cell::ROW_SOFT_WRAP,
    pinot::{chunks::ChunkWriter, logical::LineRecord, recorder::PinotRecorder, Codec, BEAT_NS},
    search::{
        scan::{scan_source, Sink},
        Hit, Scope,
    },
    state::State,
};
use std::{fs, io::Read, path::PathBuf, sync::atomic::AtomicBool};

#[path = "scroll_worker_bench.rs"]
mod worker;

const HEIGHT: u32 = 24;
const WIDTH: u32 = 128;
const CHUNKS: u64 = 16;
const BEATS: u64 = 16;
const BATCH: u64 = 100;
const LINES: u64 = CHUNKS * BEATS * BATCH;
const ORIGIN: u64 = 123_456_789;

struct Recording(PathBuf);

impl Drop for Recording {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// A stable ID and printable noise keep each sealed chunk realistically large.
// Recreate expected text by ID, independently of either reader's row directory.
fn line(id: u64) -> String {
    // Repeat the final two chunks verbatim after doubling the history.
    // The requested page and its dependency then carry identical text.
    let id = if (2 * LINES - 2 * BEATS * BATCH..2 * LINES).contains(&id) {
        id - LINES
    } else {
        id
    };
    let mut text = format!("{id:08}");
    let mut seed = id + 1;
    while text.len() < WIDTH as usize {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        text.push(char::from(b'!' + ((seed >> 32) % 94) as u8));
    }
    text
}

fn record() -> (Recording, ChunkWriter, PinotRecorder) {
    let dir = std::env::temp_dir().join(format!("pinot-window-{}.pinot", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = Recording(dir);
    let writer = ChunkWriter::new(&dir.0, ORIGIN).unwrap();
    let rec = PinotRecorder::new(HEIGHT as u16, WIDTH as u16, Codec::Stored);
    (dir, writer, rec)
}

fn extend(dir: &Recording, writer: &mut ChunkWriter, rec: &mut PinotRecorder, chunks: u64) -> u64 {
    for beat in (chunks - CHUNKS) * BEATS..chunks * BEATS {
        for id in beat * BATCH..(beat + 1) * BATCH {
            rec.logical_append(LineRecord::plain(line(id), true));
        }
        let frame = rec.commit_beat(beat).unwrap();
        writer.append(rec, &frame).unwrap();
        if (beat + 1) % BEATS == 0 {
            writer.seal().unwrap();
        }
    }
    let mut count = 0;
    let mut bytes = 0;
    for entry in fs::read_dir(&dir.0).unwrap() {
        let mut file = fs::File::open(entry.unwrap().path()).unwrap();
        let mut header = [0; 8];
        file.read_exact(&mut header).unwrap();
        assert_eq!(&header[..7], b"PNCH008");
        assert_ne!(header[7] & 2, 0, "fixture must exercise zstd");
        bytes += file.metadata().unwrap().len();
        count += 1;
    }
    assert_eq!(count, chunks);
    assert!(bytes > chunks * 128 * 1024);
    bytes
}

fn check_page(view: &mut Native, up: u64, first: u64, cols: u32) -> Stats {
    let mut state = State::new(cols, HEIGHT).unwrap();
    view.scroll(&mut state, up, HEIGHT, cols).unwrap();
    let rendered = snapshot(); // Exclude the independent oracle from CPU time.
    assert_eq!(state.dims(), (cols, HEIGHT));
    let slices = WIDTH / cols;
    for row in 0..HEIGHT {
        let expected = line(first + u64::from(row / slices));
        let offset = (row % slices * cols) as usize;
        for col in 0..cols {
            let glyph = &state.cell_ref(0, row, col).unwrap().text;
            assert_eq!(
                glyph.as_slice(),
                &[expected.as_bytes()[offset + col as usize]]
            );
        }
        assert_eq!(
            state.row_meta(0, row).unwrap().ending == ROW_SOFT_WRAP,
            (row + 1) % slices != 0
        );
    }
    rendered
}

fn check_search(dir: &Recording, beat: u64, bytes: u64) {
    struct Match {
        wanted: String,
        found: Vec<Hit>,
    }
    impl Sink for Match {
        fn bounds(&mut self, _: [u16; 4]) {}
        fn checkpoint(&mut self) -> crate::Result<()> {
            Ok(())
        }
        fn add(&mut self, hit: Hit, text: String) {
            if text == self.wanted {
                self.found.push(hit);
            }
        }
    }
    let at = ORIGIN + beat * BEAT_NS;
    let id = beat * BATCH + 9;
    let mut result = Match {
        wanted: line(id),
        found: Vec::new(),
    };
    let scope = Scope {
        start: at - BEAT_NS,
        center: at,
        end: at + BEAT_NS,
        row: -1,
        col: -1,
    };
    let before = snapshot();
    scan_source(&dir.0.with_extension("runs"), scope, &mut result).unwrap();
    let search = snapshot() - before;
    eprintln!("three-beat search {search:?}");
    assert_eq!(result.found.len(), 1);
    let hit = result.found[0];
    assert_eq!((hit.at, hit.line), (at, id + 1));
    assert!((1..=2).contains(&search.chunks_decoded));
    assert!(search.bytes_read > 0 && search.bytes_read < bytes / 6);
    assert!((1..=2 * BEATS).contains(&search.records_visited));
}

fn measure(dir: &Recording, chunks: u64, bytes: u64) -> (Stats, Native) {
    let lines = chunks * BEATS * BATCH;
    let cancel = AtomicBool::new(false);
    let dims = Some((HEIGHT, WIDTH));
    let first = lines - u64::from(HEIGHT);
    let before = snapshot();
    let mut full = Native::open(&dir.0).unwrap();
    let count = full.count(dims).unwrap();
    assert_eq!(count, first + 1); // A hard newline leaves an unwritten cursor row.
    let eager = check_page(&mut full, 1, first, WIDTH) - before;
    eprintln!("3 KiB request, {chunks} chunks, {bytes} B on disk, eager {eager:?}");
    assert_eq!(eager.bytes_read, bytes);
    assert_eq!(eager.chunks_decoded, chunks);
    assert_eq!(eager.records_visited, chunks * BEATS);
    assert!(eager.lines_indexed >= lines);

    let before = snapshot();
    let mut tail = Native::open_window(&dir.0, None, 1, &cancel).unwrap();
    let available = tail.count(dims).unwrap();
    let local = check_page(&mut tail, 1, first, WIDTH) - before;
    eprintln!("3 KiB request, tail {local:?}");
    assert_eq!(local.chunks_total, chunks);
    assert!((1..=2).contains(&local.chunks_decoded));
    assert!(local.bytes_read > 0 && local.bytes_read < bytes / 6);
    assert!(
        local.bytes_decompressed > 0 && local.bytes_decompressed < eager.bytes_decompressed / 6
    );
    assert!((1..=2 * BEATS).contains(&local.records_visited));
    assert!((1..=2 * BEATS * BATCH).contains(&local.lines_indexed));
    assert!(local.bytes_copied > 0 && local.bytes_copied < eager.bytes_copied / 4);
    assert!(local.allocations > 0 && local.allocations < eager.allocations / 4);

    let before = snapshot();
    let next = check_page(
        &mut tail,
        1 + u64::from(HEIGHT),
        first - u64::from(HEIGHT),
        WIDTH,
    ) - before;
    eprintln!("adjacent page {next:?}");
    assert_eq!(
        (next.bytes_read, next.chunks_decoded, next.lines_indexed),
        (0, 0, 0)
    );

    // Straddle the start of the old window. Both pages must agree even
    // though the player has acquired another logical prefix.
    let up = available + u64::from(HEIGHT / 2);
    let before = snapshot();
    assert!(tail.older(&cancel).unwrap());
    assert!(tail.count(dims).unwrap() >= up);
    let older = check_page(&mut tail, up, count - up, WIDTH) - before;
    eprintln!("backward extension {older:?}");
    assert!((1..=2).contains(&older.chunks_decoded));
    assert!(older.bytes_read < bytes / 6);
    check_page(&mut full, up, count - up, WIDTH);

    let before = snapshot();
    let resized = check_page(&mut tail, 1, lines - u64::from(HEIGHT / 2), WIDTH / 2) - before;
    eprintln!("half-width reflow {resized:?}");
    assert_eq!((resized.bytes_read, resized.chunks_decoded), (0, 0));
    assert!(resized.lines_indexed <= 4 * BEATS * BATCH);
    assert!(!tail.first_wrapped());
    let mut partial = State::new(WIDTH / 2, HEIGHT).unwrap();
    tail.scroll(&mut partial, 2, HEIGHT, WIDTH / 2).unwrap();
    assert!(tail.first_wrapped());

    let beat = chunks / 2 * BEATS + 5;
    let at = ORIGIN + beat * BEAT_NS;
    let mut middle = Native::open_cancellable(&dir.0, 0, &cancel).unwrap();
    let before = snapshot();
    middle.at = at;
    let playback = check_page(
        &mut middle,
        1,
        (beat + 1) * BATCH - u64::from(HEIGHT),
        WIDTH,
    ) - before;
    eprintln!("middle playback {playback:?}");
    assert!((1..=2).contains(&playback.chunks_decoded));
    assert!(playback.bytes_read < bytes / 6);
    assert!(playback.lines_indexed <= 2 * BEATS * BATCH);
    let before = snapshot();
    middle.at = 0;
    let back = check_page(&mut middle, 1, first, WIDTH) - before;
    assert_eq!((back.bytes_read, back.chunks_decoded), (0, 0));
    check_search(dir, beat, bytes);
    (local, tail)
}

#[test]
fn localized_scrollback_visits_only_requested_chunks() {
    let (dir, mut writer, mut rec) = record();
    let short = extend(&dir, &mut writer, &mut rec, CHUNKS);
    let (small, _) = measure(&dir, CHUNKS, short);
    let chunks = 2 * CHUNKS;
    let lines = chunks * BEATS * BATCH;
    let long = extend(&dir, &mut writer, &mut rec, chunks);
    let (large, mut tail) = measure(&dir, chunks, long);
    assert!(long > short * 19 / 10);
    // Allow framing and varint differences as the absolute beat/line IDs grow.
    assert!(small.bytes_read.abs_diff(large.bytes_read) < 4096);
    assert!(small.bytes_decompressed.abs_diff(large.bytes_decompressed) < 4096);
    assert_eq!(small.chunks_decoded, large.chunks_decoded);
    assert_eq!(small.records_visited, large.records_visited);
    assert_eq!(small.lines_indexed, large.lines_indexed);
    assert_eq!(small.bytes_copied, large.bytes_copied);
    assert_eq!(small.allocations, large.allocations);
    assert!(small.bytes_allocated.abs_diff(large.bytes_allocated) < 8192);

    check_linked(&dir);
    worker::run(&dir);

    // Measure one new row at the existing width after a rotation.
    rec.logical_append(LineRecord::plain(line(lines), true));
    let frame = rec.commit_beat(chunks * BEATS).unwrap();
    writer.append(&rec, &frame).unwrap();
    let before = snapshot();
    assert!(tail.refresh_incremental().unwrap());
    let append = check_page(&mut tail, 1, lines + 1 - u64::from(HEIGHT / 2), WIDTH / 2) - before;
    eprintln!("one new row {append:?}");
    assert!(append.bytes_read > 0 && append.bytes_read < 1024);
    assert_eq!(append.bytes_decompressed, 0);
    assert!(append.lines_indexed <= 2);
}

// A linked reader can discover the directory using just framing and chunk
// headers. Count bytes at the actual transport boundary, independently of
// diagnostics on the server side of this in-process link.
fn check_linked(dir: &Recording) {
    use crate::{io::Calls, pinot::chunks::linked::ChunkList};
    use std::ffi::c_void;
    struct Link {
        files: ChunkList,
        bytes: usize,
    }
    unsafe extern "C" fn size(ctx: *mut c_void, _: i32, out: *mut u64) -> i32 {
        *out = (*ctx.cast::<Link>()).files.size;
        0
    }
    unsafe extern "C" fn read(
        ctx: *mut c_void,
        _: i32,
        at: u64,
        out: *mut c_void,
        len: usize,
    ) -> i32 {
        let link = &mut *ctx.cast::<Link>();
        link.bytes += len;
        let buf = std::slice::from_raw_parts_mut(out.cast(), len);
        i32::from(link.files.read(at, buf).is_err())
    }
    let mut link = Link {
        files: ChunkList::open(&dir.0).unwrap(),
        bytes: 0,
    };
    let calls = Calls {
        ctx: std::ptr::addr_of_mut!(link).cast(),
        size,
        read_at: read,
    };
    let before = snapshot();
    let mut n = Native::linked(calls, link.files.size).unwrap();
    let work = check_page(&mut n, 1, 2 * LINES - u64::from(HEIGHT), WIDTH) - before;
    assert!(link.bytes < 512 * 1024);
    assert_eq!(work.chunks_decoded, 2);
    eprintln!(
        "linked 3 KiB transport bytes={} chunks={}",
        link.bytes, work.chunks_decoded
    );
    let bytes = link.bytes;
    assert!(n.refresh_incremental().unwrap());
    assert_eq!(link.bytes, bytes);
}
