//! C host cell validation and viewport bounds.
use th::{
    cell::{Cell, RowMeta},
    state::State,
    style::{Color, Style, FLAG_BOLD},
    Error,
};
fn glyph(text: &str) -> Cell {
    Cell::glyph(text, 1, Style::default())
}
const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"; // one glyph, 18 bytes

#[test]
fn the_grid_uses_one_byte_per_cell_for_common_glyphs() {
    let style = Style {
        flags: FLAG_BOLD,
        fg: Color::rgb(1, 2, 3),
        bg: Color::indexed(4),
        ..Style::default()
    };
    let common = [
        Cell::empty(),
        glyph("a"),
        glyph("\u{2500}"),                  // box drawing
        glyph("\u{280B}"),                  // a Braille spinner frame, 3 bytes
        Cell::glyph("\u{6F22}", 2, style),  // a wide ideograph
        Cell::continuation(style),          // and its second half
        Cell::glyph("\u{1F600}", 2, style), // one emoji, 4 bytes
    ];
    let mut s = State::new(80, 24).unwrap();
    for (x, cell) in common
        .iter()
        .chain([&Cell::glyph(FAMILY, 2, style)])
        .enumerate()
    {
        s.set_cell(0, 0, x as u32, cell).unwrap();
        assert_eq!(s.cell_ref(0, 0, x as u32).unwrap(), cell);
    }
    assert_eq!(s.allocated_cell_bytes(), 80 * 24);
}

#[test]
fn invalid_cells_cannot_change_the_grid() {
    let mut s = State::new(1, 1).unwrap();
    for cell in [
        Cell {
            role: 3,
            ..glyph("a")
        },
        Cell {
            width: 2,
            ..Cell::empty()
        },
        Cell {
            text: vec![b'x'; 4097],
            ..glyph("a")
        },
        Cell {
            text: vec![255],
            ..glyph("a")
        },
    ] {
        assert_eq!(s.set_cell(0, 0, 0, &cell), Err(Error::InvalidArg));
        assert_eq!(s.cell(0, 0, 0).unwrap(), Cell::empty());
    }
}

#[test]
fn a_state_has_bounded_size() {
    for (cols, rows) in [(0, 1), (1, 0), (32_769, 1), (8192, 4096)] {
        assert_eq!(
            State::new(cols, rows).err(),
            Some(Error::InvalidArg),
            "{cols}x{rows}"
        );
    }
    let s = State::new(80, 24).unwrap();
    assert_eq!(s.allocated_cell_bytes(), 0);
    assert_eq!(s.dims(), (80, 24));
    assert_eq!(s.row_meta(1, 23).unwrap(), RowMeta::default());
}
