//! Check the uncompressed stream itself, in addition to playback.
use th::rec::{
    chunk::Chunk,
    color_indexed, color_rgb,
    frame::Frame,
    play::{undo, Note},
    recorder::{CellIn, Recorder},
};
use th::{calls::Calls, io::MemStorage, lifetimes::Runs, reader::Reader, Error, BEAT_NS};

fn allocated(frame: &Frame) -> usize {
    frame
        .screens
        .iter()
        .flat_map(|s| &s.layers)
        .map(|l| l.bytes())
        .sum()
}

#[test]
fn immediate_xor_undo_unchanged_cells_and_byte_planes() {
    let mut rec = Recorder::new(24, 80, 0);
    let initial = rec.frame().clone();
    assert_eq!(allocated(rec.frame()), 0);
    rec.begin_ordered();
    let a = CellIn {
        text: b"A",
        ..CellIn::default()
    };
    let b = CellIn { text: b"B", ..a };
    rec.write(0, 0, 0, &[a]).unwrap();
    assert_eq!(allocated(rec.frame()), 80 * 24);
    let cut = rec.tail().unwrap().body.len();
    assert!(!rec.write(0, 0, 0, &[a]).unwrap());
    assert_eq!(rec.tail().unwrap().body.len(), cut);
    rec.write(0, 0, 0, &[b]).unwrap();
    rec.write(0, 0, 0, &[a]).unwrap();
    // A and B are 34 and 35 in the ASCII dictionary. A left step and
    // exactly one XOR byte are required each time.
    assert_eq!(
        &rec.tail().unwrap().body[cut..],
        &[226, 0, 1, 1, 226, 0, 1, 1]
    );
    let styled = CellIn {
        fg: 257 + 0xff0000,
        attr: 1,
        ..a
    };
    rec.write(0, 0, 0, &[styled]).unwrap();
    assert_eq!(
        rec.frame().screens[0].cell(0),
        [34, color_rgb(255, 0, 0), 0, 1, 0, 0]
    );
    assert_eq!(color_rgb(255, 0, 0), color_indexed(196));
    assert_eq!(allocated(rec.frame()), 3 * 80 * 24);
    rec.try_end_change().unwrap();
    let bytes = rec.tail().unwrap().body.to_vec();
    for beat in [1, 16, 3840, 1_000_000] {
        assert!(!rec.write(beat * BEAT_NS, 0, 0, &[styled]).unwrap());
        rec.cursor(beat * BEAT_NS, 0, 1).unwrap();
        assert_eq!(rec.tail().unwrap().body, bytes);
        assert!(rec.take_chunks().is_empty());
    }
    rec.finish().unwrap();
    let raw = rec.take_chunks();
    assert_eq!(raw.len(), 1);
    let c = Chunk::parse(&raw[0]).unwrap().0;
    let mut notes = Vec::new();
    let mut frame = c.seek(0, None, Some(&mut notes)).unwrap();
    assert_eq!(frame, *rec.frame());
    for expected in [34, 35, 34, 0] {
        let keep = notes
            .iter()
            .rposition(|n| matches!(n, Note::Cell { .. }))
            .unwrap();
        undo(&mut frame, &mut notes, keep);
        assert_eq!(frame.screens[0].cell(0), [expected, 0, 0, 0, 0, 0]);
    }
    undo(&mut frame, &mut notes, 0);
    assert_eq!(frame, initial);
}

#[test]
fn redraw_prefix_costs_nothing_even_if_divided_across_reads() {
    fn write(split: bool) -> Vec<u8> {
        let mut rec = Recorder::new(2, 8, 0);
        let line: Vec<_> = b"HELLO!"
            .iter()
            .map(|b| CellIn {
                text: std::slice::from_ref(b),
                ..Default::default()
            })
            .collect();
        rec.write(0, 0, 0, &line[..5]).unwrap();
        let cut = rec.tail().unwrap().body.len();
        if split {
            for (i, cell) in line.iter().enumerate() {
                rec.begin_ordered();
                rec.write(0, 0, i as u16, std::slice::from_ref(cell))
                    .unwrap();
                rec.try_end_change().unwrap();
            }
        } else {
            rec.write(0, 0, 0, &line).unwrap();
        }
        assert_eq!(&rec.tail().unwrap().body[cut..], &[2]);
        rec.finish().unwrap();
        rec.take_chunks().pop().unwrap()
    }
    assert_eq!(write(true), write(false));
}

#[test]
fn relaunch_recovers_only_complete_run_events() {
    let mut bytes = MemStorage::default();
    let mut writer = Runs::open(bytes).unwrap();
    writer.begin_run(1, 1, b"").unwrap();
    for i in 2..5000 {
        writer.advance_time(i).unwrap();
    }
    writer.end_run(5000, 1, 7).unwrap();
    bytes = writer.into_storage();
    assert_eq!(bytes.bytes.len(), 69);
    let mut damaged = bytes.bytes.clone();
    damaged[20] ^= 1;
    assert!(matches!(
        Reader::open(MemStorage { bytes: damaged }),
        Err(Error::Corrupt)
    ));
    for length in 49..69 {
        let mut runs = Runs::open(MemStorage {
            bytes: bytes.bytes[..length].to_vec(),
        })
        .unwrap();
        runs.begin_run(5100, 1, b"xterm").unwrap();
        runs.end_run(5900, 1, 9).unwrap();
        let reader = Reader::open(runs.into_storage()).unwrap();
        assert_eq!(reader.committed_run_count().unwrap(), 2);
        assert_eq!(reader.run(1).unwrap().end_ns, 5099);
        assert_eq!(reader.run(2).unwrap().exit_value, 9);
    }
}

#[test]
fn oversized_resize_is_rejected_before_any_frame_or_chunk_is_allocated() {
    let mut rec = Recorder::new(24, 80, 0);
    assert_eq!(rec.resize(0, 4096, 4096), Err(Error::InvalidArg));
    assert_eq!(rec.frame().rows, 24);
    assert_eq!(allocated(rec.frame()), 0);
    assert!(rec.tail().is_none());
    let mut huge = Recorder::new(u16::MAX, u16::MAX, 0);
    assert_eq!(
        huge.write(
            0,
            0,
            0,
            &[CellIn {
                text: b"a",
                ..CellIn::default()
            }]
        ),
        Err(Error::InvalidArg)
    );
    assert!(huge.tail().is_none());
}
