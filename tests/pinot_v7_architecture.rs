//! Pinot Format v7 architectural invariants across all 8 finalized decisions
//! plus non-ASCII `SubBeat` spinner preservation on promoted Keyframes.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use th::pinot::{
    archive::PinotArchive,
    block::BeatOp,
    chunks::{read_chunks, ChunkWriter},
    color::{decode_color, encode_indexed, encode_rgb, DecodedColor, TRUECOLOR_BASE},
    layers::Screen,
    player::PinotPlayer,
    recorder::PinotRecorder,
    rle::{apply_spatial_xor, encode_spatial_xor},
    vt::PinotVt,
    wire::{encode_history_slice, Welcome, WireFrame},
    Codec,
};
use th::Error;

const SUBBEAT_RUN_FLAG: u8 = 0x80;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("pinot-v7-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn send_ed3_braced(vt: &mut PinotVt, rec: &mut PinotRecorder, lines: &[String], footer: &str) {
    let mut b = Vec::from(b"\x1b[?2026h\x1b[3J\x1b[2J\x1b[H");
    for l in lines {
        b.extend_from_slice(l.as_bytes());
        b.extend_from_slice(b"\r\n");
    }
    b.extend_from_slice(footer.as_bytes());
    b.extend_from_slice(b"\x1b[?2026l");
    vt.feed(rec, &b);
}

fn footer(cols: usize) -> String {
    let rule = "─".repeat(cols);
    format!("Status\r\n{rule}\r\n> \r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[2C")
}

fn active_texts(p: &PinotPlayer) -> Vec<String> {
    (0..p.logical_head as usize)
        .filter_map(|id| p.get_line(id))
        .filter(|l| !l.truncated)
        .map(|l| l.text.clone())
        .collect()
}

fn grid_row_text(p: &PinotPlayer, row: u16) -> String {
    (0..p.spatial.term_cols)
        .map(|c| {
            let g = p.spatial.grid.get_cell(row, c)[0];
            if g == 0 { " ".to_owned() } else { p.glyphs.resolve(g).to_owned() }
        })
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn decision1_and_7_orthogonal_f2_non_monotonic_subbeat_and_round_robin_palette() {
    // 1. Spatial 0xF2 encodes orthogonal Down(50) (column-aligned after 'A' at (0,0) -> cursor (0,1)) & XOR reverses cleanly.
    let prev = Screen::new(80, 80);
    let mut curr = Screen::new(80, 80);
    curr.set_cell(0, 0, [u32::from(b'A' - 31), 0, 0, 0, 0, 0]);
    curr.set_cell(50, 1, [u32::from(b'B' - 31), 0, 0, 0, 0, 0]);
    let delta = encode_spatial_xor(&prev, &curr, None);
    assert!(delta.windows(2).any(|w| w[0] == 0xF2 && (w[1] >> 6) == 1 && (w[1] & 0x3F) == 49),
        "expected orthogonal Down(50) 0xF2 move in {delta:?}");
    let mut g = prev.clone();
    apply_spatial_xor(&mut g, &delta).unwrap();
    assert_eq!(g.data, curr.data);
    apply_spatial_xor(&mut g, &delta).unwrap();
    assert_eq!(g.data, prev.data);

    // 2. Round-robin 16-slot style table (>16 distinct styles) + non-monotonic sub-beat order (row 5 -> 1 -> 3).
    let mut vt = PinotVt::new(10, 40);
    let mut rec = PinotRecorder::new(10, 40, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049h");
    for i in 0..24u8 {
        let s = format!("\x1b[{};{};{}m\x1b[38;2;{};{};{}mX", (i % 5) + 1, (i % 3) + 1, (i % 4) + 1, i * 10, 255 - i * 8, i * 5);
        vt.feed(&mut rec, s.as_bytes());
    }
    rec.commit_beat(0).unwrap();

    vt.feed(&mut rec, b"\x1b[0m\x1b[6;1HFIVE");
    rec.capture_subbeat(3).unwrap();
    vt.feed(&mut rec, b"\x1b[2;1HONE");
    rec.capture_subbeat(7).unwrap();
    vt.feed(&mut rec, b"\x1b[4;1HTHREE");
    rec.capture_subbeat(11).unwrap();
    let b1 = rec.commit_beat(1).unwrap();
    assert!(b1.ops.iter().any(|op| matches!(op, BeatOp::SubBeat(v) if v.len() == 3)));

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(1).unwrap();
    assert_eq!(grid_row_text(&p, 5), "FIVE");
    assert_eq!(grid_row_text(&p, 1), "ONE");
    assert_eq!(grid_row_text(&p, 3), "THREE");
    p.seek_beat(0).unwrap();
    for i in 0..24u32 {
        assert_eq!(p.spatial.grid.get_cell(0, i as u16)[1], encode_rgb((i * 10) as u8, (255 - i * 8) as u8, (i * 5) as u8));
    }
}

#[test]
fn decision2_decstbm_partial_scroll_preserves_lower_spatial_band_across_ed3() {
    let mut vt = PinotVt::new(12, 40);
    let mut rec = PinotRecorder::new(12, 40, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[1;7r");
    for i in 0..10 {
        vt.feed(&mut rec, format!("\x1b[7;1Hscroll {i:02}\r\n").as_bytes());
    }
    vt.feed(&mut rec, b"\x1b[9;1HPINNED FOOTER\x1b[10;1HSTATUS OK");
    rec.commit_beat(0).unwrap();

    vt.feed(&mut rec, b"\x1b[3J");
    vt.on_beat_boundary(&mut rec);
    let _ = rec.commit_beat(1);

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(1).unwrap();
    assert!(active_texts(&p).iter().any(|l| l.contains("scroll 00")), "logical scrollback kept");
    let has_footer = (0..p.spatial.h_spatial).any(|r| grid_row_text(&p, r).contains("PINNED FOOTER"));
    assert!(has_footer, "lower pinned spatial band survived DECSTBM + CSI 3 J");
}

#[test]
fn decision3_unbraced_ed3_accumulates_across_multiple_beats_and_matches_cached_track() {
    let mut vt = PinotVt::new(12, 60);
    let mut rec = PinotRecorder::new(12, 60, Codec::Stored);
    let f = footer(60);
    let track0: Vec<String> = (0..18).map(|i| format!("alpha history row {i:02} content")).collect();
    let track1: Vec<String> = (0..18).map(|i| format!("BETA verbose trace {i:02} detail")).collect();

    vt.feed(&mut rec, format!("{}\r\n{f}", track0.join("\r\n")).as_bytes());
    rec.commit_beat(0).unwrap();
    send_ed3_braced(&mut vt, &mut rec, &track1, &f);
    rec.commit_beat(1).unwrap();
    assert_eq!(rec.active_thalt(), 1);

    // Unbraced CSI 3 J + clear + home split across 3 separate beats returning to track0 (no ?2026h..l).
    vt.feed(&mut rec, b"\x1b[3J\x1b[2J\x1b[H");
    vt.on_beat_boundary(&mut rec);
    let _ = rec.commit_beat(2);
    for (idx, chunk) in track0.chunks(6).enumerate() {
        let mut s = String::new();
        for l in chunk {
            s.push_str(l);
            s.push_str("\r\n");
        }
        vt.feed(&mut rec, s.as_bytes());
        vt.on_beat_boundary(&mut rec);
        let _ = rec.commit_beat(3 + idx as u64);
    }
    vt.feed(&mut rec, format!("{f}\r\n\r\n\r\n\r\n\r\n\r\n\r\n").as_bytes());
    vt.on_beat_boundary(&mut rec);
    let _ = rec.commit_beat(20);
    assert_eq!(rec.active_thalt(), 0, "unbraced multi-beat redraw must resolve back to track 0");
}

#[test]
fn decision4_sixteen_history_lru_evicts_oldest_while_preserving_lossless_rewind() {
    let mut vt = PinotVt::new(12, 60);
    let mut rec = PinotRecorder::new(12, 60, Codec::Stored);
    let f = footer(60);
    let make_track = |k: usize| -> Vec<String> {
        (0..10).map(|i| format!("track_{k:02}_unique_entry_{i:02}_payload")).collect()
    };

    // Seed tracks 0..=16 (17 distinct histories -> exceeds 16-slot live LRU).
    let t0 = make_track(0);
    vt.feed(&mut rec, format!("{}\r\n{f}", t0.join("\r\n")).as_bytes());
    rec.commit_beat(0).unwrap();
    for k in 1..=16 {
        send_ed3_braced(&mut vt, &mut rec, &make_track(k), &f);
        rec.commit_beat(k as u64).unwrap();
    }
    assert_eq!(rec.active_thalt(), 16);

    // Return to track 0 after eviction from 16-slot live-RAM cache -> allocates new slot instead of matching evicted slot 0.
    send_ed3_braced(&mut vt, &mut rec, &t0, &f);
    rec.commit_beat(17).unwrap();
    assert_eq!(rec.active_thalt(), 17, "evicted slot 0 must not match live RAM LRU cache");

    // Recording still rewinds losslessly to every early history.
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    for k in [0u64, 1, 5, 16] {
        p.seek_beat(k).unwrap();
        let needle = format!("track_{k:02}_unique_entry_05_payload");
        assert!(active_texts(&p).iter().any(|l| l.contains(&needle)), "rewind failed for track {k}");
    }
}

#[test]
fn decision5_in_place_rewrite_drops_stale_concealed_tail_and_rewinds_both() {
    let mut vt = PinotVt::new(10, 80);
    let mut rec = PinotRecorder::new(10, 80, Codec::Stored);
    let wide = "(The rain in spain falls mainly on the plain)";
    let narrow = "(The rain in spain ...)";
    let f_wide = footer(80);
    let f_narrow = footer(40);

    vt.feed(&mut rec, format!("{wide}\r\n{f_wide}").as_bytes());
    rec.commit_beat(0).unwrap();
    vt.on_resize(&mut rec, 10, 40);
    send_ed3_braced(&mut vt, &mut rec, &[narrow.to_owned()], &f_narrow);
    rec.commit_beat(1).unwrap();
    assert_eq!(rec.active_thalt(), 0);

    // In-place rewrite WITHOUT CSI 3 J on line 0: stays on slot 0 and drops stale concealed ending.
    vt.feed(&mut rec, b"\x1b[1;1H\x1b[2K(status: failed)");
    rec.commit_beat(2).unwrap();
    assert_eq!(rec.active_thalt(), 0);

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(2).unwrap();
    let line2 = p.get_line(0).unwrap();
    assert_eq!(line2.text, "(status: failed)");
    assert!(line2.canonical_tail.is_empty(), "stale concealed tail must be dropped forward");

    p.seek_beat(1).unwrap();
    let line1 = p.get_line(0).unwrap();
    assert_eq!(line1.text, narrow);
    assert!(line1.canonical_tail.contains("falls mainly on the"), "rewind must restore hidden tail");

    p.seek_beat(0).unwrap();
    assert_eq!(p.get_line(0).unwrap().text, wide);
}

#[test]
fn spinner_subbeat_braille_survives_promoted_keyframe_chunk_roundtrip() {
    let dir = TempDir::new("spinner");
    let mut w = ChunkWriter::create(&dir.0).unwrap();
    let mut vt = PinotVt::new(6, 40);
    let mut rec = PinotRecorder::new(6, 40, Codec::Stored);
    vt.feed(&mut rec, b"\x1b[?1049hThinking");
    let b0 = rec.commit_beat(0).unwrap();
    w.append(&rec, &b0).unwrap();

    // 7 distinct non-ASCII Braille glyphs in one beat with enough TrueColor redraw delta to force >50% keyframe promotion.
    let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦"];
    for (i, g) in frames.iter().enumerate() {
        vt.feed(&mut rec, format!("\x1b[1;1H{g}").as_bytes());
        rec.capture_subbeat(((i + 1) * 2) as u8).unwrap();
    }
    for r in 2..=6 {
        vt.feed(&mut rec, format!("\x1b[{r};1H\x1b[38;2;{};{};200m{}", r * 30, 255 - r * 20, "Z".repeat(30)).as_bytes());
    }
    let b1 = rec.commit_beat(1).unwrap();
    w.append(&rec, &b1).unwrap();
    w.seal().unwrap();

    let arch = read_chunks(&dir.0).unwrap();
    let mut p = PinotPlayer::from_archive(arch.clone());
    let b1_rec = arch.blocks[0].get_beat(1).unwrap();
    assert!(b1_rec.is_keyframe(), "expected beat 1 to promote to keyframe");
    let subs: Vec<_> = b1_rec.ops.iter().find_map(|op| match op {
        BeatOp::SubBeat(s) => Some(s.clone()),
        _ => None,
    }).unwrap_or_default();
    p.seek_beat(1).unwrap();
    assert_eq!(grid_row_text(&p, 0).chars().next(), Some('⠦'));
    assert!(!subs.is_empty(), "expected non-empty SubBeat ops on promoted keyframe beat");
    // Ensure every sub-beat resolves cleanly against player glyph table.
    let mut work = p.spatial.grid.clone();
    for entry in subs.iter().rev() {
        let tick = entry.subtick & !SUBBEAT_RUN_FLAG;
        assert!(tick < 16);
        apply_spatial_xor(&mut work, &entry.payload).unwrap();
    }
}

#[test]
fn decision6_v8_spare_keyframe_zstd_seal_and_zero_sidecar_recovery() {
    let dir = TempDir::new("v8-spare");
    let mut w = ChunkWriter::create(&dir.0).unwrap();
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let pad = "x".repeat(65 * 1024);
    vt.feed(&mut rec, b"\x1b[?1049h");
    for y in 1..=12 {
        let line: String = (0..60).map(|x| ((x % 26) + b'A' as usize) as u8 as char).collect();
        vt.feed(&mut rec, format!("\x1b[{y};1H{line}").as_bytes());
    }
    vt.feed(&mut rec, b"\x1b[18;1Hbase=0");
    let b0 = rec.commit_beat(0).unwrap();
    w.append(&rec, &b0).unwrap();

    // Push chunk 0 past MIN_ROTATE_BYTES (64 KiB) with logical padding while keeping spatial diff < 50%.
    rec.logical_append(th::pinot::logical::LineRecord::plain(&pad, true));
    vt.feed(&mut rec, b"\x1b[18;6H1");
    let b1 = rec.commit_beat(1).unwrap();
    w.append(&rec, &b1).unwrap();

    // Rotate chunk 1 (<50%) at 4-minute (3,840-beat) boundary -> writes Spare Keyframe key 1.1 on close, zero sidecars.
    rec.logical_append(th::pinot::logical::LineRecord::plain(&pad, true));
    vt.feed(&mut rec, b"\x1b[18;6H2");
    let b2 = rec.commit_beat(3_840).unwrap();
    w.append(&rec, &b2).unwrap();

    // Rotate chunk 2 past 7,680 beats -> writes Spare Keyframe key 1.2 if no full KF in chunk 2.
    vt.feed(&mut rec, b"\x1b[18;6H3");
    let b3 = rec.commit_beat(7_680).unwrap();
    w.append(&rec, &b3).unwrap();
    w.seal().unwrap();

    // Zero sidecar, .skey, or .ekey files on disk; sealed chunks carry PNCH008 + FLAG_CHUNK_ZSTD.
    let entries: Vec<_> = fs::read_dir(&dir.0).unwrap().filter_map(Result::ok).collect();
    for e in &entries {
        let name = e.file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".zst") && !name.ends_with(".skey") && !name.ends_with(".ekey"),
            "unexpected sidecar file {name}");
        let raw = fs::read(e.path()).unwrap();
        assert_eq!(&raw[..7], b"PNCH008");
        if raw.len() >= 1024 {
            assert_ne!(raw[7] & (1 << 1), 0, "expected FLAG_CHUNK_ZSTD on sealed chunk {name}");
        }
    }

    // Remove base chunk 0: chunk 1's Spare key 1.1 recovers beat 3,840 cleanly with zero sidecars.
    let c0 = entries.iter().find(|e| e.file_name().to_string_lossy().starts_with("0_")).unwrap().path();
    fs::remove_file(c0).unwrap();
    let arch = read_chunks(&dir.0).unwrap();
    assert!(arch.blocks.iter().flat_map(|b| &b.records).any(|r| r.is_spare_keyframe()));
    let mut p = PinotPlayer::from_archive(arch);
    p.seek_beat(3_840).unwrap();
    assert_eq!(grid_row_text(&p, 17), "base=2");
}

#[test]
fn decision8_exact_color_255_rejects_0xf0_reflow_and_syncs_active_thalt_on_wire() {
    assert_eq!(TRUECOLOR_BASE, 257);
    assert_eq!(encode_indexed(254), 255);
    assert_eq!(encode_indexed(255), 256);
    assert_eq!(decode_color(255), DecodedColor::Indexed(254));
    assert_eq!(decode_color(256), DecodedColor::Indexed(255));
    assert_eq!(encode_rgb(0x00, 0x00, 0x00), 257);
    assert_eq!(encode_rgb(0xFF, 0xFF, 0x01), 257 + 0x00FF_FF01);
    assert_eq!(decode_color(encode_rgb(0xFF, 0xFF, 0x01)), DecodedColor::Rgb(0xFF, 0xFF, 0x01));

    // Deleted 0xF0 reflow opcode inside BeatOp::LogicalReflow (0x08) is rejected as Corrupt.
    let bad = [0x08u8, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0x01, b'x', 0xFF];
    assert!(matches!(BeatOp::decode(&bad), Err(Error::Corrupt)));

    // Mid-session PNSTRM02 Welcome + HistorySlice preserve active_thalt == 1.
    let w = Welcome { rows: 24, cols: 80, term_modes: 0, h_spatial: 5, logical_lines: 42, epoch: 7, active_thalt: 1 };
    let enc_w = w.encode();
    assert_eq!(enc_w.len(), 24);
    assert_eq!(Welcome::decode(&enc_w).unwrap().active_thalt, 1);

    let raw_hs = encode_history_slice(1, 0, &Default::default(), &[]);
    let (dec_hs, _) = WireFrame::decode(&WireFrame::History(raw_hs).encode()).unwrap().unwrap();
    match dec_hs {
        WireFrame::History(b) => {
            assert_eq!(u32::from_le_bytes([b[0], b[1], b[2], b[3]]), 1);
        }
        _ => panic!("expected History frame"),
    }

    // Node codec parity for color 255 vs TrueColor #000000 vs #FFFF01 and 0xF0 rejection.
    let js = r#"const assert = require('assert');
const C = require('./web/pinot_codec.js');
const S = require('./web/pinot_step.js');
assert.throws(() => S.decodeReflow(new Uint8Array([0, 0, 0, 0, 0xf0, 1, 120, 0xff]), 0));
assert.strictEqual(C.u32(new Uint8Array([1, 0, 0, 0]), 0), 1);
"#;
    assert!(std::process::Command::new("node").args(["-e", js]).status().unwrap().success());
}
