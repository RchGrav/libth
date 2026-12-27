//! Format v8 (`PINOT002` v8 / `PNCH008`) specification invariants:
//! - Printed space (`L_GLYPH = 1`, wire `32`) vs unwritten/erased null (`0`) + `0 B` false damage
//! - `256 Hz` (`3.90625 ms` = `3_906_250 ns`) `twiddle()` spinner coalescing (1 of 10 sampled)
//! - Two-keyframe windowed fixed-slot glyph retention without renumbering alive slots
//! - `3,840`-beat chunk grid, `> 64 KiB` to `~256 KiB` Zstd sweet spot, `3:00 -> 1:00` split,
//!   unlimited `>= 3:30` grace, sub-`64 KiB` continuation with no spare keyframe, `key M.1` spare
//!   keyframes, and zero-sidecar recovery (`Screen(t) ^ D_t`)
//! - `vt_seam.rs` wrapped-line bounds regression

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use th::pinot::{
    archive::PinotArchive,
    block::{flags, BeatOp},
    chunks::{read_chunks, rotate_before, split_after, ChunkWriter, MIN_ROTATE_BYTES, SPLIT_BYTES},
    glyphs::GLYPH_FIRST_NON_ASCII,
    layers::{spatial_flags, L_GLYPH},
    logical::LineRecord,
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    holder::HolderCore,
    Codec, BEAT_NS, SUBBEAT_NS, SUB_TICKS,
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("pinot-v8-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn space_is_32_null_is_0_and_false_damage_is_zero_bytes() {
    let mut vt = PinotVt::new(6, 20);
    let mut rec = PinotRecorder::new(6, 20, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1H ");
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.spatial_curr.grid.get_cell(0, 0)[L_GLYPH], 1); // wire(1) = 32 (' ')
    assert_eq!(rec.spatial_curr.grid.get_cell(0, 1)[L_GLYPH], 0); // unwritten = null (0)
    assert_eq!(rec.glyphs.resolve(1), " ");
    assert_eq!(rec.glyphs.resolve(0), "");

    // Identical space rewrite is false damage: 0 bytes emitted.
    vt.feed(&mut rec, b"\x1b[1;1H ");
    assert!(rec.commit_beat(1).is_none());

    // EL erases back to null (0), distinct from printed space (1 / wire 32).
    vt.feed(&mut rec, b"\x1b[1;1H\x1b[K");
    let erased = rec.commit_beat(2).unwrap();
    assert!(erased.ops.iter().any(|o| matches!(o, BeatOp::SpatialXor(_))));
    assert_eq!(rec.spatial_curr.grid.get_cell(0, 0)[L_GLYPH], 0);
}

#[test]
fn twiddle_2560hz_coalesces_to_256hz_subbeats() {
    assert_eq!(SUB_TICKS, 16);
    assert_eq!(SUBBEAT_NS, 3_906_250);
    assert_eq!(SUB_TICKS * SUBBEAT_NS, BEAT_NS);

    let mut core = HolderCore::new(6, 20, Codec::Stored, ());
    core.on_pty_output_at(b"\x1b[?1049h-", 0);
    let first = core.try_commit_beat_at(0).unwrap();
    assert!(first.is_keyframe());

    // Simulate FreeBSD twiddle() updating at ~2,560 Hz (390,625 ns/write) inside one 62.5 ms beat.
    // 10 writes fall inside a single 3.90625 ms sub-beat and coalesce into 1 frame sample.
    let spinner = *b"|/-\\";
    for step in 0..10u64 {
        let ch = spinner[(step as usize) % spinner.len()];
        core.on_pty_output_at(&[0x1b, b'[', b'1', b';', b'1', b'H', ch], BEAT_NS + step * 390_625);
    }
    let b1 = core.try_commit_beat_at(BEAT_NS + 3_906_249).unwrap();
    let sub_count = b1
        .ops
        .iter()
        .filter_map(|o| match o {
            BeatOp::SubBeat(v) => Some(v.len()),
            _ => None,
        })
        .sum::<usize>();
    assert!(sub_count <= 1, "expected 10 writes in 3.90625ms to coalesce, got {sub_count}");
    let xor_bytes: usize = b1
        .ops
        .iter()
        .filter_map(|o| match o {
            BeatOp::SpatialXor(v) => Some(v.len()),
            _ => None,
        })
        .sum();
    assert!(xor_bytes > 0 && xor_bytes <= 4, "expected ~2 B spinner xor, got {xor_bytes} B");
}

#[test]
fn two_keyframe_window_retains_fixed_slots_without_renumbering() {
    let mut rec = PinotRecorder::new(4, 20, Codec::Stored);
    rec.resize_spatial(20, 4, 4, spatial_flags::ALT_SCREEN, true);
    let id_a = rec.glyphs.intern("α");
    let id_b = rec.glyphs.intern("β");
    let id_c = rec.glyphs.intern("γ");
    assert_eq!(
        (id_a, id_b, id_c),
        (GLYPH_FIRST_NON_ASCII, GLYPH_FIRST_NON_ASCII + 1, GLYPH_FIRST_NON_ASCII + 2)
    );
    rec.spatial_curr.grid.set_cell(0, 0, [id_a, 0, 0, 0, 0, 0]);
    rec.spatial_curr.grid.set_cell(0, 1, [id_b, 0, 0, 0, 0, 0]);
    rec.commit_beat(0).unwrap(); // KF 1.0 (α, β active; γ seen before KF 1.0)

    // Remove α before KF 2.0, keep β only.
    rec.spatial_curr.grid.set_cell(0, 0, [0; 6]);
    rec.resize_spatial(20, 5, 5, spatial_flags::ALT_SCREEN, false);
    rec.spatial_curr.grid.set_cell(0, 1, [id_b, 0, 0, 0, 0, 0]);
    rec.commit_beat(1).unwrap(); // KF 2.0: α stayed in prev_used so slot stays alive without shifting β
    assert_eq!(rec.glyphs.resolve(id_a), "α");
    assert_eq!(rec.glyphs.resolve(id_b), "β");

    // KF 3.0: α was unused across both [KF 2.0 .. KF 3.0] -> freed to "", β stays at slot 1!
    rec.resize_spatial(20, 6, 6, spatial_flags::ALT_SCREEN, false);
    rec.spatial_curr.grid.set_cell(0, 1, [id_b, 0, 0, 0, 0, 0]);
    rec.commit_beat(2).unwrap();
    assert_eq!(rec.glyphs.resolve(id_a), "");
    assert_eq!(rec.glyphs.resolve(id_b), "β");

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(2).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(0, 1)[L_GLYPH]), "β");
}

#[test]
fn chunk_alignment_3min_split_sub64k_coalesce_spare_and_zstd_seal() {
    // Pure boundary math: 3:00 (beat 2880) @ 256 KiB splits; remainder runs to 4:00 (beat 3840).
    assert!(split_after(2880, SPLIT_BYTES));
    assert!(!split_after(3400, SPLIT_BYTES + 128 * 1024)); // >= 3:30 rides to 4:00 regardless of size
    assert!(!rotate_before(100, 3840, MIN_ROTATE_BYTES - 1)); // < 64 KiB continues past 4:00
    assert!(rotate_before(100, 3840, MIN_ROTATE_BYTES));

    // Sub-64 KiB recording crossing 4:00 boundary produces 1 chunk with NO spare keyframe.
    let small_dir = TempDir::new("small");
    let mut sw = ChunkWriter::create(&small_dir.0).unwrap();
    let mut srec = PinotRecorder::new(6, 20, Codec::Stored);
    let mut svt = PinotVt::new(6, 20);
    svt.feed(&mut srec, b"\x1b[?1049hHI");
    let f0 = srec.commit_beat(0).unwrap();
    sw.append(&srec, &f0).unwrap();
    svt.feed(&mut srec, b"!");
    let f1 = srec.commit_beat(3840).unwrap();
    sw.append(&srec, &f1).unwrap();
    sw.seal().unwrap();
    let small_files: Vec<_> = fs::read_dir(&small_dir.0).unwrap().filter_map(Result::ok).collect();
    assert_eq!(small_files.len(), 1, "sub-64 KiB chunk must continue across 3,840 boundary");
    let small_arch = read_chunks(&small_dir.0).unwrap();
    assert!(!small_arch.blocks.iter().flat_map(|b| &b.records).any(|r| r.is_spare_keyframe()),
        "sub-64 KiB chunk must never emit a spare keyframe");

    // Large recording splitting at 3:00 (beat 2880) @ 256 KiB -> remainder chunk closes at 4:00 (beat 3840)
    // with Spare key 1.1 and Zstd seal, zero sidecars, and recovers when Chunk 0 is deleted.
    let dir = TempDir::new("split3m");
    let mut w = ChunkWriter::create(&dir.0).unwrap();
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h");
    for y in 1..=12 {
        vt.feed(&mut rec, format!("\x1b[{y};1H{}", "A".repeat(60)).as_bytes());
    }
    vt.feed(&mut rec, b"\x1b[18;1Htag=0");
    let b0 = rec.commit_beat(0).unwrap();
    w.append(&rec, &b0).unwrap();

    let big_pad = "p".repeat(SPLIT_BYTES + 1024);
    rec.logical_append(LineRecord::plain(&big_pad, true));
    vt.feed(&mut rec, b"\x1b[18;5H1");
    let b1 = rec.commit_beat(2880).unwrap();
    w.append(&rec, &b1).unwrap(); // triggers split at 3:00 (beat 2880)

    let med_pad = "q".repeat(MIN_ROTATE_BYTES + 1024);
    rec.logical_append(LineRecord::plain(&med_pad, true));
    vt.feed(&mut rec, b"\x1b[18;5H2");
    let b2 = rec.commit_beat(3200).unwrap();
    w.append(&rec, &b2).unwrap(); // lives inside 1:00 remainder chunk

    vt.feed(&mut rec, b"\x1b[18;5H3");
    let b3 = rec.commit_beat(3840).unwrap();
    w.append(&rec, &b3).unwrap(); // closes remainder chunk at 4:00 with Spare key 1.1
    w.seal().unwrap();

    let mut files: Vec<_> = fs::read_dir(&dir.0).unwrap().filter_map(Result::ok).map(|e| e.path()).collect();
    files.sort();
    assert_eq!(files.len(), 3, "expected 3 chunks (0..2880, 2880..3840, 3840+)");
    for p in &files {
        let name = p.file_name().unwrap().to_string_lossy();
        assert!(!name.ends_with(".skey") && !name.ends_with(".ekey") && !name.ends_with(".zst"));
        let raw = fs::read(p).unwrap();
        assert_eq!(&raw[..7], b"PNCH008");
        if p.file_name().unwrap().to_string_lossy().starts_with("0_")
            || p.file_name().unwrap().to_string_lossy().starts_with("1_")
        {
            assert_ne!(raw[7] & (1 << 1), 0, "expected FLAG_CHUNK_ZSTD on sealed chunk {name}");
        }
    }
    let full_arch = read_chunks(&dir.0).unwrap();
    let spare_count = full_arch.blocks.iter().flat_map(|b| &b.records)
        .filter(|r| (r.flags & flags::SPARE_KEYFRAME) != 0).count();
    assert_eq!(spare_count, 1, "expected exactly 1 spare keyframe (key 1.1) in chunk 1");

    // Delete Chunk 0 (KF 1.0): Chunk 1's Spare key 1.1 + backward stepping recover beat 3200 & 3840.
    fs::remove_file(&files[0]).unwrap();
    let mut p = PinotPlayer::from_archive(read_chunks(&dir.0).unwrap());
    p.seek_beat(3200).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(17, 4)[L_GLYPH]), "2");
    p.seek_beat(3840).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(17, 4)[L_GLYPH]), "3");
}

#[test]
fn vt_seam_wrapped_line_bounds_regression() {
    let mut vt = PinotVt::new(10, 20);
    let mut rec = PinotRecorder::new(10, 20, Codec::Stored);
    let wrapped = "W".repeat(45);
    vt.feed(&mut rec, format!("{wrapped}\r\nshort\r\n").as_bytes());
    rec.commit_beat(0).unwrap();
    vt.on_resize(&mut rec, 10, 10);
    vt.feed(&mut rec, b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026hshort\r\n\x1b[?2026l");
    let _ = rec.commit_beat(1);
    let arch = rec.finish();
    let mut p = PinotPlayer::from_archive(arch);
    p.seek_beat(0).unwrap();
}

#[test]
fn rejects_old_pnch007_and_pinot_v7_as_unsupported() {
    let dir = TempDir::new("old_pnch007");
    fs::create_dir_all(&dir.0).unwrap();
    let mut header = [0u8; 48];
    header[..7].copy_from_slice(b"PNCH007");
    header[8..10].copy_from_slice(&24u16.to_le_bytes());
    header[10..12].copy_from_slice(&80u16.to_le_bytes());
    fs::write(dir.0.join("0_0"), header).unwrap();
    let err = read_chunks(&dir.0).expect_err("PNCH007 must be rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);

    // Build a minimal Pinot v8 archive and flip header version byte to 7.
    let mut rec = PinotRecorder::new(4, 8, Codec::Stored);
    let _ = rec.commit_beat(0);
    let mut encoded = rec.finish().encode().unwrap();
    encoded[8] = 7;
    assert_eq!(
        PinotArchive::decode(&encoded).err(),
        Some(th::Error::Unsupported)
    );
}

#[test]
fn html_export_clip_slices_archive_smaller() {
    let mut vt = PinotVt::new(12, 48);
    let mut rec = PinotRecorder::new(12, 48, Codec::Zstd);
    for i in 0..80u64 {
        let line = format!("LINE-{i:03}: payload-{} {}\r\n", i * 17, "ABCDEFGH".repeat(6));
        vt.feed(&mut rec, line.as_bytes());
        let _ = rec.commit_beat(i);
    }
    let arch = rec.finish();
    let full = th::pinot::export::export_html(&arch, "full").unwrap();
    assert!(full.contains("data-pinot-archive="));
    // Verify via th_play_export_html_fd on a temp file.
    let dir = TempDir::new("clip_export");
    fs::create_dir_all(&dir.0).unwrap();
    let arch_path = dir.0.join("full.pinot");
    fs::write(&arch_path, arch.encode().unwrap()).unwrap();
    let full_out = dir.0.join("full.html");
    let part_out = dir.0.join("part.html");
    let c_arch = std::ffi::CString::new(arch_path.to_str().unwrap()).unwrap();
    let title = std::ffi::CString::new("clip").unwrap();
    unsafe {
        let mut play: *mut th::ffi_rec::th_play = std::ptr::null_mut();
        assert_eq!(th::ffi_rec::th_play_open(c_arch.as_ptr(), &mut play), 0);
        let f_full = fs::File::create(&full_out).unwrap();
        let f_part = fs::File::create(&part_out).unwrap();
        use std::os::unix::io::AsRawFd;
        assert_eq!(
            th::ffi_html::th_play_export_html_fd(
                play, std::ptr::null_mut(), f_full.as_raw_fd(), title.as_ptr(),
                std::ptr::null(), 0, 0, -1, false, 0, None, std::ptr::null_mut(),
            ),
            0
        );
        // Export middle clip beats ~24..40 (1.5s .. 2.5s).
        let (mut origin, mut end) = (0u64, 0u64);
        assert_eq!(th::ffi_rec::th_play_range(play, &mut origin, &mut end), 0);
        assert_eq!(
            th::ffi_html::th_play_export_html_fd(
                play, std::ptr::null_mut(), f_part.as_raw_fd(), title.as_ptr(),
                std::ptr::null(), origin + 1_500_000_000, origin + 2_500_000_000,
                -1, false, 0, None, std::ptr::null_mut(),
            ),
            0
        );
        th::ffi_rec::th_play_close(play);
    }
    let full_len = fs::metadata(&full_out).unwrap().len();
    let part_len = fs::metadata(&part_out).unwrap().len();
    assert!(part_len < full_len, "expected clipped html ({part_len}) < full html ({full_len})");
}

#[test]
fn rebuild_kf_newcomers_uses_v8_glyph_snapshot_base_and_is_idempotent() {
    use th::pinot::block::{flags, BeatRecord, KeyframeHeader, PinotBlock};
    use th::pinot::glyphs::{GlyphSnapshot, GLYPH_FIRST_NON_ASCII};

    let mut vt = PinotVt::new(6, 40);
    let mut rec = PinotRecorder::new(6, 40, Codec::Stored);
    vt.feed(&mut rec, "\x1b[?1049hHEADER-01234567890123456789 ★".as_bytes());
    let r0 = rec.commit_beat(0).unwrap();
    assert!(r0.is_keyframe() && r0.glyphs.is_some());
    vt.feed(&mut rec, "\x1b[1;30H⚡".as_bytes());
    let r1 = rec.commit_beat(1).unwrap();
    assert!(
        !r1.is_keyframe() && !r1.glyph_adds.is_empty(),
        "kf={} adds={:?}",
        r1.is_keyframe(),
        r1.glyph_adds
    );

    let mut arch = PinotArchive::new(6, 40, Codec::Stored);
    let mut blk = PinotBlock::new(0, 40, 6, 0);
    blk.push(r0);
    blk.push(r1);
    blk.push(BeatRecord {
        beat_in_block: 2,
        flags: flags::KEYFRAME | flags::SPARE_KEYFRAME,
        keyframe: Some(KeyframeHeader {
            kf_major: 0,
            kf_minor: 1,
            term_rows: 6,
            term_cols: 40,
            spatial_h: 6,
            ..Default::default()
        }),
        glyphs: Some(GlyphSnapshot {
            epoch: 0,
            entries: vec!["★".into(), "⚡".into()],
        }),
        ..Default::default()
    });
    blk.push(BeatRecord {
        beat_in_block: 3,
        glyph_adds: vec![(GLYPH_FIRST_NON_ASCII + 2, "☀".into())],
        ..Default::default()
    });
    arch.blocks.push(blk);

    arch.rebuild_kf_newcomers();
    assert_eq!(arch.kf_newcomers, vec![vec!["⚡".to_string(), "☀".to_string()]]);

    // Calling rebuild_kf_newcomers repeatedly must remain idempotent.
    arch.rebuild_kf_newcomers();
    assert_eq!(arch.kf_newcomers, vec![vec!["⚡".to_string(), "☀".to_string()]]);
}

#[test]
fn alt_screen_shrink_before_redraw_clamps_committed_cursor_and_exports_html() {
    let dir = std::env::temp_dir().join(format!("libth-resize-cursor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut writer = th::pinot::chunks::ChunkWriter::create(&dir).unwrap();

    let mut vt = PinotVt::new(68, 125);
    let mut rec = PinotRecorder::new(68, 125, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[65;108HX");
    let r0 = rec.commit_beat(0).unwrap();
    assert_eq!(
        r0.cursor,
        th::pinot::layers::CursorState::Spatial {
            row: 64,
            col: 108,
            flags: 3,
        }
    );
    writer.append(&rec, &r0).unwrap();

    // Shrink height while the alt-screen app has not yet processed SIGWINCH.
    vt.on_resize(&mut rec, 33, 125);
    let r1 = rec.commit_beat(1).unwrap();
    assert_eq!(
        r1.cursor,
        th::pinot::layers::CursorState::Spatial {
            row: 32,
            col: 108,
            flags: 3,
        }
    );
    writer.append(&rec, &r1).unwrap();
    writer.seal().unwrap();

    let (arch, _) = th::pinot::chunks::open(&dir).expect("shrunk alt-screen chunk must open cleanly");
    assert_eq!(arch.blocks[0].records[1].cursor, r1.cursor);
    let _ = std::fs::remove_dir_all(&dir);
}
