use th::cell::{Cell, RowMeta, ROW_SPATIAL};
use th::state::State;
use th::style::Style;
use th::Error;

#[test]
fn only_an_empty_spatial_placeholder_can_omit_the_grid() {
    let mut s = State::new(80, 16).unwrap();
    let row = RowMeta { ending: ROW_SPATIAL, ..RowMeta::default() };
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
    changed.set_cell(1, 15, 79, &Cell::glyph("x", 1, Style::default())).unwrap();
    s.set_palette(65, [1,2,3]);
    for state in [changed, s] {
        let data = state.encode_anchor();
        assert!(data.len() > 12);
        assert_eq!(State::decode_anchor(&data).unwrap(), state);
    }
}
