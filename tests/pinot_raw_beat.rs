//! Unit tests for the uncompressed 16-beat `PNRAW001` format.

use th::pinot::archive::PinotArchive;
use th::pinot::layers::L_GLYPH;
use th::pinot::player::PinotPlayer;
use th::pinot::raw_beat::{sha256_hex, RawBeatRecord, RawBeatStream, RawBeatWriter};
use th::pinot::Codec;

#[test]
fn pnraw001_preserves_every_raw_byte_redraw_and_beat_marker() {
    let mut w = RawBeatWriter::new(23, 80);
    let redraw1 = b"\x1b[2J\x1b[H\x1b[38;2;255;0;128mFRAME1\x1b[0m\r\n";
    let redraw2 = b"\x1b[H\x1b[38;2;0;255;128mFRAME2\x1b[0m";
    let blink = b"\x1b[?25l\x1b[?25h";
    w.write_vt_out(0, redraw1);
    w.write_vt_out(17, blink);
    w.write_beat(); // beat 0 (active)
    w.write_beat(); // beat 1 (idle - still emitted verbatim!)
    w.write_input(5, b"\x1b[1;1R");
    w.write_resize(30, 24, 90);
    w.write_vt_out(31, redraw2);
    w.write_beat(); // beat 2 (active)
    w.write_end(0);

    let raw = w.into_bytes();
    assert_eq!(&raw[..8], b"PNRAW001");
    let decoded = RawBeatStream::decode(&raw).expect("decode pnraw");
    assert_eq!((decoded.rows, decoded.cols, decoded.beat_hz, decoded.subbeats_per_beat), (23, 80, 16, 64));
    assert_eq!(decoded.records.len(), 9);
    assert_eq!(decoded.records[0], RawBeatRecord::VtOut { subbeat: 0, bytes: redraw1.to_vec() });
    assert_eq!(decoded.records[1], RawBeatRecord::VtOut { subbeat: 17, bytes: blink.to_vec() });
    assert_eq!(decoded.records[2], RawBeatRecord::Beat);
    assert_eq!(decoded.records[3], RawBeatRecord::Beat);
    assert_eq!(decoded.records[4], RawBeatRecord::Input { subbeat: 5, bytes: b"\x1b[1;1R".to_vec() });
    assert_eq!(decoded.records[5], RawBeatRecord::Resize { subbeat: 30, rows: 24, cols: 90 });
    assert_eq!(decoded.records[6], RawBeatRecord::VtOut { subbeat: 31, bytes: redraw2.to_vec() });
    assert_eq!(decoded.records[7], RawBeatRecord::Beat);
    assert_eq!(decoded.records[8], RawBeatRecord::End { exit_code: 0 });

    let st = decoded.stats();
    assert_eq!(st.beats, 3);
    assert_eq!(st.active_beats, 2);
    assert_eq!(st.vt_chunks, 3);
    assert_eq!(st.vt_bytes, (redraw1.len() + blink.len() + redraw2.len()) as u64);
    assert_eq!(st.input_bytes, 6);
    assert_eq!(st.resizes, 1);
    assert_eq!(st.exit_code, Some(0));

    let (arch, max_beat) = decoded.replay_into_pinot(Codec::Zstd);
    let enc = arch.encode().expect("encode pinot");
    let dec = PinotArchive::decode(&enc).expect("decode pinot");
    let mut player = PinotPlayer::from_archive(dec);
    player.seek_beat(max_beat).expect("seek end");
    let v = player.compose_native();
    let mut text = String::new();
    for r in 0..v.screen.rows {
        for c in 0..v.screen.cols {
            let g = v.screen.get_cell(r, c)[L_GLYPH];
            text.push_str(if g == 0 { " " } else { player.glyphs.resolve(g) });
        }
    }
    assert!(text.contains("FRAME2"), "expected FRAME2 in replayed viewport: {text}");
}

#[test]
fn sha256_matches_nist_abc_vector() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn pnraw001_rejects_bad_magic_and_truncation() {
    assert!(RawBeatStream::decode(b"PINOT00200000000").is_err());
    let mut w = RawBeatWriter::new(10, 20);
    w.write_vt_out(0, b"hello");
    let mut bytes = w.into_bytes();
    bytes.pop();
    assert!(RawBeatStream::decode(&bytes).is_err());
}
