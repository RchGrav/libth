//! A chunk that starts with a full keyframe has its own code page: the
//! characters on screen are numbered again (`renumber` in recorder.rs). A
//! write that opens such a chunk must be numbered by the new page, not by
//! the page of the chunk before it.

use th::rec::chunk::Chunk;
use th::rec::frame::Frame;
use th::rec::recorder::{CellIn, Recorder};
use th::BEAT_NS;

const MS: u64 = 1_000_000;
const ORIGIN: u64 = 1_000;
/// Beats in a chunk: four minutes.
const CHUNK: u64 = 3840;

/// One cell for each character. ASCII has the same number in every code
/// page, so these tests use characters a page numbers.
fn text(s: &'static str) -> Vec<CellIn<'static>> {
    s.char_indices().map(|(i, c)| CellIn { text: &s.as_bytes()[i..i + c.len_utf8()], ..CellIn::default() }).collect()
}

fn row(f: &Frame, c: &Chunk, row: u16) -> String {
    (0..f.cols).map(|col| c.glyphs().text(f.screens[0].cell(f.index(row, col))[0]).and_then(|t| std::str::from_utf8(t).ok()).unwrap_or(" ").to_string()).collect()
}

/// The first chunk numbers "αβγδεζηθ" and then covers them with "ω", so the
/// screen as the second chunk opens holds "ω" only, and differs from the
/// first chunk's full keyframe in every cell. The second chunk opens with
/// a write of `first`, a character the first chunk's page numbered.
fn record(first: &'static str) -> Vec<Vec<u8>> {
    let mut rec = Recorder::new(2, 8, ORIGIN);
    let at = |beat: u64| ORIGIN + beat * BEAT_NS + MS;
    rec.write(at(1), 0, 0, &text("αβγδεζηθ")).unwrap();
    rec.write(at(2), 0, 0, &text("ωωωωωωωω")).unwrap();
    rec.write(at(2), 1, 0, &text("ωωωωωωωω")).unwrap();
    rec.write(at(CHUNK + 3), 0, 0, &text(first)).unwrap();
    rec.write(at(CHUNK + 4), 1, 7, &text("ψ")).unwrap();
    rec.finish().unwrap();
    rec.take_chunks()
}

fn second_chunk_rows(chunks: &[Vec<u8>]) -> (String, String) {
    assert_eq!(chunks.len(), 2, "one chunk for each four minutes with changes");
    let (c, _) = Chunk::parse(&chunks[1]).unwrap();
    assert!(c.base().is_none(), "the second chunk starts with a full keyframe, so with its own code page");
    let f = c.seek(10, None, None).expect("the second chunk reads");
    (row(&f, &c, 0), row(&f, &c, 1))
}

#[test]
fn a_write_that_opens_a_chunk_is_numbered_by_the_new_code_page() {
    // "α" had the first number of the old page, which the new page gives "ω".
    assert_eq!(second_chunk_rows(&record("α")), ("αωωωωωωω".to_string(), "ωωωωωωωψ".to_string()));
}

#[test]
fn a_number_past_the_new_code_page_is_not_written() {
    // "θ" had the eighth number of the old page; the new page has one.
    assert_eq!(second_chunk_rows(&record("θ")), ("θωωωωωωω".to_string(), "ωωωωωωωψ".to_string()));
}
