//! Exercise the public worker boundary against the same recorded chunks.
use super::{line, Recording, Stats, BATCH, BEATS, CHUNKS, HEIGHT, LINES, WIDTH};
use crate::{cell::ROW_SOFT_WRAP, ffi::th_state, ffi_rec::*};
use std::{
    ffi::{c_void, CString},
    ptr,
    time::{Duration, Instant},
};

const DELAY_MS: u32 = 300;

// The fixture is all ASCII. A high bit in column zero encodes the row's
// continuation flag, including a page that starts mid-line.
unsafe extern "C" fn render(
    input: *const th_state,
    mut wrapped: bool,
    rows: u32,
    cols: u32,
    out: *mut c_void,
) -> bool {
    let state = &(*input).state;
    let page = std::slice::from_raw_parts_mut(out.cast::<u8>(), (rows * cols) as usize);
    for r in 0..rows {
        for c in 0..cols {
            let Ok(cell) = state.cell_ref(0, r, c) else {
                return false;
            };
            page[(r * cols + c) as usize] = cell.text.first().copied().unwrap_or_default();
        }
        if wrapped {
            page[(r * cols) as usize] |= 0x80;
        }
        let Ok(meta) = state.row_meta(0, r) else {
            return false;
        };
        wrapped = meta.ending == ROW_SOFT_WRAP;
    }
    true
}

unsafe extern "C" fn probe(_: *mut c_void, _: *mut th_play, _: u64, _: u32, _: u32) -> u64 {
    0
}

unsafe extern "C" fn release(_: *mut c_void) {}

fn timed<T>(worst: &mut Duration, call: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = call();
    *worst = (*worst).max(start.elapsed());
    assert!(
        *worst < Duration::from_millis(5),
        "compositor stalled {worst:?}"
    );
    result
}

fn layout(w: &mut th_scroll_worker, worst: &mut Duration, cols: u32, refresh: bool) {
    let empty = ptr::null_mut();
    timed(worst, || unsafe {
        th_scroll_layout(w, HEIGHT, cols, 1, 0, empty, probe, release, refresh)
    });
}

fn lookup(w: &mut th_scroll_worker, worst: &mut Duration, up: u64, page: &mut [u8]) -> bool {
    timed(worst, || unsafe {
        th_scroll_page(w, up, page.as_mut_ptr().cast())
    })
}

fn wait(w: &mut th_scroll_worker, worst: &mut Duration) -> (th_scroll_info, Stats) {
    let mut fd = libc::pollfd {
        fd: unsafe { th_scroll_fd(w) },
        events: libc::POLLIN,
        revents: 0,
    };
    let mut info = th_scroll_info::default();
    let mut stats = Stats::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        assert!(ms > 0);
        assert_eq!(unsafe { libc::poll(&mut fd, 1, ms as i32) }, 1);
        assert_ne!(fd.revents & libc::POLLIN, 0);
        // A superseded prefetch may already have written its wake byte.
        let status = timed(worst, || unsafe { th_scroll_take(w, &mut info) });
        assert!(status >= 0, "worker error {status}");
        if status == 1 {
            unsafe { th_scroll_stats(w, &mut stats) };
            return (info, stats);
        }
    }
}

fn verify(page: &[u8], cols: u32, first: u64) {
    let slices = u64::from(WIDTH / cols);
    for (r, row) in page.chunks_exact(cols as usize).enumerate() {
        let index = first + r as u64;
        let mut expected = line(index / slices).into_bytes();
        let start = (index % slices) as usize * cols as usize;
        if start != 0 {
            expected[start] |= 0x80;
        }
        assert_eq!(
            row,
            &expected[start..start + cols as usize],
            "visual row {index}"
        );
    }
}

pub(super) fn run(dir: &Recording) {
    let file = CString::new(dir.0.as_os_str().as_encoded_bytes()).unwrap();
    let mut worst = Duration::ZERO;
    rapid_wheel(&file, &mut worst);
    // Check output after timing so that decoding cannot hide behind the oracle.
    let mut pages = Vec::new();
    let rows = u64::from(HEIGHT);
    // SAFETY: file is copied, there is no borrowed snapshot, and each output
    // buffer is at least as large as the current one-byte-per-cell layout.
    unsafe {
        let handle = th_scroll_new(file.as_ptr(), ptr::null(), 1, render, DELAY_MS);
        assert!(!handle.is_null());
        let mut owner = Box::from_raw(handle);
        let w = owner.as_mut();
        let mut page = vec![0; (HEIGHT * WIDTH) as usize];
        let start = Instant::now();
        layout(w, &mut worst, WIDTH, true);
        assert_eq!(
            timed(&mut worst, || th_scroll_take(
                w,
                &mut th_scroll_info::default()
            )),
            0
        );
        let (info, loaded) = wait(w, &mut worst);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(DELAY_MS.into()));
        eprintln!("delayed worker 3 KiB in {elapsed:?} {loaded:?}");
        assert_eq!(loaded.chunks_total, 2 * CHUNKS);
        assert!((1..=2).contains(&loaded.chunks_decoded));
        assert!(loaded.bytes_read > 0 && loaded.bytes_read < 512 * 1024);
        assert!(loaded.bytes_decompressed > 0 && loaded.bytes_decompressed < 512 * 1024);
        assert!(loaded.lines_indexed <= 2 * BEATS * BATCH);
        assert!((1..=2 * BEATS).contains(&loaded.records_visited));
        assert_eq!(info.count, 2 * LINES + 1 - rows);
        for up in [1, 4, 1 + rows, 1 + 2 * rows] {
            assert!(lookup(w, &mut worst, up, &mut page));
            pages.push((page.clone(), WIDTH, info.count - up));
        }

        let cols = WIDTH / 2;
        layout(w, &mut worst, cols, false);
        let (_, resized) = wait(w, &mut worst);
        assert_eq!(resized.bytes_read, loaded.bytes_read);
        page.truncate((HEIGHT * cols) as usize);
        assert!(lookup(w, &mut worst, 1, &mut page));
        let count = 2 * LINES * 2 + 1 - rows;
        pages.push((page.clone(), cols, count - 1));
        let retained = page.clone();
        let local_count = loaded.chunks_decoded * BEATS * BATCH * 2 + 1 - rows;
        let up = local_count + rows / 2;
        assert!(!lookup(w, &mut worst, up, &mut page));
        assert_eq!(page, retained);
        let (info, extended) = wait(w, &mut worst);
        eprintln!("worker wrapped seam {:?}", extended - resized);
        assert!((1..=2).contains(&(extended - resized).chunks_decoded));
        for pos in [up, up - 1, up + 1, up - rows, up + rows] {
            assert!(lookup(w, &mut worst, pos, &mut page));
            pages.push((page.clone(), cols, count - pos));
        }

        let retained = page.clone();
        assert!(!lookup(w, &mut worst, info.count, &mut page));
        assert_eq!(page, retained);
        let (home, oldest) = wait(w, &mut worst);
        eprintln!("worker Home {:?}", oldest - extended);
        assert!((1..=2).contains(&(oldest - extended).chunks_decoded));
        assert!(lookup(w, &mut worst, home.count, &mut page));
        pages.push((page.clone(), cols, 0));
        // Walk down from Home across a second wrapped chunk. Unseen
        // continuations expand the estimated length below this viewport.
        let top = home.head_rows - 3;
        assert!(!lookup(w, &mut worst, home.count - top, &mut page));
        let (next, forward) = wait(w, &mut worst);
        assert_eq!((forward - oldest).chunks_decoded, 1);
        assert!(next.head_rows > home.head_rows);
        assert!(lookup(w, &mut worst, next.count - top, &mut page));
        pages.push((page, cols, top));
        eprintln!("max compositor_us={:.3}", worst.as_secs_f64() * 1e6);
        th_scroll_free(Box::into_raw(owner));
        th_scroll_drain();
    }
    for (page, cols, first) in pages.into_iter().rev() {
        verify(&page, cols, first);
    }
}

// A compositor presents every five 2 ms ticks. Hold completed batches until
// the presentation boundary, so the test deterministically queues several
// overlapping requests even when the machine is fast. A slow worker may
// finish after the boundary and wakes the compositor through its real fd.
fn rapid_wheel(file: &CString, worst: &mut Duration) {
    let handle = unsafe { th_scroll_new(file.as_ptr(), ptr::null(), 1, render, 6) };
    assert!(!handle.is_null());
    let mut owner = unsafe { Box::from_raw(handle) };
    let w = owner.as_mut();
    layout(w, worst, WIDTH, true);
    let (info, _) = wait(w, worst);
    let mut page = vec![0; (HEIGHT * WIDTH) as usize];
    let mut visible = Vec::new();
    let mut published = 0;
    // Start outside the warm pages. Each request moves by three rows.
    for tick in 1..=30 {
        let up = 512 + tick * 3;
        if lookup(w, worst, up, &mut page) {
            visible.push((up, page.clone()));
        }
        // Generate wheel input at the desired cadence without polling
        // worker state. Publication is synchronized by the wake descriptor.
        std::thread::park_timeout(Duration::from_millis(2));
        if tick % 5 == 0 && tick < 30 {
            let (ready, _) = wait(w, worst);
            assert_eq!(ready.count, info.count);
            published += 1;
            // A newer target was queued while the first job was running.
            // Cancelling and restarting on each tick would leave no work.
            assert!(unsafe { th_scroll_fd(w) } >= 0);
        }
    }
    assert_eq!(published, 5);
    assert!(!visible.is_empty());
    assert!(visible.windows(2).all(|p| p[0].0 < p[1].0));
    eprintln!(
        "30 wheel ticks: {published} publications, {} visible while moving",
        visible.len()
    );
    for (up, cells) in visible {
        verify(&cells, WIDTH, info.count - up);
    }
    // The final queued target must eventually be served too.
    while unsafe { th_scroll_fd(w) } >= 0 {
        wait(w, worst);
    }
    assert!(lookup(w, worst, 602, &mut page));
    verify(&page, WIDTH, info.count - 602);
}
