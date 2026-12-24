//! Integration tests for §10.3 minimal fixes:
//! - §10.3.1: tight `h_spatial` + 3-line upward seam alignment on virtual scrolls
//! - §10.3.2: 3-case Stage-2 `ED 3` `thalt` routing (`thalt1`, `thalt2`, ...) & `2 B` `ThaltSwitch`
//! - §10.3.3: zero-retransmission `0xF3 CANONICAL_CUT`, single-send `0xF5 CANONICAL_EXTEND`,
//!   and `0xF2 INLINE_XOR`
//! - §10.3.4: multi-`thalt` canonical Search indexing (Rust + JS)

use th::pinot::{
    archive::PinotArchive,
    block::{BeatOp, BeatRecord},
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    Codec,
};

const CLEAR: &[u8] = b"\x1b[2J\x1b[3J\x1b[H";
const BEGIN: &[u8] = b"\x1b[?2026h";
const END: &[u8] = b"\x1b[?2026l";

fn active_visible_lines(p: &PinotPlayer) -> Vec<String> {
    (0..p.logical_head as usize)
        .filter_map(|id| p.get_line(id))
        .filter(|l| !l.truncated)
        .map(|l| l.text.clone())
        .collect()
}

fn send_ed3_frame(vt: &mut PinotVt, rec: &mut PinotRecorder, cols: u16, lines: &[String]) {
    let rule = "─".repeat(usize::from(cols));
    let mut buf = Vec::from(CLEAR);
    buf.extend_from_slice(BEGIN);
    for l in lines {
        buf.extend_from_slice(l.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    buf.extend_from_slice(format!("Status\r\n{rule}\r\n> \r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[2C").as_bytes());
    buf.extend_from_slice(END);
    vt.feed(rec, &buf);
}

fn stream_bytes(rec: &BeatRecord) -> Vec<u8> {
    let mut out = Vec::new();
    for op in &rec.ops {
        if let BeatOp::LogicalReflow { op, .. } = op {
            out.extend_from_slice(&op.stream);
        }
    }
    out
}

#[test]
fn wide_narrow_wide_conceal_reveal_sends_zero_known_tail_bytes() {
    let mut vt = PinotVt::new(24, 120);
    let mut rec = PinotRecorder::new(24, 120, Codec::Stored);

    let canonical = "The rain in Spain falls mainly on the plain";
    let narrowed = "The rain in Spain ...";
    let mut wide_lines = vec!["header line zero stays steady across resize".to_owned()];
    for i in 0..10 {
        wide_lines.push(format!("steady context line {i:02} anchors the session cleanly"));
    }
    wide_lines.push(canonical.to_owned());

    let mut narrow_lines = wide_lines.clone();
    *narrow_lines.last_mut().unwrap() = narrowed.to_owned();

    // Beat 0: full canonical line captured.
    vt.feed(&mut rec, format!("{}\r\n", wide_lines.join("\r\n")).as_bytes());
    vt.feed(&mut rec, format!("Status\r\n{}\r\n> \r\n{}\r\nesc to cancel\x1b[2A\r\x1b[2C", "─".repeat(120), "─".repeat(120)).as_bytes());
    rec.commit_beat(0).unwrap();

    // Beat 1: narrow -> must emit `0xF3 CONCEAL` with 0 concealed tail bytes on the wire.
    vt.on_resize(&mut rec, 24, 40);
    send_ed3_frame(&mut vt, &mut rec, 40, &narrow_lines);
    let b1 = rec.commit_beat(1).unwrap();
    let s1 = stream_bytes(&b1);
    assert!(s1.contains(&0xf3), "expected 0xF3 CANONICAL_CUT in {s1:02x?}");
    assert!(!String::from_utf8_lossy(&s1).contains("falls mainly"), "0xF3 retransmitted known tail bytes: {s1:?}");

    // Beat 2: widen -> must emit `0xF3 REVEAL` with 0 canonical tail bytes on the wire.
    vt.on_resize(&mut rec, 24, 120);
    send_ed3_frame(&mut vt, &mut rec, 120, &wide_lines);
    let b2 = rec.commit_beat(2).unwrap();
    let s2 = stream_bytes(&b2);
    assert!(s2.contains(&0xf3), "expected 0xF3 REVEAL in {s2:02x?}");
    assert!(!String::from_utf8_lossy(&s2).contains("falls mainly"), "0xF3 REVEAL retransmitted known tail bytes: {s2:?}");

    // Verify round-trip seeks across beats 0, 1, 2 (including canonical text retention).
    let encoded = rec.finish().encode().unwrap();
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&encoded).unwrap());
    for (beat, want) in [(2, canonical), (1, narrowed), (0, canonical), (1, narrowed), (2, canonical)] {
        p.seek_beat(beat).unwrap();
        let vis = active_visible_lines(&p);
        assert_eq!(vis.last().map(String::as_str), Some(want), "seek beat {beat}");
        if beat == 1 {
            let line = p.get_line(vis.len() - 1).unwrap();
            assert_eq!(line.canonical_text().as_ref(), canonical, "concealed line lost canonical tail");
        }
    }
    // Verify JS decoder parity for `0xF3` + `PNTH` concealed tails.
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    let js = format!(
        r#"const assert = require('assert');
const Reader = require('./web/pinot_reader.js')(require('./web/fzstd.js').decompress);
const bytes = Buffer.from('{hex}', 'hex');
const p = new Reader(bytes);
p.seekBeat(1);
const tail1 = p.getLine(p.logicalHead - 1);
assert.strictEqual(tail1.text, {narrowed:?});
assert.strictEqual(globalThis.thPinotStep.canonicalText(tail1), {canonical:?});
p.seekBeat(2);
assert.strictEqual(p.getLine(p.logicalHead - 1).text, {canonical:?});
p.seekBeat(0);
assert.strictEqual(p.getLine(p.logicalHead - 1).text, {canonical:?});
"#
    );
    assert!(std::process::Command::new("node").args(["-e", &js]).status().unwrap().success(), "JS 0xF3 parity failed");
}

#[test]
fn narrow_to_wide_extends_canonical_once_with_zero_pnun_duplication() {
    let mut vt = PinotVt::new(24, 40);
    let mut rec = PinotRecorder::new(24, 40, Codec::Stored);

    let narrowed = "The rain in Spain ...";
    let widened = "The rain in Spain falls mainly on the plain";
    let mut narrow_lines = vec!["header line zero stays steady across resize".to_owned()];
    for i in 0..10 {
        narrow_lines.push(format!("steady context line {i:02} anchors the session cleanly"));
    }
    narrow_lines.push(narrowed.to_owned());
    let mut wide_lines = narrow_lines.clone();
    *wide_lines.last_mut().unwrap() = widened.to_owned();

    vt.feed(&mut rec, format!("{}\r\n", narrow_lines.join("\r\n")).as_bytes());
    vt.feed(&mut rec, format!("Status\r\n{}\r\n> \r\n{}\r\nesc to cancel\x1b[2A\r\x1b[2C", "─".repeat(40), "─".repeat(40)).as_bytes());
    rec.commit_beat(0).unwrap();

    // First widening: `0xF5 CANONICAL_EXTEND` sends unseen suffix once; `PNUN` inverts to `0xF3` (0 text bytes).
    vt.on_resize(&mut rec, 24, 120);
    send_ed3_frame(&mut vt, &mut rec, 120, &wide_lines);
    let b1 = rec.commit_beat(1).unwrap();
    let s1 = stream_bytes(&b1);
    assert!(s1.contains(&0xf5), "expected 0xF5 CANONICAL_EXTEND in {s1:02x?}");
    let undo_bytes = rec.undo.encode();
    assert!(
        !String::from_utf8_lossy(&undo_bytes).contains("falls mainly"),
        "PNUN duplicated newly extended suffix bytes instead of inverting 0xF5 -> 0xF3"
    );

    // Re-narrow then re-widen: `0xF3` only, 0 text bytes transmitted.
    vt.on_resize(&mut rec, 24, 40);
    send_ed3_frame(&mut vt, &mut rec, 40, &narrow_lines);
    let b2 = rec.commit_beat(2).unwrap();
    assert!(!String::from_utf8_lossy(&stream_bytes(&b2)).contains("falls mainly"));
    vt.on_resize(&mut rec, 24, 120);
    send_ed3_frame(&mut vt, &mut rec, 120, &wide_lines);
    let b3 = rec.commit_beat(3).unwrap();
    assert!(!String::from_utf8_lossy(&stream_bytes(&b3)).contains("falls mainly"));

    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    for (beat, want) in [(0, narrowed), (1, widened), (2, narrowed), (3, widened), (0, narrowed)] {
        p.seek_beat(beat).unwrap();
        assert_eq!(active_visible_lines(&p).last().map(String::as_str), Some(want), "beat {beat}");
    }
}

#[test]
fn ctrl_o_ed3_routes_to_thalt2_preserving_thalt1_and_indexes_both_in_search() {
    let mut vt = PinotVt::new(24, 100);
    let mut rec = PinotRecorder::new(24, 100, Codec::Stored);

    let mut thalt1: Vec<String> = (0..30).map(|i| format!("conversation message {i:03} concise summary")).collect();
    let mut thalt2: Vec<String> = Vec::new();
    for i in 0..30 {
        thalt2.push(format!("conversation message {i:03} concise summary"));
        thalt2.push(format!("  VERBOSE_TOOL_TRACE_{i:03}: inspected Cargo.toml and ran check"));
        thalt2.push(format!("  VERBOSE_DETAIL_{i:03}: exited 0 in 12ms"));
    }

    vt.feed(&mut rec, format!("{}\r\n", thalt1.join("\r\n")).as_bytes());
    vt.feed(&mut rec, format!("Status\r\n{}\r\n> \r\n{}\r\nesc to cancel\x1b[2A\r\x1b[2C", "─".repeat(100), "─".repeat(100)).as_bytes());
    let _b0 = rec.commit_beat(0).unwrap();

    // Case 1: Legitimate tail append stays in `thalt1` (no ThaltSwitch).
    for i in 30..40 {
        thalt1.push(format!("conversation message {i:03} concise summary"));
    }
    send_ed3_frame(&mut vt, &mut rec, 100, &thalt1);
    let b1 = rec.commit_beat(1).unwrap();
    assert!(!b1.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { .. })), "tail append wrongly switched thalt");

    // Case 2: First `Ctrl-O` interleaved expansion -> creates `thalt2` with `2 B` `ThaltSwitch { delta: 1 }`.
    send_ed3_frame(&mut vt, &mut rec, 100, &thalt2);
    let b2 = rec.commit_beat(2).unwrap();
    let mut sw2 = Vec::new();
    for op in &b2.ops {
        if let BeatOp::ThaltSwitch { delta } = op {
            op.encode(&mut sw2);
            assert_eq!(*delta, 1);
        }
    }
    assert_eq!(sw2, vec![0x09, 0x01], "ThaltSwitch must encode in 2 bytes [0x09, prev^next]");

    // Case 3: Toggle `Ctrl-O` off -> matches `thalt1` in 2 B without re-sending conversation!
    send_ed3_frame(&mut vt, &mut rec, 100, &thalt1);
    let b3 = rec.commit_beat(3).unwrap();
    assert!(b3.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { delta: 1 })));
    assert!(b3.ops.iter().all(|op| !matches!(op, BeatOp::LogicalAppend(_))));

    // Case 4: Toggle `Ctrl-O` on again -> reuses `thalt2` in 2 B!
    send_ed3_frame(&mut vt, &mut rec, 100, &thalt2);
    let b4 = rec.commit_beat(4).unwrap();
    assert!(b4.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { delta: 1 })));
    assert!(b4.ops.iter().all(|op| !matches!(op, BeatOp::LogicalAppend(_))));

    // Verify Rust archive seeks across all beats & multi-thalt Search finds hits in both `thalt1` and `thalt2`.
    let encoded = rec.finish().encode().unwrap();
    let archive = PinotArchive::decode(&encoded).unwrap();
    assert_eq!(archive.alts.len(), 1);
    let mut p = PinotPlayer::from_archive(archive.clone());
    for (beat, expect_slot, expect_len) in [(0, 0, 30), (1, 0, 40), (2, 1, 90), (3, 0, 40), (4, 1, 90)] {
        p.seek_beat(beat).unwrap();
        assert_eq!(p.active_thalt, expect_slot, "slot mismatch at beat {beat}");
        assert_eq!(active_visible_lines(&p).len(), expect_len, "line count mismatch at beat {beat}");
    }

    // Search via JS `exportSearchSnapshot` across both `thalt1` and `thalt2`.
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    let js = format!(
        r#"const assert = require('assert');
const Reader = require('./web/pinot_reader.js')(require('./web/fzstd.js').decompress);
const p = new Reader(Buffer.from('{hex}', 'hex'));
p.seekBeat(4);
const snap = p.exportSearchSnapshot();
assert(snap.lines.some(l => l.thalt === 0 && l.text.includes('conversation message 039')), 'missing thalt1 line');
assert(snap.lines.some(l => l.thalt === 1 && l.text.includes('VERBOSE_TOOL_TRACE_015')), 'missing thalt2 verbose line');
p.seekBeat(3);
assert.strictEqual(p.activeThalt, 0);
assert.strictEqual(p.logicalHead, 40);
p.seekBeat(2);
assert.strictEqual(p.activeThalt, 1);
assert.strictEqual(p.logicalHead, 90);
"#
    );
    assert!(std::process::Command::new("node").args(["-e", &js]).status().unwrap().success(), "JS multi-thalt parity failed");
}

#[test]
fn bubbletea_virtual_scroll_seam_graduates_fourth_line_with_tight_h_spatial() {
    let mut vt = PinotVt::new(12, 60);
    let mut rec = PinotRecorder::new(12, 60, Codec::Stored);
    let rule = "─".repeat(60);
    for i in 0..10 {
        vt.feed(&mut rec, format!("stream line {i:02}\r\n").as_bytes());
    }
    vt.feed(&mut rec, format!("Status\r\n{rule}\r\n> \r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[2C").as_bytes());
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 5);
    assert_eq!(rec.logical.scoped_count(), 10);

    // BubbleTea virtual scroll: 3 physical scrolls at bottom + CUU repainting 4 new lines above chatbox.
    let mut frame = Vec::from(BEGIN);
    frame.extend_from_slice(b"\r\n\n\n\r\x1b[9A");
    for i in 7..14 {
        frame.extend_from_slice(format!("stream line {i:02}\x1b[K\r\n").as_bytes());
    }
    frame.extend_from_slice(format!("Status\x1b[K\r\n{rule}\r\n> \x1b[K\r\n{rule}\r\nesc to cancel\x1b[K\x1b[2A\r\x1b[2C").as_bytes());
    frame.extend_from_slice(END);
    vt.feed(&mut rec, &frame);
    rec.commit_beat(1).unwrap();

    assert_eq!(rec.spatial_curr.h_spatial, 5, "h_spatial inflated past chatbox height");
    for i in 0..14 {
        let needle = format!("stream line {i:02}");
        let count = rec.logical.lines.iter().filter(|l| !l.truncated && l.text == needle).count();
        assert_eq!(count, 1, "{needle} appeared {count} times");
    }
}

#[test]
fn native_ffi_seeks_and_scrolls_larger_secondary_thalt_without_corrupt_error() {
    use std::ffi::CString;
    let mut vt = PinotVt::new(24, 120);
    let mut rec = PinotRecorder::new(24, 120, Codec::Stored);
    let wide: Vec<String> = (0..26).map(|i| format!("conv message {i:02} anchors state")).collect();
    let mut verbose = Vec::new();
    for (i, l) in wide.iter().enumerate() {
        verbose.push(l.clone());
        verbose.push(format!("  VERBOSE_FFI_SEEK_88 line {i:02}"));
    }
    let rule = "─".repeat(120);
    let init = format!("{}\r\nStatus\r\n{rule}\r\n> \r\n{rule}\r\nesc\x1b[2A\r\x1b[2C", wide.join("\r\n"));
    vt.feed(&mut rec, init.as_bytes());
    rec.commit_beat(0).unwrap();
    send_ed3_frame(&mut vt, &mut rec, 120, &verbose);
    rec.commit_beat(1).unwrap();
    vt.on_resize(&mut rec, 24, 40);
    send_ed3_frame(&mut vt, &mut rec, 40, &wide);
    rec.commit_beat(2).unwrap();

    let arch = rec.finish();
    assert_eq!(arch.active_thalt, 0);
    assert_eq!(arch.alts.len(), 1);
    assert!(arch.alts[0].lines.len() > arch.logical.lines.len());

    let path = std::env::temp_dir().join(format!("pinot-ffi-thalt-{}.pinot", std::process::id()));
    std::fs::write(&path, arch.encode().unwrap()).unwrap();
    let cpath = CString::new(path.to_str().unwrap()).unwrap();
    unsafe {
        let mut play = std::ptr::null_mut();
        assert_eq!(th::ffi_rec::th_play_open(cpath.as_ptr(), &mut play), 0);
        let (mut origin, mut end) = (0u64, 0u64);
        assert_eq!(th::ffi_rec::th_play_range(play, &mut origin, &mut end), 0);
        let mut st = std::ptr::null_mut();
        assert_eq!(th::ffi::th_state_create(&mut st, 1, 1), 0);
        assert_eq!(th::ffi_rec::th_play_seek(play, origin + th::pinot::BEAT_NS, false), 0);
        assert_eq!(th::ffi_rec::th_play_fill_view(play, st, 24, 120), 0);
        let dump_state = |s: *mut th::ffi::th_state| {
            let mut out = String::new();
            for r in 0..24u32 {
                for c in 0..120u32 {
                    let mut cell: th::ffi::th_cell = std::mem::zeroed();
                    if th::ffi::th_state_get_cell(s, 0, r, c, &mut cell) == 0 && !cell.utf8.is_null() && cell.utf8_len > 0 {
                        let bytes = std::slice::from_raw_parts(cell.utf8.cast::<u8>(), cell.utf8_len as usize);
                        out.push_str(&String::from_utf8_lossy(bytes));
                    } else { out.push(' '); }
                }
                out.push('\n');
            }
            out
        };
        assert!(dump_state(st).contains("VERBOSE_FFI_SEEK_88"));
        let mut changed = false;
        assert_eq!(th::ffi_rec::th_play_wheel(play, 0, 0, 36, &mut changed), 0);
        assert!(changed);
        assert_eq!(th::ffi_rec::th_play_fill_view(play, st, 24, 120), 0);
        assert!(dump_state(st).contains("VERBOSE_FFI_SEEK_88 line 00"));
        th::ffi::th_state_destroy(st);
        th::ffi_rec::th_play_close(play);
    }
    let _ = std::fs::remove_file(&path);
}
