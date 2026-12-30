#![cfg(unix)]
use super::{
    linked::{receive_with_cancel, ChunkList},
    load_with_cancel,
    recover::assemble_with_cancel,
    ChunkWriter,
};
use crate::{
    ffi_rec::{
        run_job_guarded, th_play_close, th_play_loader_busy, th_play_loader_cancel,
        th_play_loader_fd, th_play_loader_free, th_play_loader_new, th_play_loader_open,
        th_play_loader_take, th_play_open, th_play_range, th_play_refresh_incremental,
    },
    pinot::{recorder::PinotRecorder, vt::PinotVt, Codec},
    Error,
};
use std::{
    ffi::CString,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("pinot-cancel-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_multi_chunk_session(dir: &std::path::Path, session: u64, chunks: usize) {
    let mut writer = ChunkWriter::new(dir, session).unwrap();
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    let line = format!("{}\r\n", "x".repeat(72));
    for c in 0..chunks {
        let base_beat = (c as u64) * 3840;
        for b in 0..80u64 {
            for _ in 0..20 {
                vt.feed(&mut rec, line.as_bytes());
            }
            if let Some(f) = rec.commit_beat(base_beat + b) {
                writer.append(&rec, &f).unwrap();
            }
        }
    }
    writer.seal().unwrap();
}

#[test]
fn mid_stream_receive_cancels_within_one_chunk() {
    let tmp = TempDir::new("receive");
    write_multi_chunk_session(&tmp.0, 42, 4);
    let list = ChunkList::open(&tmp.0).unwrap();
    let cancel = AtomicBool::new(false);
    let reads = AtomicUsize::new(0);
    let err = match receive_with_cancel(
        |at, buf| {
            let n = reads.fetch_add(1, Ordering::Relaxed);
            if n == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
            list.read(at, buf).map_err(|_| Error::Io)
        },
        list.size,
        Some(&tmp.0),
        &cancel,
    ) {
        Err(e) => e,
        Ok(_) => panic!("receive_with_cancel must abort when cancelled mid-stream"),
    };
    assert_eq!(err, Error::Cancelled);
    assert!(
        reads.load(Ordering::Relaxed) <= 4,
        "expected abort within one chunk, saw {} reads",
        reads.load(Ordering::Relaxed)
    );
}

#[test]
fn load_and_assemble_abort_cleanly_when_cancelled() {
    let tmp = TempDir::new("load-assemble");
    write_multi_chunk_session(&tmp.0, 99, 3);

    let cancel_now = AtomicBool::new(true);
    let err = match load_with_cancel(&tmp.0, &cancel_now) {
        Err(e) => e,
        Ok(_) => panic!("load_with_cancel must abort when cancelled"),
    };
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    let ok = AtomicBool::new(false);
    let mut loaded = load_with_cancel(&tmp.0, &ok).unwrap();
    assert!(!loaded.is_empty());

    let err = assemble_with_cancel(&mut loaded, false, &cancel_now)
        .expect_err("assemble_with_cancel must abort when cancelled");
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    let archive = assemble_with_cancel(&mut loaded, false, &ok).unwrap();
    assert!(!archive.blocks.is_empty());
}

#[test]
fn async_loader_wakes_pollfd_and_coalesces_rapid_switches() {
    let tmp = TempDir::new("async-loader");
    let run1 = tmp.0.join(format!("{:016x}", 1000u64));
    let run2 = tmp.0.join(format!("{:016x}", 2000u64));
    fs::create_dir_all(&run1).unwrap();
    fs::create_dir_all(&run2).unwrap();
    write_multi_chunk_session(&run1, 1000, 2);
    write_multi_chunk_session(&run2, 2000, 2);

    let cpath = CString::new(tmp.0.as_os_str().as_bytes()).unwrap();
    unsafe {
        let loader = th_play_loader_new();
        assert!(!loader.is_null());
        let fd = th_play_loader_fd(loader);
        assert!(fd >= 0);

        // Rapidly switch between runs; only the latest generation should be delivered.
        let _g1 = th_play_loader_open(loader, cpath.as_ptr(), 1000);
        let _g2 = th_play_loader_open(loader, cpath.as_ptr(), 2000);
        let g3 = th_play_loader_open(loader, cpath.as_ptr(), 1000);
        assert!(g3 > 0);

        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut play = std::ptr::null_mut();
        let mut status = -1;
        let mut got_gen = 0u64;
        loop {
            let rc = libc::poll(&mut pfd, 1, 5000);
            assert!(rc > 0, "wake pipe timed out");
            if th_play_loader_take(loader, &mut play, &mut status, &mut got_gen) == 1 {
                break;
            }
        }
        assert_eq!(got_gen, g3);
        assert_eq!(status, 0);
        assert!(!play.is_null());
        th_play_close(play);

        // Cancelling and freeing joins cleanly without hanging.
        let _ = th_play_loader_open(loader, cpath.as_ptr(), 2000);
        th_play_loader_cancel(loader);
        th_play_loader_free(loader);
    }
}

#[test]
fn async_loader_recovers_from_corrupt_input_and_panics() {
    // Direct panic guard check: worker panic converts cleanly to Error::Corrupt.
    let err = match run_job_guarded(|| panic!("simulated corrupt decoder panic")) {
        Err(e) => e,
        Ok(_) => panic!("panicking job must convert to Error::Corrupt"),
    };
    assert_eq!(err, Error::Corrupt);

    // Corrupt chunk followed by valid session on the same loader must never wedge.
    let tmp = TempDir::new("corrupt-recovery");
    let bad_file = tmp.0.join("bad.pinot");
    fs::write(&bad_file, b"PNCH008\x00truncated_garbage").unwrap();
    let good_dir = tmp.0.join("good");
    fs::create_dir_all(&good_dir).unwrap();
    write_multi_chunk_session(&good_dir, 555, 1);

    let cbad = CString::new(bad_file.as_os_str().as_bytes()).unwrap();
    let cgood = CString::new(good_dir.as_os_str().as_bytes()).unwrap();
    unsafe {
        let loader = th_play_loader_new();
        let fd = th_play_loader_fd(loader);
        let g1 = th_play_loader_open(loader, cbad.as_ptr(), 0);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut play = std::ptr::null_mut();
        let mut status = 0;
        let mut got_gen = 0u64;
        loop {
            assert!(libc::poll(&mut pfd, 1, 5000) > 0);
            if th_play_loader_take(loader, &mut play, &mut status, &mut got_gen) == 1 {
                break;
            }
        }
        assert_eq!(got_gen, g1);
        assert_ne!(status, 0);
        assert!(play.is_null());
        assert!(!th_play_loader_busy(loader));

        // Subsequent valid load on the same loader succeeds cleanly.
        let g2 = th_play_loader_open(loader, cgood.as_ptr(), 0);
        loop {
            assert!(libc::poll(&mut pfd, 1, 5000) > 0);
            if th_play_loader_take(loader, &mut play, &mut status, &mut got_gen) == 1 {
                break;
            }
        }
        assert_eq!(got_gen, g2);
        assert_eq!(status, 0);
        assert!(!play.is_null());
        th_play_close(play);
        th_play_loader_free(loader);
    }
}

#[test]
fn refresh_incremental_extends_tail_and_signals_reload_on_truncation() {
    let tmp = TempDir::new("refresh-incr");
    let mut writer = ChunkWriter::new(&tmp.0, 777).unwrap();
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    for b in 0..10u64 {
        vt.feed(&mut rec, b"line\r\n");
        let f = rec.commit_beat(b).unwrap();
        writer.append(&rec, &f).unwrap();
    }
    let cpath = CString::new(tmp.0.as_os_str().as_bytes()).unwrap();
    let mut play = std::ptr::null_mut();
    unsafe {
        assert_eq!(th_play_open(cpath.as_ptr(), &mut play), 0);
        let (mut orig1, mut end1) = (0u64, 0u64);
        assert_eq!(th_play_range(play, &mut orig1, &mut end1), 0);

        // Append more beats: incremental refresh succeeds with needs_reload == false.
        for b in 10..20u64 {
            vt.feed(&mut rec, b"more\r\n");
            let f = rec.commit_beat(b).unwrap();
            writer.append(&rec, &f).unwrap();
        }
        let mut needs_reload = true;
        assert_eq!(th_play_refresh_incremental(play, &mut needs_reload), 0);
        assert!(!needs_reload);
        let (mut orig2, mut end2) = (0u64, 0u64);
        assert_eq!(th_play_range(play, &mut orig2, &mut end2), 0);
        assert!(end2 > end1);

        // Seal & rewrite (generation/size change): signals needs_reload == true without blocking.
        writer.seal().unwrap();
        assert_eq!(th_play_refresh_incremental(play, &mut needs_reload), 0);
        assert!(needs_reload);
        th_play_close(play);
    }
}

#[test]
fn incremental_rollovers_keep_the_decoded_prefix_and_unseen_beats() {
    let tmp = TempDir::new("rollover");
    let mut writer = ChunkWriter::new(&tmp.0, 777).unwrap();
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    let mut append = |writer: &mut ChunkWriter, beat| {
        for i in 0..20 {
            vt.feed(
                &mut rec,
                format!("{beat} {i} {}\r\n", "x".repeat(64)).as_bytes(),
            );
        }
        let f = rec.commit_beat(beat).unwrap();
        writer.append(&rec, &f).unwrap();
    };
    for b in 0..80 {
        append(&mut writer, b);
    }
    let cpath = CString::new(tmp.0.as_os_str().as_bytes()).unwrap();
    let mut play = std::ptr::null_mut();
    unsafe {
        assert_eq!(th_play_open(cpath.as_ptr(), &mut play), 0);
        let first = (&(*play).0.player.archive.blocks)[0].records.as_ptr();
        let mut needs_reload = true;
        for window in 1..=4 {
            // Leave one beat unread, except on the second rollover. That
            // window promotes an already observed diff to a spare keyframe.
            if window != 2 {
                append(&mut writer, (window - 1) * 3840 + 80);
            }
            append(&mut writer, window * 3840);
            if window == 3 {
                for b in 1..80 {
                    append(&mut writer, window * 3840 + b);
                }
                continue; // catch up through a whole intervening sealed file
            }
            assert_eq!(th_play_refresh_incremental(play, &mut needs_reload), 0);
            assert!(!needs_reload, "rollover {window}");
            assert_eq!(
                (&(*play).0.player.archive.blocks)[0].records.as_ptr(),
                first
            );
            let (fresh, _) = super::open(&tmp.0).unwrap();
            let cached = &(*play).0.player.archive;
            assert_eq!(cached.total_beats, fresh.total_beats);
            assert_eq!(cached.logical.lines, fresh.logical.lines);
            assert_eq!(cached.blocks, fresh.blocks);
            let reopened = crate::pinot::player::PinotPlayer::from_archive(fresh);
            assert_eq!((*play).0.player.kf_ordinals, reopened.kf_ordinals);
            assert_eq!((*play).0.player.held, reopened.held);
            for b in 1..80 {
                append(&mut writer, window * 3840 + b);
            }
            assert_eq!(th_play_refresh_incremental(play, &mut needs_reload), 0);
            assert!(!needs_reload);
        }
        th_play_close(play);
    }
}

#[test]
fn incremental_refresh_rejects_changed_middle_chunks_even_when_the_tail_grows() {
    for replace in [false, true] {
        let tmp = TempDir::new("changed-prefix");
        let mut writer = ChunkWriter::new(&tmp.0, 42).unwrap();
        let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
        let mut vt = PinotVt::new(24, 80);
        let mut append = |writer: &mut ChunkWriter, b| {
            vt.feed(&mut rec, format!("row {b}\r\n").as_bytes());
            let f = rec.commit_beat(b).unwrap();
            writer.append(&rec, &f).unwrap();
        };
        for b in 0..3 {
            append(&mut writer, b);
            writer.seal().unwrap();
        }
        let cpath = CString::new(tmp.0.as_os_str().as_bytes()).unwrap();
        let mut play = std::ptr::null_mut();
        unsafe {
            assert_eq!(th_play_open(cpath.as_ptr(), &mut play), 0);
            let middle = tmp.0.join(format!("1_{:x}", crate::pinot::BEAT_NS));
            if replace {
                let temp = tmp.0.join("replacement");
                fs::copy(&middle, &temp).unwrap();
                fs::rename(temp, middle).unwrap();
            } else {
                fs::File::options()
                    .write(true)
                    .open(middle)
                    .unwrap()
                    .set_len(10)
                    .unwrap();
            }
            for b in 3..20 {
                append(&mut writer, b);
            }
            let mut needs_reload = false;
            assert_eq!(th_play_refresh_incremental(play, &mut needs_reload), 0);
            assert!(needs_reload);
            assert_eq!((*play).0.player.archive.total_beats, 3);
            th_play_close(play);
        }
    }
}

#[test]
fn appended_chunks_do_not_read_sealed_prefix_payloads() {
    use std::cell::Cell;
    let tmp = TempDir::new("sealed-prefix");
    let mut writer = ChunkWriter::new(&tmp.0, 999).unwrap();
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    let mut append = |b| {
        vt.feed(&mut rec, format!("row {b}\r\n").as_bytes());
        let f = rec.commit_beat(b).unwrap();
        writer.append(&rec, &f).unwrap();
        writer.seal().unwrap();
    };
    for b in 0..100 {
        append(b);
    }
    let before = ChunkList::open(&tmp.0).unwrap();
    let (archive, _, mut tail) = super::linked::receive(
        |at, buf| before.read(at, buf).map_err(|_| Error::Io),
        before.size,
        Some(&tmp.0),
    )
    .unwrap();
    let mut player = crate::pinot::player::PinotPlayer::from_archive(archive);
    let cpath = CString::new(tmp.0.as_os_str().as_bytes()).unwrap();
    let mut play = std::ptr::null_mut();
    unsafe { assert_eq!(th_play_open(cpath.as_ptr(), &mut play), 0) };
    for b in 100..103 {
        append(b);
    }
    let after = ChunkList::open(&tmp.0).unwrap();
    assert!(matches!(
        after.change_since(&before),
        super::linked::Change::Append
    ));
    let read = Cell::new(0);
    tail.refresh(&mut player, after.size, |at, buf| {
        // One length prefix may be checked at every file boundary.
        assert!(at >= before.size || buf.len() == 8);
        read.set(read.get() + buf.len() as u64);
        after.read(at, buf).map_err(|_| Error::Io)
    })
    .unwrap();
    assert!(read.get() <= after.size - before.size + 4 * 8);
    assert_eq!(player.archive.total_beats, 103);
    unsafe {
        let mut needs_reload = true;
        assert_eq!(th_play_refresh_incremental(play, &mut needs_reload), 0);
        assert!(!needs_reload);
        assert_eq!(
            (*play).0.player.archive.logical.lines,
            player.archive.logical.lines
        );
        th_play_close(play);
    }
}
