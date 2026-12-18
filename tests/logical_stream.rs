use th::cell::{Cell, RowMeta, ROW_SPATIAL};
use th::state::State;
use th::style::Style;
use th::Error;

#[test]
fn only_an_empty_spatial_placeholder_can_omit_the_grid() {
    let mut s = State::new(80, 16).unwrap();
    let row = RowMeta {
        ending: ROW_SPATIAL,
        ..RowMeta::default()
    };
    for buffer in 0..2 {
        for y in 0..16 {
            s.set_row_meta(buffer, y, &row).unwrap();
        }
    }
    let bytes = s.encode_anchor();
    assert_eq!(bytes.len(), 12);
    assert_eq!(State::decode_anchor(&bytes).unwrap(), s);
    let mut oversized = bytes.clone();
    oversized[4..8].copy_from_slice(&8192u32.to_le_bytes());
    assert_eq!(State::decode_anchor(&oversized), Err(Error::Corrupt));
    let mut changed = s.clone();
    changed
        .set_cell(1, 15, 79, &Cell::glyph("x", 1, Style::default()))
        .unwrap();
    s.set_palette(65, [1, 2, 3]);
    for state in [changed, s] {
        let data = state.encode_anchor();
        assert!(data.len() > 12);
        assert_eq!(State::decode_anchor(&data).unwrap(), state);
    }
}

use th::gop::TRANSPORT_PTY;
use th::io::MemStorage;
use th::played::Cut;
use th::reader::Reader;
use th::text::{GlyphRef, NO_CURSOR};
use th::writer::{Writer, WriterConfig};

#[test]
fn same_time_edits_seek_in_both_directions_across_blocks_and_commits() {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(0, TRANSPORT_PTY, b"xterm").unwrap();
    w.begin_logical_span(0).unwrap();
    let theme = w.register_theme(&[0; 777]).unwrap();
    let link = w
        .register_hyperlink(b"link", b"https://example.com")
        .unwrap();
    let line = w.begin_line(1, 3).unwrap();
    let sequence = ["a", "界", "e\u{301}", "z", "🟣", "b"];
    let style = |i: usize| Style {
        flags: (i % 2) as u32,
        hyperlink_id: if i.is_multiple_of(3) { link } else { 0 },
        ..Default::default()
    };
    for i in 0..4513 {
        let text = sequence[i % sequence.len()].as_bytes();
        let glyph = GlyphRef {
            text,
            width: if i % 3 == 1 { 2 } else { 1 },
            style: style(i),
        };
        w.edit_line(1, line, 0, u64::from(i != 0), &[glyph], theme, 1)
            .unwrap();
        w.keep_line(line).unwrap();
        if i == 2200 {
            w.commit().unwrap();
        }
    }
    w.end_line(2, line, 1).unwrap();
    w.end_span(3).unwrap();
    w.end_run(4, 1, 0).unwrap();
    let mut w = Writer::open(w.into_storage(), WriterConfig::default()).unwrap();
    w.begin_run(5, TRANSPORT_PTY, b"xterm").unwrap();
    w.begin_logical_span(5).unwrap();
    assert_eq!(
        w.register_hyperlink(b"link", b"https://example.com")
            .unwrap(),
        link
    );
    let next = w.begin_line(6, 3).unwrap();
    assert_eq!(next, line + 1);
    let large = vec![b'x'; u16::MAX as usize];
    w.edit_line(
        6,
        next,
        0,
        0,
        &[GlyphRef {
            text: &large,
            width: 1,
            style: Style::default(),
        }],
        theme,
        NO_CURSOR,
    )
    .unwrap();
    w.commit().unwrap();
    let mut r = Reader::open(w.into_storage()).unwrap();
    let last = r.line_version(next, None).unwrap();
    assert_eq!(r.line_text(&last).unwrap(), large);
    for i in (0..4513).rev().chain(0..4513) {
        let v = r.line_version_number(line, i as u64).unwrap();
        if [0, 1, 2047, 2048, 2200, 2201, 4512].contains(&i) {
            assert_eq!(
                r.line_version_by(
                    line,
                    Cut {
                        time_ns: 1,
                        ordinal: v.ordinal
                    }
                )
                .unwrap(),
                v
            );
        }
        let glyph = r.line_glyphs(&v, 0, 1).unwrap().pop().unwrap();
        assert_eq!(glyph.text, sequence[i % sequence.len()].as_bytes());
        assert_eq!(glyph.style, style(i));
        assert_eq!(glyph.width, if i % 3 == 1 { 2 } else { 1 });
    }
}
