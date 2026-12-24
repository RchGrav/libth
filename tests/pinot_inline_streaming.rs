//! Regression tests for BubbleTea v2 (`agy`) inline streaming:
//! - OSC 8 link ID churn (`id=jk<hex>`) interleaved with `10 Hz` spinner ticks
//!   must never ping-pong `band_rows` / `h_spatial` or emit `LogicalTruncate`.
//! - Jumping to row `0` / scrolling past row `0` during inline streaming must
//!   never blank previously rendered non-link text on partial diff frames.
//! - Post-stream terminal resize + `ED 2 + ED 3` replay must preserve every
//!   line once without duplication.

use th::pinot::{
    archive::PinotArchive,
    block::BeatOp,
    player::PinotPlayer,
    recorder::PinotRecorder,
    search_pinot::dump_view_text,
    vt::PinotVt,
    Codec,
};

const BEGIN: &[u8] = b"\x1b[?2026h";
const END: &[u8] = b"\x1b[?2026l";

fn osc8_link(id: u64, url: &str, label: &str) -> String {
    format!("\x1b[34;4m\x1b]8;id=jk{id:016x};{url}\x07{label}\x1b[m\x1b]8;;\x07")
}

fn chatbox(rule: &str, spinner: &str) -> String {
    format!("{spinner}\x1b[K\r\n{rule}\r\n>\x1b[K\r\n{rule}\r\nesc to cancel\x1b[K\x1b[2A\r\x1b[2C")
}

fn spinner_tick(glyph: &str, text: &str) -> Vec<u8> {
    format!("\x1b[?2026h\r\x1b[2A{glyph} \x1b[90m{text}\x1b[m\n\n\x1b[?2026l").into_bytes()
}

#[test]
fn bubbletea_osc8_id_churn_and_spinner_never_blanks_text_or_ping_pongs_band() {
    let rows = 68u16;
    let cols = 120u16;
    let rule = "─".repeat(usize::from(cols));
    let mut vt = PinotVt::new(rows, cols);
    let mut rec = PinotRecorder::new(rows, cols, Codec::Stored);

    // Build 110 markdown-like lines where ~10 lines carry OSC 8 links.
    let total_lines = 110usize;
    type LinkSpec = (usize, &'static str, &'static str);
    let mut body: Vec<(String, Option<LinkSpec>)> = Vec::new();
    for i in 0..total_lines {
        if i % 10 == 4 {
            let prefix = format!("  Section {i:03} reference text before link ");
            let label = format!("crates/libth/src/pinot/file_{i:03}.rs:1-42");
            let url = format!("file:///home/rich/backmux/crates/libth/src/pinot/file_{i:03}.rs#L1-L42");
            body.push((
                format!("{prefix}{label}"),
                Some((prefix.len(), Box::leak(url.into_boxed_str()), Box::leak(label.into_boxed_str()))),
            ));
        } else {
            body.push((format!("  Body paragraph line {i:03}: ordinary streaming text stays visible."), None));
        }
    }

    // Initial prompt + 5-row framed chatbox.
    vt.feed(&mut rec, b"shell-start-00: ready\r\n");
    vt.feed(&mut rec, chatbox(&rule, "⠋ Thinking...").as_bytes());
    let mut beat = 0u64;
    rec.commit_beat(beat).unwrap();
    beat += 1;

    let mut link_seq = 1u64;
    let mut visible_height = 20usize;
    let mut prev_vis = 0usize;
    let mut emitted_beats: Vec<(u64, usize, usize)> = Vec::new();

    // Helper: write a full viewport slice `[start .. start + vis]` + chatbox.
    let render_full = |start: usize, vis: usize, prev_v: usize, lseq: &mut u64, spinner: &str, scroll_lines: usize| -> Vec<u8> {
        let mut buf = Vec::from(BEGIN);
        if scroll_lines > 0 {
            // Mirror BubbleTea v2 scrolling frame: `\r\n` then `scroll_lines + 1` LFs from prompt row (rows - 3), then CUU to top.
            buf.extend_from_slice(b"\r\n");
            buf.resize(buf.len() + scroll_lines + 1, b'\n');
        }
        let up = if scroll_lines > 0 { prev_v + 4 } else { prev_v + 2 };
        buf.extend_from_slice(format!("\r\x1b[{up}A").as_bytes());
        for (plain, link) in body.iter().take((start + vis).min(total_lines)).skip(start) {
            if let Some((off, url, label)) = link {
                *lseq += 1;
                buf.extend_from_slice(&plain.as_bytes()[..*off]);
                buf.extend_from_slice(osc8_link(*lseq, url, label).as_bytes());
            } else {
                buf.extend_from_slice(plain.as_bytes());
            }
            buf.extend_from_slice(b"\x1b[K\r\n");
        }
        buf.extend_from_slice(chatbox(&rule, spinner).as_bytes());
        buf.extend_from_slice(END);
        buf
    };

    // Helper: partial OSC 8 link-only refresh jumping up over normal text rows.
    let render_link_refresh = |start: usize, vis: usize, lseq: &mut u64| -> Vec<u8> {
        let mut buf = Vec::from(BEGIN);
        // Jump up from prompt row (2 rows above bottom) to first visible link row.
        let mut cur_row = vis + 2;
        let mut touched_any = false;
        for (rel, idx) in (start..(start + vis).min(total_lines)).enumerate() {
            if let Some((off, url, label)) = &body[idx].1 {
                touched_any = true;
                if rel < cur_row {
                    let up = cur_row - rel;
                    buf.extend_from_slice(format!("\r\x1b[{up}A").as_bytes());
                } else if rel > cur_row {
                    let down = rel - cur_row;
                    buf.extend_from_slice(format!("\r\x1b[{down}B").as_bytes());
                } else {
                    buf.push(b'\r');
                }
                if *off > 0 {
                    buf.extend_from_slice(format!("\x1b[{off}C").as_bytes());
                }
                *lseq += 1;
                buf.extend_from_slice(osc8_link(*lseq, url, label).as_bytes());
                cur_row = rel;
            }
        }
        if touched_any {
            let down = (vis + 2).saturating_sub(cur_row);
            if down > 0 {
                buf.extend_from_slice(format!("\r\x1b[{down}B\x1b[2C").as_bytes());
            }
        }
        buf.extend_from_slice(END);
        buf
    };

    // Phase 1: Stream growth from 20 -> 63 visible lines (filling the 68-row terminal).
    let mut top = 0usize;
    for step in 0..8 {
        if step % 2 == 0 {
            visible_height = (visible_height + 11).min(63);
            let f = render_full(top, visible_height, prev_vis, &mut link_seq, "Generating...", 0);
            prev_vis = visible_height;
            vt.feed(&mut rec, &f);
            if rec.commit_beat(beat).is_some() {
                emitted_beats.push((beat, top, visible_height));
                beat += 1;
            }
        } else {
            let f = render_link_refresh(top, visible_height, &mut link_seq);
            vt.feed(&mut rec, &f);
            if rec.commit_beat(beat).is_some() {
                emitted_beats.push((beat, top, visible_height));
                beat += 1;
            }
            // Interleave 10 Hz spinner update inside the chatbox.
            vt.feed(&mut rec, &spinner_tick("⠙", "Generating..."));
            if rec.commit_beat(beat).is_some() {
                emitted_beats.push((beat, top, visible_height));
                beat += 1;
            }
        }
    }

    // Phase 2: Scroll past row 0 up to line 109 (63 visible lines + 5-row chatbox = 68 rows).
    for _ in 0..16 {
        let next_top = (top + 3).min(total_lines - visible_height);
        let scroll_lines = next_top - top;
        top = next_top;
        let f = render_full(top, visible_height, prev_vis, &mut link_seq, "Generating...", scroll_lines);
        prev_vis = visible_height;
        vt.feed(&mut rec, &f);
        if rec.commit_beat(beat).is_some() {
            emitted_beats.push((beat, top, visible_height));
            beat += 1;
        }
        // Sparse mid-screen OSC 8 link-only refresh + spinner tick.
        let lr = render_link_refresh(top, visible_height, &mut link_seq);
        vt.feed(&mut rec, &lr);
        if rec.commit_beat(beat).is_some() {
            emitted_beats.push((beat, top, visible_height));
            beat += 1;
        }
        vt.feed(&mut rec, &spinner_tick("⠹", "Generating..."));
        if rec.commit_beat(beat).is_some() {
            emitted_beats.push((beat, top, visible_height));
            beat += 1;
        }
    }

    // Verify no LogicalTruncate tombstones and no 5<->68 SpatialResize ping-pong.
    let arch = rec.finish();
    let mut truncates = 0usize;
    let mut resizes = 0usize;
    for blk in &arch.blocks {
        for r in &blk.records {
            for op in &r.ops {
                match op {
                    BeatOp::LogicalTruncate { .. } => truncates += 1,
                    BeatOp::SpatialResize { .. } => resizes += 1,
                    _ => {}
                }
            }
        }
    }
    assert_eq!(truncates, 0, "expected 0 LogicalTruncate tombstones during inline streaming");
    assert!(
        resizes <= 6,
        "expected <= 6 SpatialResize ops (no 5<->68 ping-pong), got {resizes}"
    );

    // Every committed beat must retain ALL visible non-link body lines (both sequential and seek).
    let encoded = arch.encode().unwrap();
    let decoded = PinotArchive::decode(&encoded).unwrap();
    let mut player = PinotPlayer::from_archive(decoded);
    for &(b, win_top, win_vis) in &emitted_beats {
        player.seek_beat(b).unwrap();
        let view = dump_view_text(&player.compose_native(), &player.glyphs);
        // Check first and middle visible non-link body lines (skip the very last edge if scrolled).
        for (idx, (_, link)) in body
            .iter()
            .enumerate()
            .take((win_top + win_vis).saturating_sub(1).min(total_lines))
            .skip(win_top + 1)
        {
            let expected = if link.is_some() {
                format!("Section {idx:03} reference text before link")
            } else {
                format!("Body paragraph line {idx:03}: ordinary streaming text stays visible.")
            };
            assert!(
                view.contains(&expected),
                "beat {b} (top={win_top}, vis={win_vis}) blanked {expected:?}\nview={view}"
            );
        }
    }

    // Resize + ED 2 + ED 3 replay after streaming must preserve every line without duplication.
    vt.on_resize(&mut rec, 68, 100);
    let mut replay = Vec::from(b"\x1b[2J\x1b[3J\x1b[H");
    replay.extend_from_slice(BEGIN);
    replay.extend_from_slice(b"shell-start-00: ready\r\n");
    for (plain, _) in &body {
        replay.extend_from_slice(format!("{plain}\r\n").as_bytes());
    }
    replay.extend_from_slice(chatbox(&"─".repeat(100), "Ready.").as_bytes());
    replay.extend_from_slice(END);
    vt.feed(&mut rec, &replay);
    rec.commit_beat(beat).unwrap();

    for (i, (_, link)) in body.iter().enumerate().take(total_lines) {
        let needle = if link.is_some() {
            format!("Section {i:03} reference text before link")
        } else {
            format!("Body paragraph line {i:03}:")
        };
        let count = rec
            .logical
            .lines
            .iter()
            .filter(|l| !l.truncated && l.text.contains(&needle))
            .count();
        assert_eq!(count, 1, "line {i:03} appeared {count} times in LOGICAL_ARENA");
    }
}
