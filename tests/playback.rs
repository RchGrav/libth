//! Playback reuses the screen it has: it steps beats inside a portion of a
//! second, and carries the screen into the portion before or after. An
//! export regroups a recording's journals and places its own checkpoints
//! (SPEC.md §10, §12.3, amendment A12).

mod common;
use common::*;
use std::collections::BTreeSet;
use std::fs::OpenOptions;

use th::btree::{Tree, TREE_SPATIAL_TIMELINE};
use th::change::diff;
use th::commit::recover;
use th::gop::{GopRecord, TRANSPORT_PTY};
use th::io::MemStorage;
use th::reader::{Reader, Seek, SeekTier};
use th::record::{read_record, KIND_GOP};
use th::txn::{Transaction, EVENT_RESIZE};
use th::writer::{Writer, WriterConfig};
use th::{BEAT_NS, SECOND_NS};

const MS: u64 = 1_000_000;
const END: u64 = 48 * SECOND_NS + 300 * MS;

/// 48 seconds on a 4 by 2 screen: changes in two beats of every three, two
/// quiet seconds in every seven, and a resize at second 20.
fn recording(keyframe_seconds: u32) -> MemStorage {
    let cfg = WriterConfig { keyframe_seconds, ..WriterConfig::default() };
    let mut w = Writer::open(MemStorage::default(), cfg).unwrap();
    w.begin_run(0, TRANSPORT_PTY, b"xterm-256color").unwrap();
    w.begin_spatial_span(0, spatial(4, 2)).unwrap();
    for beat in 0..END / BEAT_NS {
        if (beat / 16) % 7 >= 5 || beat % 3 == 1 {
            continue;
        }
        let before = w.state().unwrap().clone();
        let mut after = before.clone();
        let resize = beat == 20 * 16 + 4;
        if resize {
            after.resize(6, 2).unwrap();
        } else {
            let cols = u64::from(after.dims().0);
            let digit = char::from(b'0' + (beat % 10) as u8).to_string();
            after.set_cell(0, (beat % 2) as u32, (beat % cols) as u32, &glyph(&digit)).unwrap();
        }
        if after == before {
            continue;
        }
        let mut tx = Transaction { changes: diff(&before, &after), ..Transaction::default() };
        if resize {
            tx.event_kind = EVENT_RESIZE;
        }
        w.record_transaction(beat * BEAT_NS + 7 * MS, &tx).unwrap();
    }
    w.end_span(END).unwrap();
    w.into_storage()
}

/// The portions of seconds an archive holds, in order.
fn portions(io: &MemStorage) -> Vec<GopRecord> {
    let found = recover(io).unwrap().unwrap();
    let tree = Tree { kind: TREE_SPATIAL_TIMELINE, root: found.commit.spatial_timeline_root };
    let mut out = Vec::new();
    tree.scan(io, found.committed_end, (0, 0), &mut |e| {
        let (header, payload) = read_record(io, e.target, found.committed_end).unwrap();
        if header.kind == KIND_GOP {
            out.push(GopRecord::decode(&payload).unwrap());
        }
        true
    })
    .unwrap();
    out
}

fn fresh(io: &MemStorage, t: u64, tier: SeekTier) -> Seek {
    Reader::open(io.clone()).unwrap().seek_tier(t, tier).unwrap()
}

/// Playing forward and then back through every portion, quiet seconds and
/// the resize included, shows at each moment what a reader that has seen
/// nothing before shows.
#[test]
fn playing_on_and_back_shows_what_a_fresh_seek_shows() {
    for keyframe_seconds in [1, 16] {
        let io = recording(keyframe_seconds);
        for tier in [SeekTier::Journal, SeekTier::Beat] {
            let times: Vec<u64> = (0..=END).step_by(23 * MS as usize).collect();
            let mut playing = Reader::open(io.clone()).unwrap();
            for &t in times.iter().chain(times.iter().rev()) {
                assert_eq!(playing.seek_tier(t, tier).unwrap(), fresh(&io, t, tier), "{keyframe_seconds} s apart, at {t} ns");
            }
        }
    }
}

fn export(io: &MemStorage, start: u64, end: u64) -> MemStorage {
    let path = std::env::temp_dir().join(format!("th-playback-{}-{start}.thst", std::process::id()));
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    Reader::open(io.clone()).unwrap().export(file, start, end, |_| {}).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    MemStorage { bytes }
}

/// A recording with a checkpoint every second exports with checkpoints 15
/// to 16 seconds apart, except where the screen was resized, and with the
/// journals between two checkpoints in one group. Every moment of the range
/// shows what the recording shows.
#[test]
fn an_export_regroups_journals_and_places_its_own_checkpoints() {
    let io = recording(1);
    let source = portions(&io);
    assert!(source.iter().filter(|g| g.right_anchor_offset != 0).count() > 30);
    for (start, end) in [(0, END), (3 * SECOND_NS + 100 * MS, 41 * SECOND_NS + 30 * MS)] {
        let out = export(&io, start, end);
        let all = portions(&out);
        let checkpoints: Vec<u64> = all.iter().filter(|g| g.right_anchor_offset != 0).map(|g| g.end_ns).collect();
        let resize = 20 * SECOND_NS + 5 * BEAT_NS;
        let mut last = start;
        for &at in &checkpoints {
            assert!(at == resize || at - last >= 15 * SECOND_NS, "checkpoint at {at} ns, {last} ns the one before");
            last = at;
        }
        // A group ends with each checkpoint, and holds every portion since
        // the one before.
        for pair in all.windows(2) {
            assert_eq!(pair[0].right_anchor_offset != 0, pair[0].group_offset != pair[1].group_offset);
        }
        let groups: BTreeSet<u64> = all.iter().map(|g| g.group_offset).collect();
        assert!(groups.len() <= checkpoints.len() + 1);
        assert!(out.bytes.len() < io.bytes.len());
        let mut playing = Reader::open(out.clone()).unwrap();
        let mut original = Reader::open(io.clone()).unwrap();
        for t in (start..=end).step_by(29 * MS as usize) {
            assert_eq!(playing.seek_time(t).unwrap().state, original.seek_time(t).unwrap().state, "at {t} ns");
        }
    }
}

/// A lent frame is the screen a fresh reader copies at the same moment,
/// played forward and back; reading a moment again changes nothing (A16).
#[test]
fn a_lent_frame_is_the_screen_a_seek_copies() {
    let io = recording(4);
    let mut lent = Reader::open(io.clone()).unwrap();
    let step = SECOND_NS / 32;
    let moments: Vec<u64> = (1..END / step).map(|i| i * step).collect();
    for &at in moments.iter().chain(moments.iter().rev()) {
        let want = Reader::open(io.clone()).unwrap().seek_time(at).unwrap().state;
        let frame = lent.playback_frame(at, 80, 24).unwrap();
        assert_eq!(frame.state, &want, "at {at}");
        assert!(!lent.playback_frame(at, 80, 24).unwrap().changed, "at {at}");
    }
}
