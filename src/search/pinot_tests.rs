use super::*;
use crate::rec::regions::search::scan_source as scan;
use crate::BEAT_NS as B;
use std::fs;
#[test]
fn local_chunk_search_lands_on_the_byte_change() {
    use crate::pinot::{chunks::ChunkWriter, recorder::PinotRecorder, vt::PinotVt, Codec};
    #[derive(Default)]
    struct Rows(Vec<(Hit, String)>);
    impl Sink for Rows {
        fn checkpoint(&mut self) -> Result<()> {
            Ok(())
        }
        fn add(&mut self, h: Hit, text: String) {
            self.0.push((h, text));
        }
        fn bounds(&mut self, _: [u16; 4]) {}
    }
    let path = std::env::temp_dir().join(format!("search-pn-{}.runs", std::process::id()));
    let dir = path.with_extension("pinot");
    fs::create_dir(&dir).unwrap();
    let mut writer = ChunkWriter::new(&dir, B).unwrap();
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    for (beat, bytes) in [(0, "before\r\n"), (7, "target\r\n"), (15, "after")] {
        vt.feed(&mut rec, bytes.as_bytes());
        let frame = rec.commit_beat(beat).unwrap();
        writer.append(&rec, &frame).unwrap();
    }
    let mut rows = Rows::default();
    let scope = Scope {
        row: -1,
        start: B,
        end: 20 * B,
        ..Default::default()
    };
    scan(&path, scope, &mut rows).unwrap();
    let hits: Vec<_> = rows.0.iter().filter(|(_, s)| s == "target").collect();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0.at, 8 * B);
    assert_eq!(hits[0].0.reconstruct(&path, 40, 8).unwrap().playback_ns, 8 * B);
    drop(writer);
    fs::remove_dir_all(dir).unwrap();
}
