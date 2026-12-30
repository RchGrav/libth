#[path = "window_oracle.rs"]
mod oracle;

use super::*;
use crate::pinot::{
    chunks::ChunkWriter, logical::LineRecord, recorder::PinotRecorder, Codec, BEAT_NS,
};
use std::{
    ffi::CString,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

const ORIGIN: u64 = 1234;
struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn recording() -> (Fixture, ChunkWriter, PinotRecorder) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "pinot-local-player-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    let writer = ChunkWriter::new(&path, ORIGIN).unwrap();
    let rec = PinotRecorder::new(4, 80, Codec::Stored);
    (Fixture(path), writer, rec)
}

fn append(writer: &mut ChunkWriter, rec: &mut PinotRecorder, i: u64) {
    rec.resize_spatial(80 + i as u16 % 2, 0, 4, 0, false);
    for j in 0..10 {
        rec.logical_append(LineRecord::plain(format!("row{:03}", i * 10 + j), true));
    }
    let f = rec.commit_beat(i * 100).unwrap();
    writer.append(rec, &f).unwrap();
    writer.seal().unwrap();
}

#[test]
fn playback_skips_idle_and_scrolls_across_local_windows() {
    let (root, mut writer, mut rec) = recording();
    for i in 0..12 {
        append(&mut writer, &mut rec, i);
    }
    let file = CString::new(root.0.as_os_str().as_bytes()).unwrap();
    let mut ptr = std::ptr::null_mut();
    let before = metrics::snapshot();
    unsafe {
        assert_eq!(th_play_open(file.as_ptr(), &mut ptr), 0);
        let mut p = Box::from_raw(ptr);
        let p = &mut *p;
        assert_eq!((metrics::snapshot() - before).chunks_decoded, 1);
        let (mut start, mut end) = (0, 0);
        assert_eq!(th_play_range(p, &mut start, &mut end), 0);
        assert_eq!((start, end), (ORIGIN, ORIGIN + 1101 * BEAT_NS));
        let mid = ORIGIN + 600 * BEAT_NS;
        assert_eq!(th_play_seek(p, mid, false), 0);
        assert_eq!(p.0.window.first, 6);
        for (target, expected) in [
            (mid + BEAT_NS, mid + 100 * BEAT_NS),
            (mid - BEAT_NS, mid - 100 * BEAT_NS),
        ] {
            assert_eq!(th_play_idle_target(p, mid, target, start, end, 2), expected);
            assert_eq!(p.0.position, Some((mid, false)));
        }
        let mut changed = false;
        assert_eq!(th_play_wheel(p, 0, 0, 13, &mut changed), 0);
        assert!(changed);
        assert_eq!(p.0.window.first, 5);
        assert_eq!(p.0.player.scroll_up, 13);
        assert_eq!(th_play_seek(p, mid + 100 * BEAT_NS, false), 0);
        assert_eq!(p.0.player.scroll_up, 23);
        assert_eq!(p.0.end(), end);
        let mut count = 0;
        assert_eq!(th_play_scrollback_at(p, mid), 0);
        assert_eq!(th_play_scrollback_size(p, 4, 80, &mut count), 0);
        assert_eq!(count, 67);
        assert_eq!(th_play_scrollback_at(p, 0), 0);
        assert_eq!(th_play_scrollback_count(p, &mut count), 0);
        assert_eq!(count, 117);
    }
}

#[test]
fn linked_seek_retains_transport_framing_and_refreshes_the_tail() {
    use std::ffi::c_void;
    unsafe extern "C" fn size(ctx: *mut c_void, _: i32, out: *mut u64) -> i32 {
        unsafe { *out = (*ctx.cast::<ChunkList>()).size };
        0
    }
    unsafe extern "C" fn read(
        ctx: *mut c_void,
        _: i32,
        at: u64,
        dst: *mut c_void,
        n: usize,
    ) -> i32 {
        i32::from(!unsafe { th_chunks_read(ctx.cast(), at, dst.cast(), n) })
    }
    let (root, mut writer, mut rec) = recording();
    for i in 0..10 {
        append(&mut writer, &mut rec, i);
    }
    let mut files = ChunkList::open(&root.0).unwrap();
    let calls = Calls {
        ctx: std::ptr::addr_of_mut!(files).cast(),
        size,
        read_at: read,
    };
    let before = metrics::snapshot();
    let mut n = Native::linked(calls, files.size).unwrap();
    n.seek(ORIGIN + 400 * BEAT_NS, false).unwrap();
    assert_eq!(n.window.first, 4);
    assert_eq!(n.size, files.size);
    assert!(n.link.is_some());
    let end = n.end();
    n.seek(end, false).unwrap();
    assert_eq!((metrics::snapshot() - before).chunks_decoded, 2);
    append(&mut writer, &mut rec, 10);
    files = ChunkList::open(&root.0).unwrap();
    assert!(n.refresh_incremental().unwrap());
    assert_eq!(n.size, files.size);
    assert_eq!(n.end(), end + 100 * BEAT_NS);
    n.seek(n.end(), false).unwrap();
    assert_eq!(n.player.get_line(19).unwrap().text, "row109");
}

#[test]
fn large_overlap_assembles_once_across_more_than_six_chunks() {
    let (root, mut writer, mut rec) = recording();
    for i in 0..20 {
        append(&mut writer, &mut rec, i);
    }
    let cancel = AtomicBool::new(false);
    let before = metrics::snapshot();
    let mut n = Native::open_window(&root.0, None, 1, &cancel).unwrap();
    assert_eq!(n.older_to_row(83, Some((4, 80)), &cancel).unwrap(), 87);
    let work = metrics::snapshot() - before;
    assert_eq!((work.chunks_decoded, work.lines_indexed), (9, 100));
    assert_eq!(n.line_base(), 110);
}

#[test]
fn repeated_refresh_bounds_independent_rotations() {
    let (root, mut writer, mut rec) = recording();
    append(&mut writer, &mut rec, 0);
    let mut n = Native::open_window(&root.0, None, 1, &AtomicBool::new(false)).unwrap();
    for i in 1..20 {
        append(&mut writer, &mut rec, i);
        n.refresh().unwrap();
        n.seek(n.end(), false).unwrap();
        assert_eq!(n.window.end, i as usize + 1);
        assert!(n.window.end - n.window.first <= 6);
        let last = n.player.logical_head as usize - 1;
        assert_eq!(
            n.player.get_line(last).unwrap().text,
            format!("row{:03}", i * 10 + 9)
        );
    }
}

unsafe fn receive(loader: *mut th_play_loader, expected: u64) -> Box<th_play> {
    let mut fd = libc::pollfd {
        fd: th_play_loader_fd(loader),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_ne!(expected, 0);
    loop {
        assert_eq!(libc::poll(&mut fd, 1, 5000), 1);
        let (mut result, mut status, mut generation) = (std::ptr::null_mut(), -1, 0);
        if th_play_loader_take(loader, &mut result, &mut status, &mut generation) == 1 {
            assert_eq!((generation, status), (expected, 0));
            return Box::from_raw(result);
        }
    }
}

#[test]
fn loader_targets_first_cut_then_seeks_without_caller_chunk_io() {
    let (root, mut writer, mut rec) = recording();
    for i in 0..32 {
        append(&mut writer, &mut rec, i);
    }
    let file = CString::new(root.0.as_os_str().as_bytes()).unwrap();
    let mut state = crate::state::State::new(160, 23).unwrap();
    let before = metrics::snapshot();
    unsafe {
        let loader = th_play_loader_new();
        assert!(!loader.is_null());
        let mut p = receive(loader, th_play_loader_open(loader, file.as_ptr(), ORIGIN));
        assert_eq!(p.0.window.end, 1);
        assert!(th_play_window_ready(&*p, ORIGIN, 4, 0));
        p.0.seek(ORIGIN, true).unwrap();
        p.0.fill(&mut state, Some((4, 80))).unwrap();
        for (chunk, up) in [(31, 0), (7, 0), (22, 40), (0, 0), (15, 0)] {
            let at = ORIGIN + chunk * 100 * BEAT_NS;
            assert!(!th_play_window_ready(&*p, at, 23, up));
            let stale = th_play_loader_seek(loader, &*p, ORIGIN, 23, 160, 0, false);
            let gen = th_play_loader_seek(loader, &*p, at, 23, 160, up, false);
            assert!(gen > stale);
            p = receive(loader, gen);
            assert!(th_play_window_ready(&*p, at, 23, up));
            assert_eq!(p.0.window.end, chunk as usize + 1);
            p.0.seek(at, true).unwrap();
            p.0.fill(&mut state, Some((23, 160))).unwrap();
            assert_eq!(p.0.bar().1 as u64, up);
            let _ = th_play_idle_resident(&mut *p, at, ORIGIN, ORIGIN, at, 1);
        }
        let next = ORIGIN + 3200 * BEAT_NS;
        assert_eq!(th_play_loader_seek(loader, &*p, next, 23, 160, 0, true), 0);
        append(&mut writer, &mut rec, 32);
        let gen = th_play_loader_seek(loader, &*p, next, 23, 160, 0, true);
        p = receive(loader, gen);
        assert_eq!(p.0.window.end, 33);
        p.0.seek(next, false).unwrap();
        p.0.fill(&mut state, Some((23, 160))).unwrap();
        th_play_loader_free(loader);
    }
    let work = metrics::snapshot() - before;
    assert_eq!((work.bytes_read, work.chunks_decoded), (0, 0));
}
