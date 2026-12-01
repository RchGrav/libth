//! The writer and the reader together: a recording written to an archive,
//! and the screen read back at any moment (SPEC.md §9, §10, §13.3, §14).

mod common;
use common::*;
use std::fs::OpenOptions;

use th::btree::{Tree, TREE_SPATIAL_TIMELINE};
use th::cell::Cell;
use th::change::Change;
use th::commit::recover;
use th::gop::{GopRecord, TRANSPORT_PTY};
use th::io::{FileStorage, MemStorage, Storage};
use th::key::Key;
use th::reader::{Reader, SeekTier};
use th::record::{read_record, KIND_GOP};
use th::state::State;
use th::txn::{Transaction, EVENT_RESIZE};
use th::writer::{Writer, WriterConfig};
use th::{Error, BEAT_NS, SECOND_NS};

const MS: u64 = 1_000_000;
const COLS: u32 = 4;
const ROWS: u32 = 2;

fn screen_of(digit: &str) -> State {
    let mut s = spatial(COLS, ROWS);
    for row in 0..ROWS {
        for col in 0..COLS {
            s.set_cell(0, row, col, &glyph(digit)).unwrap();
        }
    }
    s
}

/// A writer on an empty archive with a run and a span open at time 0.
fn recording(initial: State) -> Writer<MemStorage> {
    recording_at_interval(initial, 1)
}

fn recording_at_interval(initial: State, keyframe_seconds: u32) -> Writer<MemStorage> {
    let cfg = WriterConfig { keyframe_seconds, ..WriterConfig::default() };
    let mut w = Writer::open(MemStorage::default(), cfg).unwrap();
    w.begin_run(0, TRANSPORT_PTY, b"xterm-256color").unwrap();
    w.begin_spatial_span(0, initial).unwrap();
    w
}

#[test]
fn keyframe_interval_limits_patches_and_leaves_idle_beats_unwritten() {
    for interval in [1, 2, 4, 8, 16] {
        let mut w = recording_at_interval(screen_of("0"), interval);
        let active = u64::from(interval) * 16;
        for beat in 0..active {
            let digit = if beat % 2 == 0 { "1" } else { "2" };
            put(&mut w, beat * BEAT_NS + MS, &[(0, 0, glyph(digit))]);
        }
        w.advance_time(u64::from(interval) * SECOND_NS + 2 * SECOND_NS).unwrap();
        let size = w.storage().size().unwrap();
        let idle_end = 3600 * SECOND_NS;
        w.advance_time(idle_end).unwrap();
        assert_eq!(w.storage().size().unwrap(), size);
        put(&mut w, idle_end + MS, &[(0, 0, glyph("3"))]);
        w.end_span(idle_end + SECOND_NS).unwrap();
        let io = w.into_storage();
        let checkpoints: Vec<_> = seconds(&io).into_iter().filter(|(g, _)| g.right_anchor_offset != 0)
            .map(|(g, _)| g.end_ns).collect();
        assert_eq!(checkpoints, [u64::from(interval) * SECOND_NS, idle_end + BEAT_NS]);
        let mut r = Reader::open(io).unwrap();
        for beat in (0..active).rev() {
            let seek = r.seek_time(beat * BEAT_NS + BEAT_NS - 1).unwrap();
            assert_eq!(seek.state.cell(0, 0, 0).unwrap(), glyph(if beat % 2 == 0 { "1" } else { "2" }));
        }
        assert_eq!(r.seek_time(idle_end - MS).unwrap().state.cell(0, 0, 0).unwrap(), glyph("2"));
        assert_eq!(r.seek_time(idle_end + BEAT_NS).unwrap().state.cell(0, 0, 0).unwrap(), glyph("3"));
    }
}

#[test]
fn publishing_idle_time_writes_no_keyframe_and_keeps_later_changes() {
    let mut w = recording(screen_of("0"));
    let idle = 10 * SECOND_NS;
    w.publish_idle_time(idle + 100 * MS).unwrap();
    assert_eq!(recover(w.storage()).unwrap().unwrap().commit.committed_through_ns, idle);
    let size = w.storage().size().unwrap();
    w.publish_idle_time(idle + 200 * MS).unwrap();
    put(&mut w, idle + 300 * MS, &[(0, 0, glyph("1"))]);
    w.publish_idle_time(idle + SECOND_NS + 100 * MS).unwrap();
    assert_eq!(w.storage().size().unwrap(), size);
    w.publish_idle_time(idle + 3 * SECOND_NS).unwrap();
    let io = w.into_storage();
    assert_eq!(seconds(&io).len(), 1);
    let mut r = Reader::open(io).unwrap();
    assert_eq!(r.committed_through_ns(), idle + 3 * SECOND_NS);
    assert_eq!(r.seek_time(idle - MS).unwrap().state.cell(0, 0, 0).unwrap(), glyph("0"));
    assert_eq!(r.seek_time(idle + SECOND_NS).unwrap().state.cell(0, 0, 0).unwrap(), glyph("1"));
}

#[test]
fn resizing_forces_checkpoints_without_restarting_the_beat_clock() {
    let mut w = recording_at_interval(screen_of("0"), 4);
    for beat in 0..90 {
        let at = beat * BEAT_NS + MS;
        if beat == 19 || beat == 23 {
            let before = w.state().unwrap();
            let mut after = before.clone();
            after.resize(if beat == 19 { 6 } else { 5 }, ROWS).unwrap();
            let tx = Transaction { event_kind: EVENT_RESIZE, changes: th::change::diff(before, &after), effects: vec![] };
            w.record_transaction(at, &tx).unwrap();
        } else {
            put(&mut w, at, &[(0, 0, glyph(if beat % 2 == 0 { "1" } else { "2" }))]);
        }
    }
    w.end_span(91 * BEAT_NS).unwrap();
    let io = w.into_storage();
    let checkpoints: Vec<_> = seconds(&io).into_iter().filter(|(g, _)| g.right_anchor_offset != 0)
        .map(|(g, _)| g.end_ns / BEAT_NS).collect();
    assert_eq!(checkpoints, [20, 24, 88]);
    let mut r = Reader::open(io).unwrap();
    for (beat, cols) in [(24, 5), (22, 6), (19, 4), (20, 6), (23, 6), (40, 5)] {
        let seek = r.seek_time(beat * BEAT_NS).unwrap();
        assert_eq!(seek.state.dims().0, cols);
        assert_eq!(u64::from(seek.beat), beat % 16);
    }
}

fn put<S: Storage>(w: &mut Writer<S>, t: u64, cells: &[(u32, u32, Cell)]) {
    let changes = cells
        .iter()
        .map(|(row, col, cell)| {
            let key = Key::cell(0, *row, *col);
            Change::Replace { key, before: w.state().unwrap().get(&key).map(<[u8]>::to_vec), after: Some(cell.encode().unwrap()) }
        })
        .collect();
    w.record_transaction(t, &Transaction { changes, ..Transaction::default() }).unwrap();
}

fn paint<S: Storage>(w: &mut Writer<S>, t: u64, cell: &Cell) {
    let all: Vec<_> = (0..ROWS).flat_map(|row| (0..COLS).map(move |col| (row, col, cell.clone()))).collect();
    put(w, t, &all);
}

fn text(s: &State) -> String {
    (0..ROWS).map(|row| row_text(s, 0, row)).collect::<Vec<_>>().join("/")
}

/// The seconds an archive holds, in order, each with where its record is.
fn seconds(io: &MemStorage) -> Vec<(GopRecord, u64)> {
    let found = recover(io).unwrap().unwrap();
    let tree = Tree { kind: TREE_SPATIAL_TIMELINE, root: found.commit.spatial_timeline_root };
    let mut out = Vec::new();
    tree.scan(io, found.committed_end, (0, 0), &mut |e| {
        let (header, payload) = read_record(io, e.target, found.committed_end).unwrap();
        if header.kind == KIND_GOP {
            out.push((GopRecord::decode(&payload).unwrap(), e.target));
        }
        true
    })
    .unwrap();
    out
}

#[test]
fn the_screen_is_read_back_at_any_moment() {
    let mut w = recording(screen_of("3"));
    paint(&mut w, 100 * MS, &glyph("4"));
    put(&mut w, 1500 * MS, &[(0, 0, glyph("a"))]);
    paint(&mut w, 2200 * MS, &glyph("5"));
    w.end_span(3 * SECOND_NS + 300 * MS).unwrap();
    w.end_run(3 * SECOND_NS + 300 * MS, 1, 0).unwrap();
    let mut r = Reader::open(w.into_storage()).unwrap();
    let mut at = |t: u64| text(&r.seek_time(t).unwrap().state);
    assert_eq!(at(0), "3333/3333");
    assert_eq!(at(50 * MS), "3333/3333");
    assert_eq!(at(200 * MS), "4444/4444");
    assert_eq!(at(SECOND_NS), "4444/4444", "exactly on a second");
    assert_eq!(at(1400 * MS), "4444/4444");
    assert_eq!(at(1600 * MS), "a444/4444");
    assert_eq!(at(2100 * MS), "a444/4444");
    assert_eq!(at(2300 * MS), "5555/5555");
    assert_eq!(at(3 * SECOND_NS + 300 * MS), "5555/5555", "the span's last instant");
    assert_eq!(r.seek_time(3 * SECOND_NS + 301 * MS).err(), Some(Error::NotFound), "after the span no screen was recorded");
    let (run, span) = (r.run(1).unwrap(), r.span(1).unwrap());
    assert_eq!((run.end_ns, run.exit_kind, run.terminal_model.as_slice()), (3_300 * MS, 1, &b"xterm-256color"[..]));
    assert_eq!((span.run_id, span.start_ns, span.end_ns), (1, 0, 3_300 * MS));
    assert_eq!(r.run(2).err(), Some(Error::NotFound));
}

/// §10.2: a beat's transactions are spread evenly over the beat. Two of
/// them fall at a quarter and at three quarters of the way through.
#[test]
fn transactions_inside_a_beat_are_spread_over_it() {
    let mut w = recording(screen_of("3"));
    put(&mut w, 10 * MS, &[(0, 0, glyph("a"))]);
    put(&mut w, 20 * MS, &[(0, 1, glyph("b"))]);
    w.end_span(2 * SECOND_NS).unwrap();
    let mut r = Reader::open(w.into_storage()).unwrap();
    let quarter = BEAT_NS / 4;
    let seek = r.seek_time(quarter - 1).unwrap();
    assert_eq!((text(&seek.state).as_str(), seek.events_applied), ("3333/3333", 0));
    let seek = r.seek_time(quarter).unwrap();
    assert_eq!((text(&seek.state).as_str(), seek.events_applied), ("a333/3333", 1));
    let seek = r.seek_time(3 * quarter).unwrap();
    assert_eq!((text(&seek.state).as_str(), seek.beat, seek.events_applied), ("ab33/3333", 0, 2));
    let seek = r.seek_time(quarter).unwrap();
    assert_eq!((text(&seek.state).as_str(), seek.events_applied), ("a333/3333", 1));
    let seek = r.seek_tier(quarter, SeekTier::Patch).unwrap();
    assert_eq!((text(&seek.state).as_str(), seek.events_applied), ("3333/3333", 0));
    let seek = r.seek_tier(2 * BEAT_NS, SeekTier::Patch).unwrap();
    assert_eq!((text(&seek.state).as_str(), seek.beat), ("ab33/3333", 2));
    let seek = r.seek_tier(2 * BEAT_NS, SeekTier::Anchor).unwrap();
    assert_eq!((text(&seek.state).as_str(), seek.beat), ("3333/3333", 0));
}

/// §10.1: every beat boundary of every second, reached from the nearer
/// capture by patches, is the screen that replaying the journals gives.
#[test]
fn every_boundary_is_reached_from_either_capture() {
    let mut w = recording(screen_of("0"));
    for i in 0..40u64 {
        // A change in most beats of two and a half seconds.
        let digit = char::from(b'1' + (i % 9) as u8).to_string();
        put(&mut w, i * BEAT_NS + MS, &[((i % 2) as u32, (i % 4) as u32, glyph(&digit))]);
    }
    w.end_span(2 * SECOND_NS + 520 * MS).unwrap();
    let io = w.into_storage();
    let all = seconds(&io);
    assert_eq!(all.iter().map(|(g, _)| g.beat_count()).collect::<Vec<_>>(), [16, 16, 9], "the last second is cut to the span");
    let mut r = Reader::open(io).unwrap();
    let mut ordinals = Vec::new();
    for (gop, at) in &all {
        let mut replayed = r.boundary(gop, *at, 0).unwrap();
        for beat in 0..gop.beat_count() {
            assert_eq!(r.boundary(gop, *at, beat).unwrap(), replayed, "second {} beat {beat}", gop.gop_index);
            for (ordinal, tx) in r.journal(gop, *at, beat).unwrap() {
                tx.apply(&mut replayed).unwrap();
                ordinals.push(ordinal);
            }
        }
        assert_eq!(r.boundary(gop, *at, gop.beat_count()).unwrap(), replayed);
    }
    // §3.4: every transaction has its place in one order.
    assert_eq!(ordinals, (1..=40).collect::<Vec<u64>>());
}

/// Amendment A6: a second in which nothing was recorded has no record, and
/// a seek into it gives the screen the last recorded second left.
#[test]
fn a_still_screen_costs_nothing() {
    let mut w = recording(screen_of("3"));
    paint(&mut w, 100 * MS, &glyph("4"));
    w.advance_time(3 * SECOND_NS).unwrap(); // second 0 is written
    let size_after_one_second = w.storage().size().unwrap();
    w.advance_time(60 * SECOND_NS).unwrap(); // a minute of nothing
    assert_eq!(w.storage().size().unwrap(), size_after_one_second, "57 still seconds add not one byte");
    paint(&mut w, 60 * SECOND_NS + 100 * MS, &glyph("5"));
    w.end_span(62 * SECOND_NS).unwrap();
    let io = w.into_storage();
    assert_eq!(seconds(&io).iter().map(|(g, _)| g.gop_index).collect::<Vec<_>>(), [0, 60]);
    let mut r = Reader::open(io).unwrap();
    assert_eq!(text(&r.seek_time(30 * SECOND_NS).unwrap().state), "4444/4444");
    assert_eq!(text(&r.seek_time(61 * SECOND_NS).unwrap().state), "5555/5555");
}

/// A writer that dies loses what it had not committed and nothing else, and
/// the next writer carries on in the same archive.
#[test]
fn a_crash_keeps_every_committed_second() {
    let mut w = recording(screen_of("3"));
    paint(&mut w, 100 * MS, &glyph("4"));
    paint(&mut w, 1100 * MS, &glyph("5"));
    w.advance_time(3 * SECOND_NS).unwrap(); // second 0 is sealed and committed
    paint(&mut w, 3100 * MS, &glyph("6")); // still in memory when it dies
    let mut dead = w.storage().clone();
    dead.append(&[0xEE; 500]).unwrap(); // and a torn write after the commit
    let mut r = Reader::open(dead.clone()).unwrap();
    assert_eq!(r.committed_through_ns(), SECOND_NS);
    assert_eq!(text(&r.seek_time(500 * MS).unwrap().state), "4444/4444");
    assert_eq!(text(&r.seek_time(SECOND_NS).unwrap().state), "4444/4444");

    // The next writer cuts the torn tail off and starts a new run.
    let mut w = Writer::open(dead, WriterConfig::default()).unwrap();
    assert_eq!(w.begin_run(10 * SECOND_NS, TRANSPORT_PTY, b"").unwrap(), 2);
    assert_eq!(w.begin_spatial_span(10 * SECOND_NS, screen_of("7")).unwrap(), 2);
    paint(&mut w, 10 * SECOND_NS + 100 * MS, &glyph("8"));
    w.end_span(11 * SECOND_NS).unwrap();
    w.end_run(11 * SECOND_NS, 2, 9).unwrap();
    let mut r = Reader::open(w.into_storage()).unwrap();
    assert_eq!(text(&r.seek_time(500 * MS).unwrap().state), "4444/4444", "the first run is still there");
    assert_eq!(text(&r.seek_time(10 * SECOND_NS).unwrap().state), "7777/7777");
    assert_eq!(text(&r.seek_time(10 * SECOND_NS + 500 * MS).unwrap().state), "8888/8888");
    assert_eq!((r.run(2).unwrap().exit_kind, r.run(2).unwrap().exit_value), (2, 9));
}

#[test]
fn a_valid_locator_with_torn_group_data_falls_back_on_seek() {
    let mut w = recording(screen_of("3"));
    paint(&mut w, 100 * MS, &glyph("4"));
    w.advance_time(3 * SECOND_NS).unwrap();
    paint(&mut w, 3100 * MS, &glyph("5"));
    w.advance_time(6 * SECOND_NS).unwrap();
    let archive = w.into_storage();
    let groups = seconds(&archive);
    let (group, at) = groups.last().unwrap();
    let now = group.end_ns;
    let (_, anchor) = read_record(&archive, group.right_anchor_offset, *at).unwrap();
    let page = u64::from_le_bytes(anchor[32..40].try_into().unwrap());
    for damage in [at + 32, page + 32] {
        let mut torn = archive.clone();
        torn.bytes[damage as usize..damage as usize + 12].fill(0);
        assert_eq!(recover(&torn).unwrap().unwrap().commit.committed_through_ns, 4 * SECOND_NS);
        let mut r = Reader::open(torn).unwrap();
        assert_eq!(text(&r.seek_time(now).unwrap().state), "4444/4444");
        assert_eq!(r.committed_through_ns(), SECOND_NS);
        r.refresh().unwrap();
        assert_eq!(r.committed_through_ns(), SECOND_NS);
    }
}

#[test]
fn reopening_a_writer_preserves_readers_pinned_to_a_commit() {
    let path = std::env::temp_dir().join(format!("libth-pinned-reader-{}", std::process::id()));
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let mut w = Writer::open(FileStorage::new(file.try_clone().unwrap()), WriterConfig::default()).unwrap();
    w.begin_run(0, TRANSPORT_PTY, b"").unwrap();
    w.begin_spatial_span(0, screen_of("3")).unwrap();
    paint(&mut w, 100 * MS, &glyph("4"));
    w.advance_time(3 * SECOND_NS).unwrap();
    let mut r = Reader::open(FileStorage::new(file.try_clone().unwrap())).unwrap();
    let mut interrupted = w.into_storage();
    interrupted.append(&[0xEE; 700]).unwrap();
    drop(interrupted);
    let mut w = Writer::open(FileStorage::new(file), WriterConfig::default()).unwrap();
    w.begin_run(10 * SECOND_NS, TRANSPORT_PTY, b"").unwrap();
    w.begin_spatial_span(10 * SECOND_NS, screen_of("7")).unwrap();
    w.commit().unwrap();
    assert_eq!(r.committed_through_ns(), SECOND_NS);
    assert_eq!(text(&r.seek_time(500 * MS).unwrap().state), "4444/4444");
    assert_eq!(r.run(2).err(), Some(Error::NotFound));
    r.refresh().unwrap();
    assert_eq!(text(&r.seek_time(10 * SECOND_NS).unwrap().state), "7777/7777");
}

#[test]
fn an_empty_archive_and_misuse() {
    let w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    let mut r = Reader::open(w.into_storage()).unwrap();
    assert_eq!(r.seek_time(0).err(), Some(Error::NotFound));
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    assert_eq!(w.begin_spatial_span(0, screen_of("3")).err(), Some(Error::InvalidArg), "a span needs a run");
    w.begin_run(5, TRANSPORT_PTY, b"").unwrap();
    assert_eq!(w.begin_run(6, TRANSPORT_PTY, b"").err(), Some(Error::InvalidArg), "one run at a time");
    assert_eq!(w.begin_spatial_span(4, screen_of("3")).err(), Some(Error::InvalidArg), "time does not go back");
    w.begin_spatial_span(5, screen_of("3")).unwrap();
    assert_eq!(w.end_run(9, 1, 0).err(), Some(Error::InvalidArg), "the span is still open");
}
