//! Stored PINOT002 timeline fixtures shared with the browser reader.
use std::process::Command;
use th::pinot::{
    archive::PinotArchive,
    block::{BeatRecord, PinotBlock},
    logical::LineRecord,
    player::PinotPlayer,
    search_pinot::dump_screen_text,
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
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    assert!(Command::new("node")
        .args(["web/check_timeline.js", case, &hex])
        .status()
        .unwrap()
        .success());
    PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap())
}

#[test]
fn logical_prefix_survives_final_newline_and_reverse_seek() {
    for closed in [false, true] {
        let records = [
            (
                0,
                "0D 00 01 03 01 04 00 14 00 00 00 00 00 00 01 01 00 02 05 03 03 12 01 03",
            ),
            (
                1,
                if closed {
                    "00 02 06 05 12 01 00"
                } else {
                    "00 02 06 04 12 01 05"
                },
            ),
        ];
        let mut pl = roundtrip(
            fixture(0, &records, Some(LineRecord::plain("HELLO", closed))),
            246,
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
                "0D 00 00 00 01 04 00 14 00 04 00 01 00 00 01 01 00 01 12 81 00 00",
            ),
            (
                1,
                if inherited {
                    "08 03 01 12 81 00 05"
                } else {
                    "00 01 12 81 00 05"
                },
            ),
            (
                16,
                if inherited {
                    "02 00 00 01 14 00 04 00 01 00 00 00"
                } else {
                    "02 00 00 01 14 00 04 00 01 00 00 01 12 81 00 09"
                },
            ),
        ];
        let mut direct = roundtrip(
            fixture(4, &records, None),
            if inherited { 248 } else { 251 },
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
            "0D 00 01 00 01 04 00 14 00 00 00 00 00 00 01 01 00 02 05 03 00 12 01 00",
        ),
        (1, "00 02 06 06 12 01 03"),
        (2, "00 02 06 05 12 01 00"),
    ];
    let mut pl = roundtrip(
        fixture(0, &records, Some(LineRecord::plain("界AB", true))),
        255,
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
