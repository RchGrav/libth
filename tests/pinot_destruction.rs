//! Observe published frames and the recording, not parser bookkeeping.
use th::pinot::{block::BeatOp, holder::HolderCore, Codec, BEAT_NS};
fn output(h: &mut HolderCore, data: &[u8], split: bool) {
    if split {
        for b in data {
            h.on_pty_output(std::slice::from_ref(b));
        }
    } else {
        h.on_pty_output(data);
    }
}

#[test]
fn identical_repaint_is_silent_in_console_inline_and_alt() {
    for (prefix, picture) in [
        (&b""[..], &b"header\r\nbody\r\nstatus"[..]),
        (b"", b"header\r\nbody\r\ninput\r\nstatus\x1b[A\r"),
        (b"\x1b[?1049h", b"header\r\nbody\r\nstatus"),
    ] {
        for clear in [
            &b"\x1b[2J\x1b[H"[..],
            b"\x1b[H\x1b[J",
            b"\x1bc",
            b"\x1b[5;30H\x1b[1J\x1b[H",
        ] {
            for split in [false, true] {
                let mut h = HolderCore::new(5, 30, Codec::Stored, ());
                output(&mut h, prefix, split);
                output(&mut h, picture, split);
                h.try_commit_beat_at(0).unwrap();
                let before = h.rec.finish().encode().unwrap();
                for i in 1..=3 {
                    output(&mut h, clear, split);
                    assert!(h.try_commit_beat_at((2 * i - 1) * BEAT_NS).is_none());
                    output(&mut h, picture, split);
                    let change = h.try_commit_beat_at(2 * i * BEAT_NS);
                    assert!(
                        change.is_none(),
                        "prefix {prefix:?} picture {picture:?} clear {clear:?} split {split}"
                    );
                    assert_eq!(h.rec.finish().encode().unwrap(), before);
                }
            }
        }
    }
}

#[test]
fn repaint_one_cell_keeps_other_console_lines_and_real_erase_survives() {
    let mut h = HolderCore::new(5, 30, Codec::Stored, ());
    h.on_pty_output(b"first\r\nsecond\r\nthird");
    h.try_commit_beat_at(0).unwrap();
    h.on_pty_output(b"\x1b[?2026h\x1b[2J\x1b[Hfirst\r\nsecoNd\r\nthird\x1b[?2026l");
    let f = h.try_commit_beat_at(BEAT_NS).unwrap();
    assert!(
        matches!(
            &f.ops[..],
            [BeatOp::LogicalSplice {
                target_line_id: 1,
                ..
            } | BeatOp::LogicalPatch {
                target_line_id: 1,
                ..
            }]
        ),
        "{:?}",
        f.ops
    );
    assert_eq!(h.rec.logical.lines.len(), 3);
    assert_eq!(h.rec.logical.lines[1].text, "secoNd");
    h.on_pty_output(b"\x1b[2J");
    assert!(h.try_commit_beat_at(2 * BEAT_NS).is_none());
    assert!(h.try_commit_beat_at(3 * BEAT_NS).is_some());
    assert!(h.rec.logical.lines[..3].iter().all(|l| l.truncated));
    assert!(h
        .rec
        .logical
        .lines
        .iter()
        .all(|l| l.truncated || l.text.is_empty()));
}

#[test]
fn a_live_full_picture_applies_the_logical_withdrawal() {
    use th::pinot::{archive::PinotArchive, block::BeatRecord, player::PinotPlayer};
    let mut h = HolderCore::new(8, 40, Codec::Stored, ());
    let mut p = PinotPlayer::from_archive(PinotArchive::new(8, 40, Codec::Stored));
    let mut hex = Vec::new();
    for (i, data) in [b"past\r\nwidget\r\nstatus".as_slice(), b"\x1b[1A\r"]
        .iter()
        .enumerate()
    {
        h.on_pty_output(data);
        let frame = h.try_commit_beat_at(i as u64 * BEAT_NS).unwrap();
        let mut buf = vec![];
        frame.encode(&mut buf);
        hex.push(buf.iter().map(|v| format!("{v:02x}")).collect::<String>());
        let (msg, _) = BeatRecord::decode(&buf, i as u16).unwrap();
        p.apply_forward(&msg).unwrap();
    }
    assert_eq!(p.compose_native().y_spatial, 1);
    assert!(p.get_line(1).unwrap().truncated);
    assert!(p.get_line(2).unwrap().truncated);
    assert!(std::process::Command::new("node")
        .args([
            "-e",
            r#"
      const assert = require('assert');
      const Reader = require('./web/pinot_reader.js')(require('./web/fzstd.js').decompress);
      const p=Reader.createLive(8,40);
      for(const [i,hex] of process.argv.slice(1).entries())
        p.ingestTimedFrame({kind:0,absTick:i*64,frameBytes:Buffer.from(hex,'hex')});
      assert.strictEqual(p.compose().ySpatial,1);
      assert(p.getLine(1).truncated && p.getLine(2).truncated);
    "#
        ])
        .args(hex)
        .status()
        .unwrap()
        .success());
}
