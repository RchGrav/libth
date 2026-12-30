use super::*;
use crate::pinot::{logical::LineRecord, player::PinotPlayer};
use linked::Change;
use std::sync::atomic::AtomicUsize;

const SESSION: u64 = 1234;

struct Recording(PathBuf);
impl Recording {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "pinot-window-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Recording {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn commit(writer: &mut ChunkWriter, rec: &mut PinotRecorder, beat: u64) {
    let f = rec.commit_beat(beat).unwrap();
    writer.append(rec, &f).unwrap();
}

#[test]
fn tiny_independent_chunks_include_the_rest_of_the_picture() {
    let root = Recording::new();
    let mut writer = ChunkWriter::new(&root.0, SESSION).unwrap();
    let mut rec = PinotRecorder::new(4, 80, Codec::Stored);
    for i in 0..12 {
        rec.resize_spatial(80 + i as u16 % 2, 0, 4, 0, false);
        rec.logical_append(LineRecord::plain(format!("r{i}"), true));
        commit(&mut writer, &mut rec, i);
        writer.seal().unwrap();
    }
    let list = ChunkList::open(&root.0).unwrap();
    let before = metrics::snapshot();
    let (a, origin, tail, first) = list.window(list.len(), 1, &AtomicBool::new(false)).unwrap();
    let work = metrics::snapshot() - before;
    assert_eq!(origin, SESSION);
    assert_eq!(work.chunks_decoded, 4);
    assert_eq!((first, tail.line_base()), (8, 8));
    let mut player = PinotPlayer::from_archive(a);
    player.seek_beat(11).unwrap();
    assert_eq!(player.logical_head, 4);
    for id in 0..4 {
        assert_eq!(player.get_line(id).unwrap().text, format!("r{}", 8 + id));
    }
    assert_eq!(list.at_time(SESSION + 9 * BEAT_NS), 10);
    assert_eq!(list.first_ns(10), SESSION + 10 * BEAT_NS);
}

#[test]
fn compact_tail_survives_local_edits_append_and_spare_promotion() {
    let root = Recording::new();
    let mut writer = ChunkWriter::new(&root.0, SESSION).unwrap();
    let mut rec = PinotRecorder::new(4, 80, Codec::Stored);
    for i in 0..5 {
        // Over 64 KiB on disk before sealing, so each chunk without a
        // keyframe receives a spare and becomes the next spatial base.
        for j in 0..1000 {
            rec.logical_append(LineRecord::plain(
                format!("{i}-{j} {}", "a".repeat(68)),
                true,
            ));
        }
        commit(&mut writer, &mut rec, i * 2);
        rec.logical_patch(
            i * 1000 + 7,
            LineRecord::plain(format!("patched-{i}"), true),
        );
        commit(&mut writer, &mut rec, i * 2 + 1);
        if i != 4 {
            writer.seal().unwrap();
        }
    }
    let cancel = AtomicBool::new(false);
    let list = ChunkList::open(&root.0).unwrap();
    let (a, origin, mut tail, first) = list.window(list.len(), 1, &cancel).unwrap();
    assert_eq!(origin, SESSION);
    assert_eq!((first, tail.line_base()), (3, 3000));
    let mut player = PinotPlayer::from_archive(a);
    for (beat, expected) in [(9, "patched-4"), (8, "4-7 "), (9, "patched-4")] {
        player.seek_beat(beat).unwrap();
        assert!(player.get_line(1007).unwrap().text.starts_with(expected));
    }
    let before = metrics::snapshot();
    let _ = list.window(list.len(), 1, &cancel).unwrap();
    let cached = metrics::snapshot() - before;
    assert_eq!((cached.chunks_decoded, cached.bytes_read), (0, 0));
    writer.seal().unwrap();
    rec.logical_append(LineRecord::plain("after rotation", true));
    commit(&mut writer, &mut rec, 10);
    let next = ChunkList::open(&root.0).unwrap();
    next.inherit_cache(&list);
    let Change::SealedTail { len } = next.change_since(&list) else {
        panic!("expected only the active chunk to be replaced");
    };
    let read = |at, dst: &mut [u8]| next.read(at, dst).map_err(|_| Error::Io);
    tail.accept_seal(&mut player, len, read).unwrap();
    tail.refresh(&mut player, next.size, read).unwrap();
    player.seek_beat(10).unwrap();
    assert_eq!(player.logical_head, 2001);
    assert_eq!(player.get_line(2000).unwrap().text, "after rotation");
    player.seek_beat(8).unwrap();
    assert!(player.get_line(1007).unwrap().text.starts_with("4-7 "));
}
