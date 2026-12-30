use super::*;
use crate::search::scan::{scan_source as scan, Sink};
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

#[derive(Default)]
struct SearchRows(Vec<(Hit, String)>);
impl Sink for SearchRows {
    fn checkpoint(&mut self) -> Result<()> {
        Ok(())
    }
    fn add(&mut self, h: Hit, text: String) {
        self.0.push((h, text));
    }
    fn bounds(&mut self, _: [u16; 4]) {}
}

fn scan_archive(
    archive: crate::pinot::archive::PinotArchive,
    end_beat: u64,
) -> Vec<(Hit, String)> {
    struct MemSource(crate::pinot::archive::PinotArchive);
    impl Source for MemSource {
        fn pinot(&self, _at: u64) -> Result<Option<(u64, crate::pinot::archive::PinotArchive)>> {
            Ok(Some((B, self.0.clone())))
        }
    }
    let mut rows = SearchRows::default();
    let scope = Scope {
        row: -1,
        start: B,
        end: (end_beat + 2) * B,
        ..Default::default()
    };
    scan(&MemSource(archive), scope, &mut rows).unwrap();
    rows.0
}

#[test]
fn logical_patch_does_not_reemit_untouched_lines() {
    use crate::pinot::{recorder::PinotRecorder, vt::PinotVt, Codec};
    let mut rec = PinotRecorder::new(10, 40, Codec::Stored);
    let mut vt = PinotVt::new(10, 40);
    for i in 0..20 {
        vt.feed(&mut rec, format!("unique-row-{i:02}\r\n").as_bytes());
    }
    rec.commit_beat(0).unwrap();

    // Patch line 2 directly while leaving lines 3..20 untouched.
    let mut updated = rec.logical.lines[2].clone();
    updated.text = "unique-row-02-edited".to_owned();
    rec.logical_patch(2, updated);
    rec.commit_beat(1).unwrap();

    let rows = scan_archive(rec.finish(), 5);
    for i in 3..20 {
        let needle = format!("unique-row-{i:02}");
        let count = rows.iter().filter(|(_, t)| t == &needle).count();
        assert_eq!(count, 1, "untouched line {needle} emitted {count} times");
    }
    assert!(rows.iter().any(|(_, t)| t == "unique-row-02-edited"));
}

#[test]
fn ed3_reflow_does_not_duplicate_pre_resize_scrollback_in_search() {
    use crate::pinot::{recorder::PinotRecorder, vt::PinotVt, Codec};
    let mut rec = PinotRecorder::new(12, 40, Codec::Stored);
    let mut vt = PinotVt::new(12, 40);
    for i in 0..25 {
        vt.feed(&mut rec, format!("history-entry-{i:02}\r\n").as_bytes());
    }
    vt.feed(&mut rec, b"rule\r\ninput\r\nstatus\x1b[2A\r");
    rec.commit_beat(0).unwrap();

    // Resize + ED 3 replay introducing a wrap change (triggers LogicalReflow).
    vt.on_resize(&mut rec, 12, 20);
    let mut redraw = Vec::from(b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h");
    for i in 0..25 {
        redraw.extend_from_slice(format!("history-entry-{i:02}\r\n").as_bytes());
    }
    redraw.extend_from_slice(b"post-resize-new-line\r\nrule\r\ninput\r\nstatus\x1b[2A\r\x1b[?2026l");
    vt.feed(&mut rec, &redraw);
    rec.commit_beat(1).unwrap();

    let rows = scan_archive(rec.finish(), 5);
    for i in 0..25 {
        let needle = format!("history-entry-{i:02}");
        let count = rows.iter().filter(|(_, t)| t == &needle).count();
        assert_eq!(count, 1, "line {needle} duplicated {count} times across ED3 reflow");
    }
    let post = rows
        .iter()
        .filter(|(_, t)| t == "post-resize-new-line")
        .count();
    assert_eq!(post, 1, "expected post-resize line once, got {post}");
}

#[test]
fn inline_streaming_osc8_and_spinner_yields_single_search_entries() {
    use crate::pinot::{recorder::PinotRecorder, vt::PinotVt, Codec};
    let rows_h = 20u16;
    let cols_w = 80u16;
    let rule = "─".repeat(usize::from(cols_w));
    let mut rec = PinotRecorder::new(rows_h, cols_w, Codec::Stored);
    let mut vt = PinotVt::new(rows_h, cols_w);
    let mut beat = 0u64;
    let mut link_id = 1u64;

    let body: Vec<String> = (0..30)
        .map(|i| format!("stream-item-{i:02}"))
        .collect();
    let frame = |top: usize, vis: usize, lid: &mut u64, scroll: bool| -> Vec<u8> {
        let mut b = Vec::from(b"\x1b[?2026h");
        if scroll {
            // Scroll the primary screen up 1 row from the prompt row (`rows - 3`) before repainting.
            b.extend_from_slice(b"\r\n\n\n");
        }
        let up = if scroll { 19 } else { 2 };
        b.extend_from_slice(format!("\r\x1b[{up}A").as_bytes());
        for (rel, idx) in (top..(top + vis).min(body.len())).enumerate() {
            if rel == 3 {
                *lid += 1;
                b.extend_from_slice(
                    format!(
                        "{} \x1b[34;4m\x1b]8;id=jk{lid:08x};file:///a.rs\x07a.rs\x1b[m\x1b]8;;\x07\x1b[K\r\n",
                        body[idx]
                    )
                    .as_bytes(),
                );
            } else {
                b.extend_from_slice(format!("{}\x1b[K\r\n", body[idx]).as_bytes());
            }
        }
        b.extend_from_slice(
            format!("⠋ Generating...\x1b[K\r\n{rule}\r\n>\x1b[K\r\n{rule}\r\nesc\x1b[K\x1b[2A\r\x1b[2C\x1b[?2026l")
                .as_bytes(),
        );
        b
    };

    vt.feed(&mut rec, format!("⠋ Ready\r\n{rule}\r\n>\r\n{rule}\r\nesc\x1b[2A\r\x1b[2C").as_bytes());
    rec.commit_beat(beat).unwrap();
    beat += 1;

    for top in 0..=15 {
        vt.feed(&mut rec, &frame(top, 15, &mut link_id, top > 0));
        if rec.commit_beat(beat).is_some() {
            beat += 1;
        }
        vt.feed(&mut rec, b"\x1b[?2026h\r\x1b[2A\xe2\xa3\xaf Generating...\n\n\x1b[?2026l");
        if rec.commit_beat(beat).is_some() {
            beat += 1;
        }
    }

    let rows = scan_archive(rec.finish(), beat + 5);
    for (i, line) in body.iter().enumerate() {
        let count = rows.iter().filter(|(_, t)| t.starts_with(line)).count();
        assert_eq!(count, 1, "row {i:02} appeared {count} times in search results");
    }
}

#[test]
fn frame_times_cover_only_matching_spans_and_skip_non_matching_gaps() {
    use crate::pinot::{recorder::PinotRecorder, vt::PinotVt, Codec};
    use std::time::Duration;
    struct MemSource(crate::pinot::archive::PinotArchive);
    impl Source for MemSource {
        fn pinot(&self, _at: u64) -> Result<Option<(u64, crate::pinot::archive::PinotArchive)>> {
            Ok(Some((B, self.0.clone())))
        }
    }
    let mut rec = PinotRecorder::new(4, 32, Codec::Stored);
    let mut vt = PinotVt::new(4, 32);
    // Beat 0..2: unrelated output
    vt.feed(&mut rec, b"intro-0\r\n");
    rec.commit_beat(0).unwrap();
    vt.feed(&mut rec, b"intro-1\r\n");
    rec.commit_beat(2).unwrap();
    // Beat 6: needle appears and stays visible on beat 7, then scrolls off by beat 12
    vt.feed(&mut rec, b"NEEDLE-ALPHA\r\n");
    rec.commit_beat(6).unwrap();
    vt.feed(&mut rec, b"after-1\r\n");
    rec.commit_beat(7).unwrap();
    vt.feed(&mut rec, b"push-1\r\npush-2\r\npush-3\r\npush-4\r\n");
    rec.commit_beat(12).unwrap();
    // Beat 15..18: dead non-matching gap
    vt.feed(&mut rec, b"filler-a\r\n");
    rec.commit_beat(15).unwrap();
    // Beat 22: second needle episode
    vt.feed(&mut rec, b"NEEDLE-BETA\r\n");
    rec.commit_beat(22).unwrap();

    let scope = Scope {
        row: -1,
        start: B,
        end: 30 * B,
        center: B,
        ..Default::default()
    };
    let mut search = Search::from_source(MemSource(rec.finish()), scope).unwrap();
    search.edit("needle".into(), Action::Update, 20, 1).unwrap();
    let watch = search.watch();
    let mut cur = 0;
    loop {
        if let Some((seq, p)) = watch.wait(cur, Duration::from_secs(3)).unwrap() {
            cur = seq;
            if p.info.generation == 1 && p.info.done {
                break;
            }
        }
    }
    let page = search.page();
    assert_eq!(page.all_hits.len(), 2);
    assert_eq!(page.all_hits[0].at, 7 * B);
    assert_eq!(page.all_hits[1].at, 23 * B);
    // Matching spans include beats 6 & 7 (times 7*B, 8*B) and beat 22 (23*B),
    // and exclude intro beats (1*B, 3*B) and dead gap beats (13*B, 16*B).
    assert!(page.frame_times.contains(&(7 * B)));
    assert!(page.frame_times.contains(&(8 * B)));
    assert!(page.frame_times.contains(&(23 * B)));
    assert!(!page.frame_times.contains(&(B)));
    assert!(!page.frame_times.contains(&(3 * B)));
    assert!(!page.frame_times.contains(&(13 * B)));
    assert!(!page.frame_times.contains(&(16 * B)));
}

#[test]
fn full_screen_clear_ends_primary_logical_line_visibility_span() {
    use crate::pinot::{raw_beat::{RawBeatStream, RawBeatWriter}, Codec};
    use std::time::Duration;
    struct MemSource(crate::pinot::archive::PinotArchive);
    impl Source for MemSource {
        fn pinot(&self, _at: u64) -> Result<Option<(u64, crate::pinot::archive::PinotArchive)>> {
            Ok(Some((B, self.0.clone())))
        }
    }
    let mut w = RawBeatWriter::new(18, 40);
    w.write_vt_out(0, b"BEAT-1 ALPHA-NEEDLE\r\n");
    for _ in 0..7 { w.write_beat(); }
    w.write_vt_out(0, b"\x1b[2J\x1b[HBEAT-2 gap without target\r\n");
    for _ in 0..20 { w.write_beat(); }
    w.write_vt_out(0, b"\x1b[2J\x1b[HBEAT-3 OMEGA-NEEDLE\r\n");
    for _ in 0..4 { w.write_beat(); }
    w.write_end(0);
    let (arch, _) = RawBeatStream::decode(&w.into_bytes()).unwrap().replay_into_pinot(Codec::Stored);

    let scope = Scope {
        row: -1,
        start: B,
        end: 35 * B,
        center: B,
        ..Default::default()
    };
    let mut search = Search::from_source(MemSource(arch), scope).unwrap();
    search.edit("needle".into(), Action::Update, 20, 1).unwrap();
    let watch = search.watch();
    let mut cur = 0;
    loop {
        if let Some((seq, p)) = watch.wait(cur, Duration::from_secs(3)).unwrap() {
            cur = seq;
            if p.info.generation == 1 && p.info.done {
                break;
            }
        }
    }
    let page = search.page();
    assert_eq!(page.all_hits.len(), 2);
    // Non-matching gap beat (BEAT-2 around beat 7..9) must NOT appear in frame_times!
    assert!(page.frame_times.iter().all(|&t| !(5 * B..26 * B).contains(&t)), "unexpected gap beat in {:?}", page.frame_times);
}

#[test]
fn interval_search_reuses_sealed_chunks_and_lands_at_absolute_line() {
    use crate::{
        ffi_rec::metrics::snapshot,
        pinot::{chunks::ChunkWriter, logical::LineRecord, recorder::PinotRecorder, Codec},
        search::scan::scan_cached,
    };
    struct Recording(PathBuf);
    impl Drop for Recording {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let path = std::env::temp_dir().join(format!("search-window-{}.runs", std::process::id()));
    let dir = Recording(path.with_extension("pinot"));
    fs::create_dir(&dir.0).unwrap();
    let mut writer = ChunkWriter::new(&dir.0, B).unwrap();
    let mut rec = PinotRecorder::new(4, 80, Codec::Stored);
    const CHUNKS: u64 = 12;
    // Seal enough bytes to promote a spare anchor in each non-key chunk.
    for i in 0..CHUNKS {
        for j in 0..1000 {
            rec.logical_append(LineRecord::plain(format!("chunk {i} row {j:070}"), true));
        }
        let frame = rec.commit_beat(i * 2).unwrap();
        writer.append(&rec, &frame).unwrap();
        rec.logical_append(LineRecord::plain(format!("needle-{i}"), true));
        let frame = rec.commit_beat(i * 2 + 1).unwrap();
        writer.append(&rec, &frame).unwrap();
        writer.seal().unwrap();
    }

    let scope = Scope {
        row: -1,
        start: 8 * B,
        end: 8 * B,
        ..Default::default()
    };
    let mut catalog = Default::default();
    let mut rows = SearchRows::default();
    let before = snapshot();
    scan_cached(&mut catalog, &path, scope, &mut rows).unwrap();
    let scan_stats = snapshot() - before;
    assert_eq!(scan_stats.chunks_total, CHUNKS);
    assert!((1..=2).contains(&scan_stats.chunks_decoded));
    assert_eq!(rows.0.len(), 1);
    let (hit, text) = &rows.0[0];
    assert_eq!(text, "needle-3");
    assert_eq!((hit.line, hit.at), (4 * 1001, 8 * B));

    let mut repeated = SearchRows::default();
    let before = snapshot();
    scan_cached(&mut catalog, &path, scope, &mut repeated).unwrap();
    assert_eq!((snapshot() - before).chunks_decoded, 0);
    assert_eq!(repeated.0, rows.0);

    let before = snapshot();
    let landing = hit.reconstruct(&path, 80, 4).unwrap();
    let work = snapshot() - before;
    assert!((1..=2).contains(&work.chunks_decoded));
    let row: Vec<_> = (0..8)
        .flat_map(|x| landing.state.cell_ref(0, 3, x).unwrap().text.iter().copied())
        .collect();
    assert_eq!(row, b"needle-3");

    // Increasing the recording interval through the next seal visits one
    // new chunk. It must not emit text already present before that interval.
    let mut later = SearchRows::default();
    let before = snapshot();
    let next = Scope { start: 10 * B, end: 10 * B, ..scope };
    scan_cached(&mut catalog, &path, next, &mut later).unwrap();
    assert_eq!((snapshot() - before).chunks_decoded, 1);
    assert_eq!(later.0.len(), 1);
    assert_eq!(later.0[0].1, "needle-4");

    let end = 2 * CHUNKS * B;
    let mut whole = SearchRows::default();
    let before = snapshot();
    scan_cached(&mut catalog, &path, Scope { start: B, end, ..next }, &mut whole).unwrap();
    let full_work = snapshot() - before;
    for i in 0..CHUNKS {
        let expected = format!("needle-{i}");
        assert_eq!(whole.0.iter().filter(|(_, text)| *text == expected).count(), 1);
    }

    // A frame-only request has no logical row to seek. It should keep the
    // target and its anchor even when the older arena exceeds the chunk LRU.
    let frame = Hit { at: end, time: end, ..Hit::default() };
    let before = snapshot();
    let latest = frame.reconstruct(&path, 80, 4).unwrap();
    let local = snapshot() - before;
    assert!((1..=2).contains(&local.chunks_decoded));
    assert_eq!(latest.state.cell_ref(0, 3, 0).unwrap().text, b"n");

    // An old logical line at this same beat requires the intervening edits,
    // but each source chunk must be decoded and assembled only once.
    let first = Hit { line: 1, ..frame };
    let before = snapshot();
    let oldest = first.reconstruct(&path, 80, 4).unwrap();
    let distant = snapshot() - before;
    assert_eq!(distant.chunks_decoded, CHUNKS);
    let painted: u64 = (0..4)
        .flat_map(|y| (0..80).map(move |x| (y, x)))
        .map(|(y, x)| oldest.state.cell_ref(0, y, x).unwrap().text.len() as u64)
        .sum();
    assert_eq!(distant.bytes_copied, full_work.bytes_copied + painted);
    assert_eq!(oldest.state.cell_ref(0, 0, 0).unwrap().text, b"c");
    assert_eq!(oldest.state.cell_ref(0, 0, 6).unwrap().text, b"0");

    // A new patch can explicitly depend on the oldest line. Resolve it
    // before assembling the window instead of repeatedly copying the suffix.
    rec.logical_patch(0, LineRecord::plain("revised first row", true));
    let frame = rec.commit_beat(2 * CHUNKS).unwrap();
    writer.append(&rec, &frame).unwrap();
    let at = end + B;
    let mut edited = SearchRows::default();
    let before = snapshot();
    scan(&path, Scope { start: at, end: at, ..scope }, &mut edited).unwrap();
    let work = snapshot() - before;
    assert_eq!(work.chunks_decoded, CHUNKS + 1);
    assert_eq!(work.bytes_copied, full_work.bytes_copied);
    assert_eq!(edited.0.len(), 1);
    assert_eq!((edited.0[0].0.line, edited.0[0].1.as_str()), (1, "revised first row"));
}
