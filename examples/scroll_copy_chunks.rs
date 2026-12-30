//! Same rows as the live capture in scroll_copy_async_test.h. Drive the
//! real writer by beat so the test can rotate without waiting four minutes.
use std::path::Path;
use th::pinot::{chunks::ChunkWriter, logical::LineRecord, recorder::PinotRecorder, Codec};

fn main() {
    let path = Path::new("a11ce.pinot");
    std::fs::create_dir(path).unwrap();
    let mut writer = ChunkWriter::new(path, 789).unwrap();
    let mut recorder = PinotRecorder::new(4, 12, Codec::Stored);
    for beat in 0..16 {
        // Each resize supplies a full anchor for independent window reads.
        recorder.resize_spatial(12, 0, 5 - (beat % 2) as u16, 0, false);
        for id in beat * 5..if beat == 15 { 82 } else { beat * 5 + 5 } {
            let extra = if id == 5 { "abcdeFGHIjk" } else { "" };
            recorder.logical_append(LineRecord::plain(format!("R{id:02}{extra}"), id != 81));
        }
        let frame = recorder.commit_beat(beat).unwrap();
        writer.append(&recorder, &frame).unwrap();
        writer.seal().unwrap();
    }
    assert_eq!(std::fs::read_dir(path).unwrap().count(), 16);
}
