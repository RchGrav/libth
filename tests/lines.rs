//! Conformance item 5 of SPEC.md §19.1: logical lines, their piece-trees,
//! and reflow. Two open lines at once, ten thousand revisions of one line
//! found by time from the index, a line over a mebibyte, and a viewport
//! laid out at two widths from the same lines.

use th::gop::TRANSPORT_PTY;
use th::io::MemStorage;
use th::reader::Reader;
use th::style::Style;
use th::text::{Glyph, GlyphRef, NO_CURSOR};
use th::writer::{Writer, WriterConfig};

const MS: u64 = 1_000_000;

fn glyphs(text: &str) -> Vec<GlyphRef<'static>> {
    let owned: Vec<Glyph> = text.chars().map(|c| Glyph { text: c.to_string().into_bytes(), width: if c == '世' { 2 } else { 1 }, style: Style::default() }).collect();
    // The test's glyphs live as long as the test: leaked, so they can be lent.
    Box::leak(owned.into_boxed_slice()).iter().map(Glyph::as_ref).collect()
}

fn text_of(r: &mut Reader<MemStorage>, line: u64, at: Option<u64>) -> String {
    let v = r.line_version(line, at).unwrap();
    let all = r.line_glyphs(&v, 0, usize::MAX).unwrap();
    all.iter().map(|g| String::from_utf8(g.text.clone()).unwrap()).collect()
}

fn row_text(state: &th::state::State, row: u32) -> String {
    let (cols, _) = state.dims();
    (0..cols).map(|c| state.cell(0, row, c).unwrap()).filter(|c| c.role != 2).map(|c| if c.text.is_empty() { " ".to_string() } else { String::from_utf8(c.text).unwrap() }).collect::<String>().trim_end().to_string()
}

#[test]
fn lines_revisions_and_reflow() {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(0, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(0).unwrap();
    let theme = w.register_theme(&[7u8; 777]).unwrap();
    assert_eq!(w.register_theme(&[7u8; 777]).unwrap(), theme, "a theme is registered once");

    // Two partial lines open at once, stdout and stderr, written in turns.
    let out = w.begin_line(MS, 1).unwrap();
    let err = w.begin_line(MS, 2).unwrap();
    w.edit_line(2 * MS, out, 0, 0, &glyphs("hello "), theme, NO_CURSOR).unwrap();
    w.edit_line(3 * MS, err, 0, 0, &glyphs("warn"), theme, NO_CURSOR).unwrap();
    w.edit_line(4 * MS, out, 6, 0, &glyphs("world"), theme, NO_CURSOR).unwrap();
    w.end_line(5 * MS, out, 1).unwrap();
    w.end_line(5 * MS, err, 1).unwrap();

    // A progress line rewritten after \r ten thousand times.
    let bar = w.begin_line(10 * MS, 3).unwrap();
    for i in 0..10_000u64 {
        let text = format!("{:>5}/10000", i + 1);
        let removed = if i == 0 { 0 } else { 11 };
        w.edit_line(11 * MS + i * MS, bar, 0, removed, &glyphs(&text), theme, NO_CURSOR).unwrap();
        if i % 2_500 == 0 {
            w.commit().unwrap();
        }
    }
    w.end_line(20_011 * MS, bar, 1).unwrap();

    // One line over a mebibyte: 3-byte glyphs, typed in pieces.
    let big = w.begin_line(30_000 * MS, 3).unwrap();
    let piece = glyphs(&"⠿".repeat(4096));
    for i in 0..90u64 {
        w.edit_line(30_001 * MS + i * MS, big, i * 4096, 0, &piece, theme, NO_CURSOR).unwrap();
    }
    // An edit in the middle shares everything else of the tree.
    w.edit_line(30_200 * MS, big, 100_000, 3, &glyphs("abc"), theme, NO_CURSOR).unwrap();
    w.end_line(30_201 * MS, big, 1).unwrap();
    let wide = w.begin_line(30_300 * MS, 3).unwrap();
    w.edit_line(30_301 * MS, wide, 0, 0, &glyphs("ab世cdefgh"), theme, 3).unwrap();
    w.commit().unwrap();

    let mut r = Reader::open(w.storage().clone()).unwrap();
    assert_eq!(r.line_range().unwrap(), Some((out, wide)));
    assert_eq!(text_of(&mut r, out, None), "hello world");
    assert_eq!(text_of(&mut r, err, None), "warn");
    assert_eq!(text_of(&mut r, out, Some(3 * MS)), "hello ", "the line as it was then");
    let v = r.line_version(err, None).unwrap();
    assert_eq!((v.source, v.ending), (2, 1));

    // Any revision is found by its time, from the index alone.
    assert_eq!(text_of(&mut r, bar, Some(11 * MS + 4_321 * MS)), " 4322/10000");
    assert_eq!(text_of(&mut r, bar, None), "10000/10000");
    assert!(r.line_version(bar, Some(5 * MS)).is_err(), "not begun yet");

    let v = r.line_version(big, None).unwrap();
    let metas = r.line_metas(&v).unwrap();
    assert_eq!(metas.len(), 90 * 4096);
    assert!(metas.iter().map(|g| g.len as u64).sum::<u64>() > 1 << 20);
    let mid = r.line_glyphs(&v, 99_999, 5).unwrap();
    assert_eq!(mid.iter().map(|g| String::from_utf8(g.text.clone()).unwrap()).collect::<String>(), "⠿abc⠿");

    // Reflow: the same lines at 8 and at 4 columns, the newest at the bottom.
    let at8 = r.layout_viewport(0, 0, 8, 3, None).unwrap();
    assert_eq!(row_text(&at8, 1), "ab世cdef");
    assert_eq!(row_text(&at8, 2), "gh");
    let meta = at8.row_meta(0, 2).unwrap();
    assert_eq!((meta.logical_line_id, meta.start_glyph), (wide, 7));
    let at4 = r.layout_viewport(wide, 0, 4, 3, None).unwrap();
    assert_eq!([row_text(&at4, 0), row_text(&at4, 1), row_text(&at4, 2)], ["ab世", "cdef", "gh"]);
    assert_eq!(at4.cursor(0).unwrap().row, 1, "the cursor stays on its glyph");
}

/// Two edits of a line at one moment are one version, the second, unless
/// the host keeps the first: a spinner's steps that arrive in one read are
/// each a version then, in order (amendment A18).
#[test]
fn a_kept_version_stays_its_own_at_the_same_moment() {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(0, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(0).unwrap();
    let theme = w.register_theme(&[7u8; 777]).unwrap();
    let folded = w.begin_line(MS, 1).unwrap();
    w.edit_line(2 * MS, folded, 0, 0, &glyphs("a"), theme, NO_CURSOR).unwrap();
    w.edit_line(2 * MS, folded, 0, 1, &glyphs("b"), theme, NO_CURSOR).unwrap();
    let kept = w.begin_line(3 * MS, 1).unwrap();
    for (i, step) in ["⠋", "⠙", "⠹"].iter().enumerate() {
        if i > 0 {
            w.keep_line(kept).unwrap();
        }
        w.edit_line(4 * MS, kept, 0, u64::from(i > 0), &glyphs(step), theme, NO_CURSOR).unwrap();
    }
    w.commit().unwrap();
    let mut r = Reader::open(w.storage().clone()).unwrap();
    let texts = |r: &mut Reader<MemStorage>, line: u64| -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(v) = r.line_version_number(line, out.len() as u64) {
            out.push(r.line_glyphs(&v, 0, usize::MAX).unwrap().iter().map(|g| String::from_utf8(g.text.clone()).unwrap()).collect());
        }
        out
    };
    assert_eq!(texts(&mut r, folded), ["", "b"], "the begun line, then one version for both edits");
    assert_eq!(texts(&mut r, kept), ["", "⠋", "⠙", "⠹"], "each kept step is a version");
    assert_eq!(text_of(&mut r, kept, Some(4 * MS)), "⠹", "as of the moment, the last");
}
