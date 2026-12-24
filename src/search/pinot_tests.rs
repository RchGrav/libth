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
        fn screens(&self) -> Result<crate::rec::file::Recording> {
            Err(Error::NotFound)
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
