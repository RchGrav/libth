//! SPEC.md §12 and §14: the record frame, the commit, and what opening an
//! archive finds after a crash.

use th::commit::{recover, write_commit, Commit, COMMIT_RECORD_LEN, LOCATOR_LEN, LOCATOR_MAGIC};
use th::crc::crc32c;
use th::io::{MemStorage, Storage};
use th::record::{read_file_header, read_record, write_file_header, RecordWriter, FILE_HEADER_LEN, KIND_PAGE, KIND_RUN};
use th::Error;

const ID: [u8; 16] = *b"0123456789abcdef";

fn fresh() -> (MemStorage, RecordWriter) {
    let mut io = MemStorage::default();
    write_file_header(&mut io, &ID).unwrap();
    (io, RecordWriter::new(1))
}

fn commit_with(previous: u64, through: u64) -> Commit {
    Commit { previous_commit_offset: previous, committed_through_ns: through, ..Commit::default() }
}

#[test]
fn the_file_header_names_the_format() {
    let (io, _) = fresh();
    assert_eq!(io.bytes.len() as u64, FILE_HEADER_LEN);
    assert_eq!(read_file_header(&io).unwrap(), ID);
    let mut other = io.clone();
    other.bytes[0] = b'X';
    assert_eq!(read_file_header(&other), Err(Error::Corrupt));
    // Another version is a file this reader cannot read, not a damaged one:
    // version 1 kept every cell of an anchor as an entry of its map,
    // version 2 stored a patch and a journal for each beat, and version 3
    // stored each change whole, one after another.
    for version in [1, 2, 3, 4, 6] {
        let mut other = io.clone();
        other.bytes[8] = version;
        assert_eq!(read_file_header(&other), Err(Error::Unsupported));
    }
    let mut again = io.clone();
    assert_eq!(write_file_header(&mut again, &ID), Err(Error::InvalidArg));
}

#[test]
fn a_record_is_checked_where_it_lies() {
    let (mut io, mut records) = fresh();
    let a = records.append(&mut io, KIND_PAGE, b"first").unwrap();
    let b = records.append(&mut io, KIND_RUN, b"").unwrap();
    let end = io.size().unwrap();
    let (ha, pa) = read_record(&io, a, end).unwrap();
    let (hb, pb) = read_record(&io, b, end).unwrap();
    assert_eq!((ha.kind, ha.sequence, pa.as_slice()), (KIND_PAGE, 1, &b"first"[..]));
    assert_eq!((hb.kind, hb.sequence, pb.len()), (KIND_RUN, 2, 0));
    // Damage to the header or to the payload is found at that record.
    for at in [a + 5, a + 20, a + 33] {
        let mut hurt = io.clone();
        hurt.bytes[at as usize] ^= 0x40;
        assert_eq!(read_record(&hurt, a, end), Err(Error::Corrupt), "byte {at}");
        assert!(read_record(&hurt, b, end).is_ok(), "the next record is untouched");
    }
    // A record is only read inside the bytes its reader may trust.
    assert_eq!(read_record(&io, a, a + 34), Err(Error::Corrupt));
    assert_eq!(read_record(&io, 8, end), Err(Error::Corrupt));
    assert_eq!(read_record(&io, end, end), Err(Error::Corrupt));
}

#[test]
fn opening_finds_the_last_commit() {
    let (mut io, mut records) = fresh();
    assert_eq!(recover(&io).unwrap(), None, "a header and nothing else is an empty session");
    records.append(&mut io, KIND_PAGE, b"data").unwrap();
    let (first, first_end) = write_commit(&mut io, &mut records, &commit_with(0, 10)).unwrap();
    let found = recover(&io).unwrap().unwrap();
    assert_eq!((found.commit_offset, found.committed_end, found.next_sequence), (first, first_end, 3));
    assert_eq!(found.commit.committed_through_ns, 10);
    assert_eq!(first_end, io.size().unwrap());
    assert_eq!(first + COMMIT_RECORD_LEN + LOCATOR_LEN, first_end);

    records.append(&mut io, KIND_PAGE, b"more").unwrap();
    let (second, second_end) = write_commit(&mut io, &mut records, &commit_with(first, 20)).unwrap();
    let found = recover(&io).unwrap().unwrap();
    assert_eq!((found.commit_offset, found.committed_end), (second, second_end));
    assert_eq!(found.commit.previous_commit_offset, first);
}

#[test]
fn what_was_never_committed_is_ignored() {
    let (mut io, mut records) = fresh();
    let (first, first_end) = write_commit(&mut io, &mut records, &commit_with(0, 10)).unwrap();
    // Records after the commit with no commit of their own.
    records.append(&mut io, KIND_PAGE, &[7u8; 300]).unwrap();
    assert_eq!(recover(&io).unwrap().unwrap().committed_end, first_end);
    // A second commit torn anywhere: in its record, or in its locator.
    let (_, second_end) = write_commit(&mut io, &mut records, &commit_with(first, 20)).unwrap();
    for cut in [1, LOCATOR_LEN / 2, LOCATOR_LEN, LOCATOR_LEN + 40] {
        let mut torn = io.clone();
        torn.truncate(second_end - cut).unwrap();
        let found = recover(&torn).unwrap().unwrap();
        assert_eq!((found.commit_offset, found.commit.committed_through_ns), (first, 10), "cut {cut}");
    }
    // A long tail: the search goes back window by window, and finds a
    // locator even when a window edge falls inside its magic.
    for tail in [65_508usize, 200_000] {
        let mut long = io.clone();
        long.truncate(first_end).unwrap();
        long.append(&vec![0xAB; tail]).unwrap();
        assert_eq!(recover(&long).unwrap().unwrap().commit_offset, first, "tail {tail}");
    }
    assert_eq!(recover(&MemStorage { bytes: vec![0; 10] }), Err(Error::Corrupt));
}

#[test]
fn a_forged_locator_is_not_followed() {
    let (mut io, mut records) = fresh();
    let (first, first_end) = write_commit(&mut io, &mut records, &commit_with(0, 10)).unwrap();
    let forge = |commit_offset: u64, committed_end: u64, good_crc: bool| {
        let mut l = [0u8; 32];
        l[0..8].copy_from_slice(LOCATOR_MAGIC);
        l[8..16].copy_from_slice(&commit_offset.to_le_bytes());
        l[16..24].copy_from_slice(&committed_end.to_le_bytes());
        let crc = if good_crc { crc32c(&l) } else { 1 };
        l[24..28].copy_from_slice(&crc.to_le_bytes());
        l
    };
    let at = first_end + 100; // where the forgery will sit, after some filler
    let forgeries = [
        forge(first, at + 32, false),         // the checksum is wrong
        forge(first, first_end, true),        // it says it ends somewhere else
        forge(first, at + 32, true),          // the commit is not just before it
        forge(at - 88, at + 32, true),        // what is just before it is no commit
    ];
    for (i, forged) in forgeries.iter().enumerate() {
        let mut bad = io.clone();
        bad.append(&[0x11; 100]).unwrap();
        bad.append(forged).unwrap();
        let found = recover(&bad).unwrap().unwrap();
        assert_eq!((found.commit_offset, found.committed_end), (first, first_end), "forgery {i}");
    }
    // A commit whose roots point at or past itself is not a commit to trust.
    let (mut io, mut records) = fresh();
    let forward = Commit { catalog_root: 1 << 40, ..Commit::default() };
    write_commit(&mut io, &mut records, &forward).unwrap();
    assert_eq!(recover(&io).unwrap(), None);
}
