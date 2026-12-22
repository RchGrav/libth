//! Regression tests for non-destructive `ED 3` scrollback reflow, bare `clear`,
//! raw-PTY (`ONLCR = 0`) bare `\n + CUB` indentation preservation, and single-packet
//! `SUBBEAT_RUN_FLAG` (`0x80`) progressive overstrikes.
use th::pinot::{
    archive::PinotArchive,
    block::BeatOp,
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    Codec, Speed, Tick,
};

const SUBBEAT_RUN_FLAG: u8 = 0x80;

fn active_lines(p: &PinotPlayer) -> Vec<String> {
    (0..p.logical_head as usize)
        .filter_map(|id| p.get_line(id))
        .filter(|l| !l.truncated)
        .map(|l| l.text.clone())
        .collect()
}

#[test]
fn ed3_full_session_resize_reflow_reverses_byte_for_byte() {
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let div_80 = "─".repeat(80);
    let div_160 = "─".repeat(160);

    let mut initial = Vec::new();
    initial.push(div_80.clone());
    for i in 0..20 {
        initial.push(format!("  prefix line {i:02} stays unchanged across resize"));
    }
    initial.push("  word wrap paragraph part one that was split at column eighty".to_owned());
    initial.push("  continuation words moved up when terminal widened".to_owned());
    initial.push(div_80.clone());
    for line in &initial {
        vt.feed(&mut rec, format!("{line}\r\n").as_bytes());
    }
    rec.commit_beat(0).unwrap();

    let mut widened = Vec::new();
    widened.push(div_160.clone());
    for i in 0..20 {
        widened.push(format!("  prefix line {i:02} stays unchanged across resize"));
    }
    widened.push(
        "  word wrap paragraph part one that was split at column eighty continuation words moved up when terminal widened"
            .to_owned(),
    );
    widened.push(div_160.clone());
    widened.push("  new trailing reply after widen".to_owned());

    vt.on_resize(&mut rec, 24, 160);
    let mut repaint = Vec::new();
    repaint.extend_from_slice(b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h");
    for line in &widened {
        repaint.extend_from_slice(format!("{line}\r\n").as_bytes());
    }
    repaint.extend_from_slice(b"\x1b[?2026l");
    vt.feed(&mut rec, &repaint);
    let b1 = rec.commit_beat(1).expect("reflow must commit beat 1");

    assert!(
        !b1.ops.iter().any(|op| matches!(op, BeatOp::LogicalTruncate { .. })),
        "ED 3 reflow must never emit LogicalTruncate"
    );
    assert!(
        b1.ops.iter().any(|op| matches!(op, BeatOp::LogicalReflow { .. })),
        "expected BeatOp::LogicalReflow in {:?}",
        b1.ops
    );
    // Unchanged interior prefix lines (`prefix line 00..19`) must not be encoded.
    let mut enc = Vec::new();
    b1.encode(&mut enc);
    assert!(
        !String::from_utf8_lossy(&enc).contains("stays unchanged across resize"),
        "unchanged prefix lines must cost 0 B in LogicalReflow"
    );

    let encoded = rec.finish().encode().unwrap();
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        std::process::Command::new("node")
            .args(["web/check_timeline.js", "reflow", &hex])
            .status()
            .unwrap()
            .success(),
        "JS reflow parity failed"
    );
    let archive = PinotArchive::decode(&encoded).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.seek_beat(1).unwrap();
    assert_eq!(active_lines(&p), widened);
    p.step_to(Tick::from_beat(0)).unwrap();
    assert_eq!(active_lines(&p), initial);
    p.seek_beat(0).unwrap();
    assert_eq!(active_lines(&p), initial);
    p.seek_beat(1).unwrap();
    assert_eq!(active_lines(&p), widened);
}

#[test]
fn bare_clear_preserves_history_and_resumes_tail_append() {
    let mut vt = PinotVt::new(10, 40);
    let mut rec = PinotRecorder::new(10, 40, Codec::Stored);
    vt.feed(&mut rec, b"alpha\r\nbeta\r\ngamma\r\n");
    rec.commit_beat(0).unwrap();

    vt.feed(&mut rec, b"\x1b[H\x1b[2J\x1b[3J");
    vt.release_clear_hold(&mut rec);
    let _ = rec.commit_beat(1);

    vt.feed(&mut rec, b"delta\r\n");
    rec.commit_beat(2).unwrap();

    let archive = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.seek_beat(2).unwrap();
    assert_eq!(active_lines(&p), ["alpha", "beta", "gamma", "delta"]);
}

#[test]
fn raw_pty_bare_lf_with_cub_preserves_leading_indentation() {
    let mut vt = PinotVt::new(10, 60);
    let mut rec = PinotRecorder::new(10, 60, Codec::Stored);
    vt.feed(
        &mut rec,
        "     Antigravity CLI 1.6.1             \n\x1b[34D▀▄▀▄\r\n".as_bytes(),
    );
    rec.commit_beat(0).unwrap();
    let archive = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.seek_beat(0).unwrap();
    let lines = active_lines(&p);
    assert_eq!(lines[0], "     Antigravity CLI 1.6.1             ");
    assert_eq!(lines[1], "     ▀▄▀▄");
}

#[test]
fn subbeat_run_flag_encodes_40_char_initial_run_in_one_packet() {
    let mut vt = PinotVt::new(6, 60);
    let mut rec = PinotRecorder::new(6, 60, Codec::Stored);
    let line = "abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    vt.feed(&mut rec, format!("{line}\rXYZ\r\n").as_bytes());
    let b0 = rec.commit_beat(0).unwrap();

    let run_entries: Vec<_> = b0
        .ops
        .iter()
        .filter_map(|op| match op {
            BeatOp::SubBeat(g) => Some(g),
            _ => None,
        })
        .flatten()
        .filter(|e| (e.subtick & SUBBEAT_RUN_FLAG) != 0)
        .collect();
    assert_eq!(
        run_entries.len(),
        1,
        "expected exactly 1 SUBBEAT_RUN_FLAG packet for the 39-char tail run, got {run_entries:?}"
    );

    let encoded = rec.finish().encode().unwrap();
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        std::process::Command::new("node")
            .args(["web/check_timeline.js", "subbeat_run", &hex])
            .status()
            .unwrap()
            .success(),
        "JS subbeat_run parity failed"
    );
    let archive = PinotArchive::decode(&encoded).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.speed = Speed::from_shift(-7).unwrap();
    let mut seen_widths = Vec::new();
    for t in 0..64 {
        p.step_to(Tick::new(0, t)).unwrap();
        let v = p.compose_native();
        let text: String = (0..40)
            .map(|c| p.glyphs.resolve(v.screen.get_cell(0, c)[0]))
            .collect();
        if text.starts_with('a') && seen_widths.last() != Some(&text.len()) {
            seen_widths.push(text.len());
        }
    }
    assert!(
        seen_widths.len() >= 10,
        "progressive peeling should expose intermediate prefixes, got {seen_widths:?}"
    );
    assert_eq!(seen_widths.first(), Some(&1));
    assert_eq!(seen_widths.last(), Some(&40));
}

#[test]
fn live_seek_unwinds_length_changing_reflow_with_trailing_lines() {
    use th::pinot::{block::BeatRecord, live_seek::seek_recorder_tick};
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let initial = vec![
        "word wrap paragraph part one that was split at column eighty".to_owned(),
        "continuation words moved up when terminal widened".to_owned(),
        "TAIL_AFTER".to_owned(),
    ];
    for line in &initial {
        vt.feed(&mut rec, format!("{line}\r\n").as_bytes());
    }
    rec.commit_beat(0).unwrap();

    vt.on_resize(&mut rec, 24, 160);
    vt.feed(
        &mut rec,
        b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026hword wrap paragraph part one that was split at column eighty continuation words moved up when terminal widened\r\nTAIL_AFTER\r\nPOST_RESIZE\r\n\x1b[?2026l",
    );
    let b1 = rec.commit_beat(1).unwrap();
    assert!(b1.ops.iter().any(|op| matches!(op, BeatOp::LogicalReflow { .. })));

    let sf = seek_recorder_tick(&rec, Tick::from_beat(0)).unwrap();
    let (kf, _) = BeatRecord::decode(&sf.frame_bytes, 0).unwrap();
    let mut live_p = PinotPlayer::from_archive(PinotArchive::new(24, 80, Codec::Stored));
    live_p.apply_forward(&kf).unwrap();

    let mut arch_p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    arch_p.seek_beat(0).unwrap();
    assert_eq!(active_lines(&live_p), initial);
    assert_eq!(active_lines(&live_p), active_lines(&arch_p));
}
