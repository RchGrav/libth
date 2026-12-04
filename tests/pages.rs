//! SPEC.md §11, §12.3 and §16.5: pages, components, and their compression.

use th::component::{
    component_payload, page_payload, write_component, ComponentReader, BEAT_GROUP, CODEC_STORED, CODEC_ZSTD,
    GROUP_PAGE_SIZE, PAGE_SIZE, SIDECAR_SLAB, STATE_ANCHOR, TEXT_BYTES,
};
use th::io::{MemStorage, Storage};
use th::record::{read_record, write_file_header, RecordWriter, KIND_COMPONENT, KIND_PAGE};
use th::Error;

fn fresh() -> (MemStorage, RecordWriter) {
    let mut io = MemStorage::default();
    write_file_header(&mut io, &[7; 16]).unwrap();
    (io, RecordWriter::new(1))
}

/// Bytes with no pattern for a compressor to find.
fn noise(n: usize, mut seed: u64) -> Vec<u8> {
    (0..n)
        .map(|_| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as u8
        })
        .collect()
}

fn read(io: &MemStorage, at: u64, kind: u16) -> Result<Vec<u8>, Error> {
    ComponentReader::default().read(io, at, io.size().unwrap(), kind).map(|v| v.to_vec())
}

/// The codec of each page of the component at `at`.
fn codecs(io: &MemStorage, at: u64) -> Vec<u16> {
    let (_, payload) = read_record(io, at, io.size().unwrap()).unwrap();
    payload[32..]
        .chunks(8)
        .map(|o| {
            let (_, page) = read_record(io, u64::from_le_bytes(o.try_into().unwrap()), at).unwrap();
            u16::from_le_bytes([page[4], page[5]])
        })
        .collect()
}

#[test]
fn a_component_round_trips_page_by_page() {
    let (mut io, mut records) = fresh();
    let text: Vec<u8> = b"the quick brown fox ".iter().copied().cycle().take(200_000).collect();
    let at = write_component(&mut io, &mut records, TEXT_BYTES, &text, 3).unwrap();
    assert_eq!(read(&io, at, TEXT_BYTES).unwrap(), text);
    assert_eq!(codecs(&io, at), [CODEC_ZSTD; 4], "200,000 bytes are four pages");
    assert!(io.bytes.len() < 4000, "repeated text compresses: {} bytes", io.bytes.len());
    // What does not compress is stored as it is (§11.1).
    let random = noise(70_000, 1);
    let at = write_component(&mut io, &mut records, TEXT_BYTES, &random, 3).unwrap();
    assert_eq!(read(&io, at, TEXT_BYTES).unwrap(), random);
    assert_eq!(codecs(&io, at), [CODEC_STORED; 2]);
    // A journal group's pages are 4 MiB, so seconds of journals compress
    // as one frame (§11.1).
    let journals: Vec<u8> = (0..5u32 << 20).map(|i| (i % 251) as u8 ^ (i >> 16) as u8).collect();
    let at = write_component(&mut io, &mut records, BEAT_GROUP, &journals, 3).unwrap();
    assert_eq!(read(&io, at, BEAT_GROUP).unwrap(), journals);
    assert_eq!(codecs(&io, at), [CODEC_ZSTD; 2], "5 MiB is a 4 MiB page and the rest");
    // An empty payload is a component with no pages.
    let at = write_component(&mut io, &mut records, TEXT_BYTES, b"", 3).unwrap();
    assert_eq!(read(&io, at, TEXT_BYTES).unwrap(), b"");
    // It is read as the kind its reader expects, or not at all.
    assert_eq!(read(&io, at, STATE_ANCHOR), Err(Error::Corrupt));
}

/// Every page is compressed on its own (§11.2): a component that names a
/// capture to be read with, or has a flag, is refused, whatever its kind.
#[test]
fn a_component_names_no_capture() {
    let (mut io, mut records) = fresh();
    let anchor = write_component(&mut io, &mut records, STATE_ANCHOR, &noise(1000, 2), 3).unwrap();
    let patch = noise(500, 3);
    let at = write_component(&mut io, &mut records, BEAT_GROUP, &patch, 3).unwrap();
    assert_eq!(read(&io, at, BEAT_GROUP).unwrap(), patch);
    // The same pages under a record that names the capture, or has a flag.
    let (_, payload) = read_record(&io, at, io.size().unwrap()).unwrap();
    let pages: Vec<u64> = payload[32..].chunks(8).map(|o| u64::from_le_bytes(o.try_into().unwrap())).collect();
    for (flags, left, right) in [(0u16, anchor, anchor), (1, 0, 0)] {
        let mut body = component_payload(BEAT_GROUP, patch.len() as u64, left, right, &pages);
        body[2..4].copy_from_slice(&flags.to_le_bytes());
        let forged = records.append(&mut io, KIND_COMPONENT, &body).unwrap();
        assert_eq!(read(&io, forged, BEAT_GROUP), Err(Error::Corrupt));
    }
    // A slab is one page.
    assert_eq!(write_component(&mut io, &mut records, SIDECAR_SLAB, &noise(70_000, 4), 3), Err(Error::InvalidArg));
}

#[test]
fn damage_and_forgery_are_refused() {
    let (mut io, mut records) = fresh();
    let text: Vec<u8> = b"abcdefgh".iter().copied().cycle().take(100_000).collect();
    let at = write_component(&mut io, &mut records, TEXT_BYTES, &text, 3).unwrap();
    let (_, payload) = read_record(&io, at, io.size().unwrap()).unwrap();
    let first_page = u64::from_le_bytes(payload[32..40].try_into().unwrap());
    // One flipped byte in a page's data: its checksum finds it.
    let mut hurt = io.clone();
    hurt.bytes[first_page as usize + 60] ^= 1;
    assert_eq!(read(&hurt, at, TEXT_BYTES), Err(Error::Corrupt));

    // Appends one record made by hand; a macro, so `io` is free in between.
    macro_rules! put {
        ($kind:expr, $body:expr) => {
            records.append(&mut io, $kind, $body).unwrap()
        };
    }
    let page = b"hello page".to_vec();
    let good = put!(KIND_PAGE, &page_payload(0, CODEC_STORED, &page, &page));
    let forged = [
        component_payload(TEXT_BYTES, 99, 0, 0, &[good]),                // the length is not what the pages hold
        component_payload(TEXT_BYTES, page.len() as u64, 0, 0, &[1 << 40]), // a page offset pointing forward
        component_payload(TEXT_BYTES, page.len() as u64, good, 0, &[good]), // captures where none belong
        component_payload(SIDECAR_SLAB, 20, 0, 0, &[good, good]),          // a slab is one page
        component_payload(2, page.len() as u64, 0, 0, &[good]),            // kind 2, the retired patch
        component_payload(9, page.len() as u64, 0, 0, &[good]),            // no such kind
    ];
    for (i, body) in forged.iter().enumerate() {
        let kind = u16::from_le_bytes([body[0], body[1]]);
        let at = put!(KIND_COMPONENT, body);
        assert_eq!(read(&io, at, kind), Err(Error::Corrupt), "forgery {i}");
    }
    // A page out of order, a stored page of the wrong size, and a frame with
    // bytes after it (§16.5).
    let second = put!(KIND_PAGE, &page_payload(1, CODEC_STORED, &page, &page));
    let short = put!(KIND_PAGE, &page_payload(0, CODEC_STORED, &page, &page[..4]));
    let mut frame = Vec::with_capacity(256);
    zstd_safe::compress(&mut frame, &[b'a'; 100], 3).unwrap();
    frame.push(0);
    let trailing = put!(KIND_PAGE, &page_payload(0, CODEC_ZSTD, &[b'a'; 100], &frame));
    for (i, (page_at, len)) in [(second, 10u64), (short, 10), (trailing, 100)].into_iter().enumerate() {
        let at = put!(KIND_COMPONENT, &component_payload(TEXT_BYTES, len, 0, 0, &[page_at]));
        assert_eq!(read(&io, at, TEXT_BYTES), Err(Error::Corrupt), "page {i}");
    }
    let whole = put!(KIND_COMPONENT, &component_payload(TEXT_BYTES, page.len() as u64, 0, 0, &[good]));
    assert_eq!(read(&io, whole, TEXT_BYTES).unwrap(), page);
    // A page past its kind's size: 64 KiB for text, 4 MiB for a journal group.
    let big = vec![b'b'; PAGE_SIZE + 1];
    let big_at = put!(KIND_PAGE, &page_payload(0, CODEC_STORED, &big, &big));
    let text = put!(KIND_COMPONENT, &component_payload(TEXT_BYTES, big.len() as u64, 0, 0, &[big_at]));
    assert_eq!(read(&io, text, TEXT_BYTES), Err(Error::Corrupt));
    let group = put!(KIND_COMPONENT, &component_payload(BEAT_GROUP, big.len() as u64, 0, 0, &[big_at]));
    assert_eq!(read(&io, group, BEAT_GROUP).unwrap(), big);
    let huge = vec![b'c'; GROUP_PAGE_SIZE + 1];
    let huge_at = put!(KIND_PAGE, &page_payload(0, CODEC_STORED, &huge, &huge));
    let group = put!(KIND_COMPONENT, &component_payload(BEAT_GROUP, huge.len() as u64, 0, 0, &[huge_at]));
    assert_eq!(read(&io, group, BEAT_GROUP), Err(Error::Corrupt));
}
