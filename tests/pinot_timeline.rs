//! Stored PINOT002 timeline fixtures shared with the browser reader.
use std::process::Command;
use th::pinot::{
    archive::PinotArchive,
    block::{BeatRecord, PinotBlock},
    logical::LineRecord,
    player::PinotPlayer,
    recorder::PinotRecorder,
    search_pinot::dump_screen_text,
    vt::PinotVt,
    Codec,
};

fn fixture(height: u16, records: &[(u16, &str)], line: Option<LineRecord>) -> PinotArchive {
    let mut archive = PinotArchive::new(4, 20, Codec::Stored);
    let mut block = PinotBlock::new(0, 20, height, 0);
    for &(beat, hex) in records {
        let bytes: Vec<_> = hex
            .split_whitespace()
            .map(|s| u8::from_str_radix(s, 16).unwrap())
            .collect();
        let (record, used) = BeatRecord::decode(&bytes, beat).unwrap();
        assert_eq!(used, bytes.len());
        block.push(record);
        archive.total_beats = u64::from(beat) + 1;
    }
    archive.blocks.push(block);
    if let Some(line) = line {
        archive.logical.append(line);
    }
    archive
}

fn roundtrip(archive: PinotArchive, size: usize, case: &str) -> PinotPlayer {
    let bytes = archive.encode().unwrap();
    assert_eq!(bytes.len(), size);
    check_browser(&bytes, case);
    PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap())
}

fn check_browser(bytes: &[u8], case: &str) {
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    assert!(Command::new("node")
        .args(["web/check_timeline.js", case, &hex])
        .status()
        .unwrap()
        .success());
}

#[test]
fn logical_prefix_survives_final_newline_and_reverse_seek() {
    for closed in [false, true] {
        let records = [
            (
                0,
                "0D 00 00 00 01 03 01 00 04 00 14 00 00 00 00 00 00 01 03 01 01 00 01 05 03 03",
            ),
            (
                1,
                if closed {
                    "02 00 01 05 01 14 00 00 00 00 00 01 00 01 06 05"
                } else {
                    "02 00 01 05 01 14 00 00 00 00 00 01 05 01 06 04"
                },
            ),
        ];
        let mut pl = roundtrip(
            fixture(0, &records, Some(LineRecord::plain("HELLO", closed))),
            257,
            "tail",
        );
        for (beat, expected) in [(0, "HEL"), (1, "HELLO"), (0, "HEL")] {
            pl.seek_beat(beat).unwrap();
            assert_eq!(pl.logical_tail_bytes as usize, expected.len());
            let view = pl.compose_native();
            assert_eq!(dump_screen_text(&view.screen, &pl.glyphs).trim(), expected);
        }
    }
}

#[test]
fn anchor_restores_explicit_and_inherited_state() {
    for inherited in [false, true] {
        let records = [
            (
                0,
                "0D 00 00 00 00 00 01 00 04 00 14 00 04 00 01 00 00 81 00 00 01 01 00 00",
            ),
            (
                1,
                if inherited {
                    "0A 03 00 00 00 01 14 00 04 00 01 00 81 05 00 00"
                } else {
                    "02 00 00 00 01 14 00 04 00 01 00 81 05 00 00"
                },
            ),
            (
                16,
                if inherited {
                    "0A 03 00 00 00 01 14 00 04 00 01 00 81 05 00 00"
                } else {
                    "02 00 00 00 01 14 00 04 00 01 00 81 09 00 00"
                },
            ),
        ];
        let mut direct = roundtrip(
            fixture(4, &records, None),
            if inherited { 263 } else { 261 },
            if inherited { "inherit" } else { "anchor" },
        );
        let mut seq = PinotPlayer::from_archive(direct.archive.clone());
        for rec in &direct.archive.blocks[0].records {
            seq.apply_forward(rec).unwrap();
        }
        direct.seek_beat(16).unwrap();
        assert_eq!(
            direct.compose_native().cursor_col,
            if inherited { 5 } else { 9 }
        );
        assert_eq!(direct.mouse_mode, if inherited { 3 } else { 0 });
        assert_eq!(direct.mouse_mode, seq.mouse_mode);
        assert_eq!(direct.compose_native(), seq.compose_native());
    }
}

#[test]
fn empty_and_multibyte_prefixes_survive_reflow() {
    let records = [
        (
            0,
            "0D 00 00 00 01 00 01 00 04 00 14 00 00 00 00 00 00 01 00 01 01 00 01 05 03 00",
        ),
        (1, "02 00 01 03 01 14 00 00 00 00 00 01 03 01 06 06"),
        (2, "02 00 01 05 01 14 00 00 00 00 00 01 00 01 06 05"),
    ];
    let mut pl = roundtrip(
        fixture(0, &records, Some(LineRecord::plain("界AB", true))),
        275,
        "unicode",
    );
    for (beat, expected) in [(0, ""), (1, "界"), (2, "界AB"), (0, "")] {
        pl.seek_beat(beat).unwrap();
        assert_eq!(pl.logical_tail_bytes as usize, expected.len());
        for width in [2, 20] {
            let view = pl.compose(width, 4);
            let text = dump_screen_text(&view.screen, &pl.glyphs);
            assert_eq!(text.split_whitespace().collect::<String>(), expected);
        }
    }
}

#[test]
fn changing_anchor_applies_grid_once_and_keeps_input_state_local_to_each_beat() {
    let mut recorder = PinotRecorder::new(4, 20, Codec::Stored);
    let mut vt = PinotVt::new(4, 20);
    vt.feed(
        &mut recorder,
        b"\x1b[?1049habcdefghijklmnopqr\r\nABCDEFGHIJKLMNOPQR",
    );
    recorder.commit_beat(0).unwrap();
    vt.feed(&mut recorder, b"\x1b[?1000h\x1b[1;6H");
    let mode = recorder.commit_beat(1).unwrap().mouse_mode.unwrap();
    assert_ne!(mode, 0);
    vt.feed(&mut recorder, b"\x1b[?1000l\x1b[1;9HX");
    let frame = recorder.commit_beat(16).unwrap();
    let anchor = frame.differential.unwrap();
    assert!(frame.ops.iter().any(|op| matches!(op, th::pinot::block::BeatOp::SpatialXor(v) if !v.is_empty())));
    assert!(anchor.diff_from_kf.is_empty());

    let bytes = recorder.finish().encode().unwrap();
    check_browser(&bytes, "changing");
    let mut direct = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    for (beat, col, mouse) in [(16, 9, 0), (15, 5, mode)] {
        let mut seq = PinotPlayer::from_archive(direct.archive.clone());
        for rec in &direct.archive.blocks[0].records {
            if u64::from(rec.beat_in_block) <= beat {
                seq.apply_forward(rec).unwrap();
            }
        }
        direct.seek_beat(beat).unwrap();
        assert_eq!(direct.compose_native().cursor_col, col);
        assert_eq!(direct.mouse_mode, mouse);
        assert_eq!(direct.compose_native(), seq.compose_native());
    }
}
