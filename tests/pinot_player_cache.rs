use th::pinot::archive::PinotArchive;
use th::pinot::block::{flags, BeatRecord, KeyframeHeader, PinotBlock};
use th::pinot::compose::compose_viewport;
use th::pinot::glyphs::{GlyphSnapshot, GlyphTable};
use th::pinot::layers::{spatial_flags, Screen, SpatialState};
use th::pinot::logical::LogicalArena;
use th::pinot::player::PinotPlayer;
use th::pinot::rle::encode_spatial_keyframe;
use th::pinot::Codec;

#[test]
fn dense_checkpoint_revalidates_bytes_and_shape_on_every_hit() {
    let mut screen = Screen::new(8, 64);
    for (i, b) in screen.data.iter_mut().enumerate() {
        b[0] = (i % 200 + 1) as u32;
    }
    let mut block = PinotBlock::new(0, 64, 8, 0);
    block.push(BeatRecord {
        flags: flags::KEYFRAME,
        keyframe: Some(KeyframeHeader {
            term_cols: 64,
            term_rows: 8,
            spatial_h: 8,
            spatial_snapshot: encode_spatial_keyframe(&screen),
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut archive = PinotArchive::new(8, 64, Codec::Stored);
    archive.blocks.push(block);
    let mut player = PinotPlayer::from_archive(archive);
    for first in [1, 1, 9, 1] {
        // Change only the first literal, preserving length and midpoint.
        screen.data[0][0] = first;
        let kf = player.archive.blocks[0].records[0]
            .keyframe
            .as_mut()
            .unwrap();
        kf.spatial_snapshot = encode_spatial_keyframe(&screen);
        player.seek_beat(0).unwrap();
        assert_eq!(player.spatial_grid(), &screen);
        assert_eq!(player.last_seek_ops, 1);
    }
    player.archive.blocks[0].records[0]
        .keyframe
        .as_mut()
        .unwrap()
        .term_cols = 32;
    assert!(player.seek_beat(0).is_err());
    player.archive.blocks[0].records[0]
        .keyframe
        .as_mut()
        .unwrap()
        .term_cols = 64;
    player.seek_beat(0).unwrap();
    assert_eq!(player.spatial_grid(), &screen);
}

#[test]
fn lazy_glyph_lookup_tracks_append_replace_and_restore() {
    let snap = GlyphSnapshot {
        epoch: 1,
        entries: vec!["甲".into(), "乙".into()],
    };
    let mut glyphs = GlyphTable::new();
    glyphs.restore_snapshot(&snap);
    glyphs.apply_additions(98, &["丙".into()]);
    assert_eq!(glyphs.resolve(98), "丙");
    assert_eq!(glyphs.intern("丙"), 98);
    glyphs.restore_snapshot(&snap);
    glyphs.apply_additions(96, &["丁".into()]);
    assert_eq!(glyphs.intern("丁"), 96);
    assert_eq!(glyphs.intern("乙"), 97);
    assert_eq!(glyphs.intern("甲"), 98);
    glyphs.restore_snapshot(&snap);
    assert_eq!(glyphs.intern("甲"), 96);
    assert_eq!(glyphs.freq(96), 0, "no completed sample window");
}

#[test]
fn spatial_crops_preserve_lazy_planes_and_ignore_wrap_flags() {
    let mut spatial = SpatialState::new(3, 6);
    spatial.resize_spatial(6, 3, 3, spatial_flags::ALT_SCREEN);
    spatial.grid.wraps[0] = true;
    spatial.grid.set_cell(0, 0, [1, 0x123456, 0, 0, 0, 0]);
    spatial.grid.set_cell(1, 2, [2, 3, 0, 0, 0, 0]);
    spatial.grid.set_cell(2, 5, [4, 0, 0, 0, 0, 42]);
    for (w, pan) in [(6, 0), (3, 1), (6, 7), (8, 0)] {
        let got = compose_viewport(
            &LogicalArena::default(),
            0,
            0,
            &spatial,
            &mut GlyphTable::new(),
            w,
            3,
            0,
            pan,
        );
        let mut expected = Screen::new(3, w);
        for r in 0..3 {
            for c in 0..w.min(6u16.saturating_sub(pan)) {
                expected.set_cell(r, c, spatial.grid.get_cell(r, c + pan));
            }
        }
        assert_eq!(got.screen, expected);
    }
}
