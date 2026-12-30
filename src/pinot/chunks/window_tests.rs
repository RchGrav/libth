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

#[test]
fn active_thalt_window_decodes_locally_without_falling_back_to_chunk_zero() {
    let root = Recording::new();
    let mut writer = ChunkWriter::new(&root.0, SESSION).unwrap();
    let mut rec = PinotRecorder::new(4, 80, Codec::Stored);
    rec.logical_append(LineRecord::plain("before-ed3", true));
    rec.switch_thalt(1);
    commit(&mut writer, &mut rec, 0);
    writer.seal().unwrap();
    assert!(rec.active_thalt != 0, "expected CSI 3 J to switch active_thalt");
    for i in 1..8u64 {
        for j in 0..1000 {
            rec.logical_append(LineRecord::plain(
                format!("thalt-{i}-{j} {}", "b".repeat(64)),
                true,
            ));
        }
        commit(&mut writer, &mut rec, i);
        writer.seal().unwrap();
    }
    let list = ChunkList::open(&root.0).unwrap();
    let before = metrics::snapshot();
    let (a, _, tail, first) = list.window(list.len(), 1, &AtomicBool::new(false)).unwrap();
    let work = metrics::snapshot() - before;
    assert!(
        first >= 6 && work.chunks_decoded <= 2,
        "expected localized thalt window (first={first}, decoded={})",
        work.chunks_decoded
    );
    assert_eq!(a.active_thalt, rec.active_thalt);
    assert!(tail.line_base() >= 5000);
    let mut player = PinotPlayer::from_archive(a);
    player.seek_beat(7).unwrap();
    let last_id = (player.logical_head as usize) - 1;
    assert!(player.get_line(last_id).unwrap().text.starts_with("thalt-7-999 "));
}

#[test]
fn large_logical_reflow_hunk_resyncs_by_line_anchors_without_dumping_tail() {
    use crate::pinot::logical_reflow_diff::diff_lines;
    let mut old = Vec::with_capacity(8000);
    for i in 0..8000usize {
        old.push(LineRecord::plain(
            format!("anchor-line-{i:05} payload-{}", "x".repeat(80)),
            true,
        ));
    }
    let mut new = old.clone();
    // Replace ~60 KiB (> 32 KiB hash16 horizon) near the front while keeping 7,400 trailing lines (~740 KiB) intact,
    // plus 1 line changed near the end so suffix trimming alone cannot strip the 740 KiB middle.
    for (i, slot) in new.iter_mut().enumerate().slice_or_skip(10, 620) {
        *slot = LineRecord::plain(
            format!("rewritten-block-{i:05} {}", "y".repeat(82)),
            true,
        );
    }
    new[7990] = LineRecord::plain("tail-tweak-7990".to_owned(), true);

    let (ops, appends) = diff_lines(0, &old, &new);
    assert!(appends.is_empty());
    assert_eq!(ops.len(), 1);
    assert!(
        ops[0].stream.len() < 140_000,
        "expected resynced stream < 140 KiB, got {} B",
        ops[0].stream.len()
    );
    let start = ops[0].start_line as usize;
    let end = start + ops[0].old_lines as usize;
    let forward = ops[0].apply(&old[start..end], false).unwrap();
    assert_eq!(forward, &new[start.. start + ops[0].new_lines as usize]);
    let backward = ops[0].apply(&forward, true).unwrap();
    assert_eq!(backward, &old[start..end]);
}

trait SliceRangeExt<T> {
    fn slice_or_skip(self, lo: usize, hi: usize) -> std::iter::Take<std::iter::Skip<Self>>
    where
        Self: Iterator + Sized;
}
impl<I: Iterator> SliceRangeExt<I::Item> for I {
    fn slice_or_skip(self, lo: usize, hi: usize) -> std::iter::Take<std::iter::Skip<Self>> {
        self.skip(lo).take(hi - lo)
    }
}

#[test]
fn seek_before_repacked_major_keyframe_does_not_corrupt_glyph_epoch() {
    use crate::pinot::vt::PinotVt;
    let mut rec = PinotRecorder::new(6, 40, Codec::Stored);
    let mut vt = PinotVt::new(6, 40);
    // Enter alt-screen spatial grid with non-ASCII Unicode glyphs, step 10 beats,
    // then promote a new Major Keyframe that repacks glyph IDs across ASCII/Unicode swaps.
    vt.feed(&mut rec, "\x1b[?1049h\x1b[H⠋ αβγδεζηθ status line 01".as_bytes());
    rec.commit_beat(0).unwrap();
    for b in 1..=12u64 {
        vt.feed(
            &mut rec,
            format!("\x1b[H⠙ item-{b:02} ◆◇◆◇ progress").as_bytes(),
        );
        rec.commit_beat(b).unwrap();
    }
    // Major rewrite (>= 50% of grid with fresh Unicode slots) triggers Major Keyframe 2.0 repack.
    vt.feed(
        &mut rec,
        "\x1b[H████████████████████████████████████████\r\n\
         ▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓\r\n\
         ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒\r\n\
         ░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░\r\n\
         ════════════════════════════════════════"
            .as_bytes(),
    );
    rec.commit_beat(13).unwrap();

    let archive = rec.finish();
    let mut player = PinotPlayer::from_archive(archive);
    // Rewind every beat 13 -> 0 across the Major Keyframe boundary: zero Corrupt errors!
    for b in (0..=13u64).rev() {
        player
            .seek_beat(b)
            .unwrap_or_else(|e| panic!("seek_beat({b}) failed across major keyframe repack: {e:?}"));
    }
}
