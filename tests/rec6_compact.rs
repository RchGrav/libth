//! The same move bytes serve recording, scrollback, and reverse playback.
use th::rec::{
    chunk::Chunk,
    recorder::{CellIn, Recorder},
    CHUNK_BEATS,
};
use th::BEAT_NS;

fn record(mut rec: Recorder) -> Vec<u8> {
    rec.finish().unwrap();
    let mut records = rec.take_chunks();
    assert_eq!(records.len(), 1);
    records.pop().unwrap()
}

#[test]
fn a_scroll_row_is_stored_once_with_its_wrap_mask() {
    let mut rec = Recorder::new(24, 80, 0);
    for beat in 0..CHUNK_BEATS {
        rec.scroll_rows(beat * BEAT_NS, 0, 23, 1, Some(beat % 2))
            .unwrap();
    }
    let raw = record(rec);
    // Header, one checkpoint, and trailer cost under 128 bytes. Each
    // displacement needs five bytes and each elapsed beat adds one byte.
    assert!(raw.len() < 128 + 6 * CHUNK_BEATS as usize, "{}", raw.len());
    let c = Chunk::parse(&raw).unwrap().0;
    assert_eq!(c.slices(), 1);
    assert_eq!(c.beats().unwrap() as u64, CHUNK_BEATS);
    assert_eq!(c.scrolls().len(), CHUNK_BEATS as usize);
    for (beat, entry) in c.scrolls().iter().enumerate() {
        assert_eq!(entry.time_ns, beat as u64 * BEAT_NS);
        assert_eq!((entry.top, entry.bottom, entry.k), (0, 23, 1));
        assert_eq!(entry.wrap_bits, beat as u64 % 2);
        assert!(entry.explicit);
    }
    assert_eq!(c.record().unwrap(), raw);
}

#[test]
fn repeated_text_updates_do_not_duplicate_the_screen_at_fifteen_seconds() {
    let mut rec = Recorder::new(24, 80, 0);
    let letters = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut snapshots = Vec::new();
    for i in 0..16 {
        for row in 0..24 {
            let line: Vec<_> = (0..80)
                .map(|col| CellIn {
                    text: &letters[(col + row as usize + i) % letters.len()..][..1],
                    ..Default::default()
                })
                .collect();
            rec.write(i as u64 * 240 * BEAT_NS, row, 0, &line).unwrap();
        }
        snapshots.push(rec.frame().clone());
    }
    let raw = record(rec);
    let c = Chunk::parse(&raw).unwrap().0;
    assert_eq!(c.slices(), 1);
    assert!(raw.len() < 34_000, "raw bytes {}", raw.len());
    for (i, want) in snapshots.into_iter().enumerate().rev() {
        assert_eq!(c.seek(i as u32 * 240, None, None).unwrap(), want);
    }
}

#[test]
fn unchanged_palette_on_dense_repaints_is_encoded_once() {
    let mut rec = Recorder::new(40, 100, 0);
    for beat in 0..40 {
        let row: Vec<_> = (0..100)
            .map(|x| CellIn {
                text: if beat % 2 == 0 { b"A" } else { b"B" },
                fg: 10 + x % 17,
                ..Default::default()
            })
            .collect();
        rec.begin_change();
        for y in 0..40 {
            rec.write(beat * BEAT_NS, y, 0, &row).unwrap();
        }
        rec.try_end_change().unwrap();
    }
    let bytes = record(rec);
    assert!(bytes.len() < 20_000, "raw chunk {} bytes", bytes.len());
    let chunk = Chunk::parse(&bytes).unwrap().0;
    for beat in [39, 0, 37, 2] {
        let f = chunk.seek(beat, None, None).unwrap();
        for i in 0..4_000 {
            let cell = f.screens[0].cell(i);
            assert_eq!(cell[1], 10 + (i % 100) as u32 % 17);
            assert_eq!(cell[0], if beat % 2 == 0 { 34 } else { 35 });
        }
    }
}

#[test]
fn oversized_payloads_are_refused_before_reading_or_truncating_a_file() {
    use std::fs;
    use th::rec::{chunk::LeadIn, file::Recording, save::FileRecorder};
    use th::Error;

    let path = std::env::temp_dir().join(format!("th-oversize-{}.th6", std::process::id()));
    let mut rec = FileRecorder::create(&path, 4, 20, 0, 12).unwrap();
    rec.recorder().extra(0, &[b'A'; 64]).unwrap();
    rec.finish(BEAT_NS).unwrap();
    let intact = fs::read(&path).unwrap();
    let head = 16;
    let end = head + LeadIn::parse(&intact[head..]).unwrap().len();
    for field in [23, 28] {
        let mut bytes = intact.clone();
        let pos = head + field;
        bytes[pos..pos + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            Chunk::parse(&bytes[head..]),
            Err(Error::BudgetExceeded)
        ));
        let mut indexed = Recording::from_bytes(bytes.clone()).unwrap();
        assert!(matches!(indexed.record(0), Err(Error::BudgetExceeded)));
        assert!(matches!(indexed.seek(0, None), Err(Error::BudgetExceeded)));
        assert!(matches!(
            Recording::from_bytes(bytes[..end].to_vec()),
            Err(Error::BudgetExceeded)
        ));
        for input in [&bytes[..], &bytes[..end]] {
            fs::write(&path, input).unwrap();
            assert!(matches!(
                FileRecorder::append(&path, 4, 20, BEAT_NS, 12),
                Err(Error::BudgetExceeded)
            ));
            assert_eq!(fs::read(&path).unwrap(), input);
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn browser_search_joins_wrapped_live_and_evicted_rows_only() {
    use std::{fs, process::Command};
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let path = std::env::temp_dir().join(format!("th-wrap-search-{}.chunk", std::process::id()));
    for (mode, flags) in [("terminal", 0xc5), ("grid", 0x85)] {
        let mut rec = Recorder::new(3, 4, 0);
        for (i, row) in [b"abcd", b"efgh", b"hide"].into_iter().enumerate() {
            let cells: Vec<_> = row
                .chunks(1)
                .map(|text| CellIn {
                    text,
                    attr: if i == 2 { 32 } else { 0 },
                    ..Default::default()
                })
                .collect();
            rec.write(0, i as u16, 0, &cells).unwrap();
        }
        let mut extra = *b"\0BM6T\0\x01\0\x01";
        extra[5] = flags;
        rec.extra(0, &extra).unwrap();
        rec.scroll_rows(BEAT_NS, 0, 2, 1, Some(1)).unwrap();
        extra[8] = 0;
        rec.extra(BEAT_NS, &extra).unwrap();
        fs::write(&path, record(rec)).unwrap();
        let result = Command::new("node")
            .arg("web/check_search.js")
            .arg(&path)
            .arg(mode)
            .status()
            .unwrap();
        fs::remove_file(&path).unwrap();
        assert!(result.success(), "browser search in {mode}");
    }
}
