//! Regression tests for `PinotVt` glyph-epoch synchronization across
//! Keyframe compactions (`compact_on_keyframe`), `>= 32` non-ASCII churn,
//! and `?1049h` / `?1049l` alt-screen transitions.

use th::pinot::archive::PinotArchive;
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::search_pinot::dump_screen_text;
use th::pinot::vt::PinotVt;
use th::pinot::Codec;

#[test]
fn half_block_banner_survives_glyph_compaction_and_alt_screen() {
    let mut rec = PinotRecorder::new(23, 80, Codec::Stored);
    let mut vt = PinotVt::new(23, 80);

    // Draw an 80x23 banner containing half-blocks and box characters in alt screen.
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[2J\x1b[1;1H      \xe2\x96\x84\xe2\x96\x80\xe2\x96\x80\xe2\x96\x84        Antigravity CLI 1.6.1");
    vt.release_clear_hold(&mut rec);
    rec.commit_beat(0);

    // Churn >40 distinct non-ASCII glyphs on row 10 across multiple beats to trigger
    // `next_id >= 128` downward compaction and ID reordering on keyframes.
    let churn: [char; 44] = [
        '·', '─', '│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼',
        '╭', '╮', '╯', '╰', '═', '║', '╔', '╗', '╚', '╝', '╠', '╣',
        'α', 'β', 'γ', 'δ', 'ε', 'ζ', 'η', 'θ', 'ι', 'κ', 'λ', 'μ',
        '⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧',
    ];
    let mut expected_banner = String::from("      ▄▀▀▄        Antigravity CLI 1.6.1");
    for beat in 1..=64u64 {
        let mut seq = String::from("\x1b[10;1H");
        if beat <= 2 {
            for &ch in &churn {
                seq.push(ch);
            }
        } else {
            // Leave only a subset live so off-screen churn glyphs get evicted and compacted.
            seq.push_str("\x1b[2K");
            let idx = (beat as usize) % churn.len();
            seq.push(churn[idx]);
            seq.push(churn[(idx + 1) % churn.len()]);
        }
        // Touch a different row to force spatial sync from `vt.alt` after compaction.
        seq.push_str(&format!("\x1b[12;1Htick={beat}"));
        vt.feed(&mut rec, seq.as_bytes());
        rec.commit_beat(beat);
    }

    // Round-trip via primary screen (`?1049l` -> compact -> `?1049h`).
    let mut primary_rec = PinotRecorder::new(23, 80, Codec::Stored);
    let mut primary_vt = PinotVt::new(23, 80);
    primary_vt.feed(&mut primary_rec, b"\x1b[1;1H      \xe2\x96\x84\xe2\x96\x80\xe2\x96\x80\xe2\x96\x84        Primary Banner\r\n");
    primary_vt.feed(&mut primary_rec, b"\x1b[?1049h");
    primary_rec.commit_beat(0);
    for beat in 1..=40u64 {
        let mut seq = String::from("\x1b[2J\x1b[2;1H");
        for &ch in &churn[..((beat as usize % 10) + 34)] {
            seq.push(ch);
        }
        primary_vt.feed(&mut primary_rec, seq.as_bytes());
        primary_vt.release_clear_hold(&mut primary_rec);
        primary_rec.commit_beat(beat);
    }
    primary_vt.feed(&mut primary_rec, b"\x1b[?1049l\x1b[1;1H");
    primary_vt.feed(&mut primary_rec, b"\x1b[3;1Hafter-alt");
    primary_rec.commit_beat(41);

    let archive = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut player = PinotPlayer::from_archive(archive.clone());
    for blk in &archive.blocks {
        for r in &blk.records {
            player.apply_forward(r).unwrap();
            let text = dump_screen_text(&player.spatial.grid, &player.glyphs);
            let first_line = text.lines().next().unwrap_or("");
            assert_eq!(
                first_line, expected_banner,
                "banner corrupted at beat {}: got {:?}",
                u64::from(blk.block_index) * 240 + u64::from(r.beat_in_block),
                first_line
            );
        }
    }

    // Verify random seek lands on the exact banner too.
    expected_banner.clear();
    expected_banner.push_str("      ▄▀▀▄        Antigravity CLI 1.6.1");
    player.seek_beat(50).unwrap();
    let seek_text = dump_screen_text(&player.spatial.grid, &player.glyphs);
    assert_eq!(seek_text.lines().next().unwrap_or(""), expected_banner);

    // Verify primary banner survived alt-screen compactions.
    let p_archive = PinotArchive::decode(&primary_rec.finish().encode().unwrap()).unwrap();
    let mut p_player = PinotPlayer::from_archive(p_archive);
    p_player.seek_beat(41).unwrap();
    let p_text = dump_screen_text(&p_player.spatial.grid, &p_player.glyphs);
    let p_logical: String = p_player
        .archive
        .logical
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        p_text.contains("▄▀▀▄") || p_logical.contains("▄▀▀▄"),
        "primary banner lost half-blocks: spatial={p_text:?} logical={p_logical:?}"
    );
    assert!(!p_text.contains("·▀▀·") && !p_logical.contains("·▀▀·"));
}
