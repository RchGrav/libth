//! Invariants from the unified protocol. The expected state comes from the
//! input, never from a second call to seek or another playback direction.
use th::pinot::{
    archive::PinotArchive, layers::CursorState, player::PinotPlayer, recorder::PinotRecorder,
    vt::PinotVt, Codec,
};

fn sparse() -> PinotArchive {
    let mut r = PinotRecorder::new(50, 200, Codec::Stored);
    let mut vt = PinotVt::new(50, 200);
    vt.feed(&mut r, b"\x1b[?1049h");
    for row in 0..49 {
        for x in 0..100 {
            let c = (row + x) * 137;
            vt.feed(
                &mut r,
                format!("\x1b[48;2;{};{};{}m📱", c % 256, c / 256, 255 - c % 256).as_bytes(),
            );
        }
    }
    vt.feed(&mut r, b"\x1b[0m\x1b[50;1H");
    r.commit_beat(0).unwrap();
    for (i, c) in b"AaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRrSsTtUuVvWwXxYyZz"
        .iter()
        .enumerate()
    {
        vt.feed(&mut r, &[*c]);
        r.commit_beat((i as u64 + 1) * 960).unwrap();
    }
    PinotArchive::decode(&r.finish().encode().unwrap()).unwrap()
}

#[test]
fn one_frame_per_change_with_direct_recovery_across_four_minute_boundaries() {
    let a = sparse();
    let records = a.blocks.iter().flat_map(|b| &b.records);
    assert_eq!(records.clone().count(), 53);
    assert_eq!(records.clone().filter(|r| r.is_keyframe()).count(), 1);
    assert!(records.skip(1).all(|r| r.differential.is_some()));
    let mut p = PinotPlayer::from_archive(a);
    for i in (0..=52u64).rev() {
        p.seek_beat(i * 960 + 12).unwrap();
        // Orthogonal 0xF2 Down(49) trims 1 B from direct diff on row 49, shifting the last anchor from beat 43 to 51.
        assert!(p.last_seek_ops <= 12, "seek {i} used {} ops", p.last_seek_ops);
        assert!(
            matches!(p.spatial.cursor, CursorState::Spatial{row:49,col,..} if u64::from(col)==i)
        );
        for x in 0..52 {
            let glyph = p.glyphs.resolve(p.spatial.grid.get_cell(49, x)[0]);
            if u64::from(x) < i {
                let base = if x % 2 == 0 { b'A' } else { b'a' };
                assert_eq!(glyph.as_bytes(), &[base + x as u8 / 2]);
            } else {
                assert_eq!(glyph, "");
            }
        }
        assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(48, 198)[0]), "📱");
    }
}

#[test]
fn idle_and_repaint_are_byte_silent_even_across_dictionary_boundaries() {
    let mut r = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    vt.feed(&mut r, b"\x1b[?1049hHello");
    r.commit_beat(0).unwrap();
    let initial = r.finish().encode().unwrap();
    for b in 1..=57_600 {
        assert!(r.commit_beat(b).is_none());
    }
    assert_eq!(r.finish().encode().unwrap(), initial);
    for b in 57_601..=60_600 {
        vt.feed(&mut r, b"\x1b[2J\x1b[HHello");
        assert!(r.commit_beat(b).is_none(), "beat {b}");
    }
    assert_eq!(r.finish().encode().unwrap(), initial);
}

#[test]
fn adjacent_sparse_edits_do_not_require_replaying_intervening_beats() {
    let mut r = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    vt.feed(&mut r, b"\x1b[?1049h");
    for _ in 0..20 {
        vt.feed(
            &mut r,
            b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\r\n",
        );
    }
    r.commit_beat(0).unwrap();
    for i in 1..15 {
        vt.feed(&mut r, &[b'0' + i]);
        r.commit_beat(i as u64).unwrap();
    }
    let mut p = PinotPlayer::from_archive(r.finish());
    for i in [8, 2, 13, 6, 1] {
        p.seek_beat(i).unwrap();
        assert!(
            p.last_seek_ops <= 6,
            "beat {i} used {} ops",
            p.last_seek_ops
        );
        if i >= 6 {
            assert!(
                p.last_seek_ops < i as usize,
                "beat {i} replayed all {} ops",
                p.last_seek_ops
            );
        }
        assert_eq!(
            p.glyphs
                .resolve(p.spatial.grid.get_cell(20, i as u16 - 1)[0])
                .as_bytes(),
            &[b'0' + i as u8]
        );
    }
}

#[test]
fn cell_xor_literals_skip_repeat_and_frame_end_are_exact() {
    use th::pinot::{
        layers::Screen,
        rle::{apply_spatial_xor, encode_spatial_xor},
    };
    let a = Screen::new(1, 512);
    let mut b = a.clone();
    for x in 200..233 {
        b.set_cell(0, x, [u32::from(b'A' - 31), 0, 0, 0, 0, 0]);
    }
    let bytes = encode_spatial_xor(&a, &b, None);
    assert_eq!(bytes, [0xf1, 200, 0, 65, 0xdf, 0xff]);
    let mut grid = a.clone();
    apply_spatial_xor(&mut grid, &bytes).unwrap();
    assert_eq!(grid.get_cell(0, 232), b.get_cell(0, 232));
    apply_spatial_xor(&mut grid, &bytes).unwrap();
    assert_eq!(grid.get_cell(0, 232), a.get_cell(0, 232));
    for n in 1..bytes.len() {
        assert!(apply_spatial_xor(&mut a.clone(), &bytes[..n]).is_err());
    }
}

#[test]
fn direct_cursor_cost_and_right_margin_roundtrip() {
    use th::pinot::block::BeatRecord;
    let mut sizes = vec![];
    for (rows, cols, n) in [
        (128, 512, 2),
        (129, 512, 3),
        (128, 513, 3),
        (2048, 8192, 3),
        (2049, 512, 4),
        (1, 8193, 4),
    ] {
        let mut r = PinotRecorder::new(rows, cols, Codec::Stored);
        r.resize_spatial(cols, rows, rows, 1, true);
        r.spatial_curr.cursor = CursorState::Spatial {
            row: rows - 1,
            col: cols - 1,
            flags: 3,
        };
        let rec = r.commit_beat(0).unwrap();
        let mut data = vec![];
        rec.encode(&mut data);
        let (decoded, used) = BeatRecord::decode(&data, 0).unwrap();
        assert_eq!(used, data.len());
        let mut p = PinotPlayer::from_archive(r.finish());
        p.apply_forward(&decoded).unwrap();
        assert_eq!(p.spatial.cursor, r.spatial_curr.cursor);
        sizes.push(data.len() - n);
    }
    assert!(sizes.iter().all(|x| *x == sizes[0]), "{sizes:?}");
}

#[test]
fn inline_keyframe_glyphs_and_newcomers_support_raw_seek_and_reverse_step() {
    let mut r = PinotRecorder::new(4, 40, Codec::Stored);
    let mut vt = PinotVt::new(4, 40);
    vt.feed(&mut r, "\x1b[?1049h┌──┐".as_bytes());
    let kf0 = r.commit_beat(0).unwrap();
    assert!(kf0.is_keyframe());
    assert!(kf0.glyphs.is_some());
    // Beat 1 introduces newcomer "⠋", Beat 2 introduces "⠙" (emitted as a Direct Diff
    // Anchor since diff < stream), Beat 3 introduces newcomer "⠹" on a LIVE_STEP,
    // and Beat 10 emits a later Direct Diff Anchor so raw seek to 10 skips earlier steps.
    let frames = ["⠋", "⠙", "⠹", "⠋", "⠙", "⠹", "⠋", "⠙", "⠹", "⠙"];
    for (idx, spin) in frames.iter().enumerate() {
        let b = (idx + 1) as u64;
        vt.feed(&mut r, format!("\x1b[2;1H{spin}").as_bytes());
        r.commit_beat(b).unwrap();
    }
    let arch = PinotArchive::decode(&r.finish().encode().unwrap()).unwrap();
    assert_eq!(arch.kf_newcomers.len(), 1);
    assert_eq!(
        arch.kf_newcomers[0],
        vec!["⠋".to_string(), "⠙".to_string(), "⠹".to_string()]
    );
    let mut p = PinotPlayer::from_archive(arch);
    // Raw seek directly to beat 10 resolves inline keyframe glyphs + newcomers in O(1).
    p.seek_beat(10).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(0, 0)[0]), "┌");
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(0, 1)[0]), "─");
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(1, 0)[0]), "⠙");
    // Reverse step across Beat 3 (which introduced newcomer "⠹" on a LIVE_STEP) without checkpoint fallback.
    p.seek_beat(3).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(1, 0)[0]), "⠹");
    p.step_to(th::pinot::Tick::from_beat(2)).unwrap();
    assert_eq!(p.last_seek_blocks, 0, "reverse step must not fall back to full seek");
    assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(1, 0)[0]), "⠙");
}

#[test]
fn unindexed_subbeats_smooth_evenly_across_beat() {
    use th::pinot::{block::BeatRecord, live_seek::seek_recorder_tick, Speed, Tick};
    let mut r = PinotRecorder::new(8, 32, Codec::Stored);
    let mut vt = PinotVt::new(8, 32);
    vt.feed(&mut r, b"\x1b[?1049hA");
    r.commit_beat(0).unwrap();
    for b in *b"BC" {
        vt.feed(&mut r, &[b'\r', b]);
        r.capture_subbeat().unwrap();
    }
    r.commit_beat(1).unwrap();
    let mut p =
        PinotPlayer::from_archive(PinotArchive::decode(&r.finish().encode().unwrap()).unwrap());
    p.speed = Speed::from_shift(-7).unwrap();
    // 2 transitions -> 3 evenly spaced pictures (A, B, C) across the beat (`sub * 3 / 16`).
    for (sub, want) in [(0, "A"), (5, "A"), (6, "B"), (10, "B"), (11, "C"), (15, "C")] {
        let t = Tick::new(1, sub);
        p.step_to(t).unwrap();
        assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(0, 0)[0]), want, "sub {sub}");
        assert_eq!(p.pos, t);
        if sub > 0 {
            let sf = seek_recorder_tick(&r, t).unwrap();
            let (frame, _) = BeatRecord::decode(&sf.frame_bytes, 0).unwrap();
            let mut live = PinotPlayer::from_archive(PinotArchive::new(8, 32, Codec::Stored));
            live.apply_forward(&frame).unwrap();
            assert_eq!(live.spatial.grid, p.spatial.grid);
        }
    }
}

#[test]
fn full_rgb_uses_three_bytes_per_channel_and_round_trips() {
    use th::pinot::{
        layers::Screen,
        rle::{apply_spatial_xor, encode_spatial_keyframe},
    };
    let mut grid = Screen::new(1, 1);
    grid.set_cell(0, 0, [34, 0x10000ff, 0xff0123, 0, 0xeeddcc, 0]);
    let payload = encode_spatial_keyframe(&grid);
    assert_eq!(payload.len(), 2 + 3 * 3 + 1 + 1);
    let mut dst = Screen::new(1, 1);
    apply_spatial_xor(&mut dst, &payload).unwrap();
    assert_eq!(dst.get_cell(0, 0), grid.get_cell(0, 0));
    apply_spatial_xor(&mut dst, &payload).unwrap();
    assert_eq!(dst.get_cell(0, 0), [0; 6]);
}

#[test]
fn every_write_inside_one_tick_has_a_reversible_ordinal() {
    use th::pinot::{clock::PlaybackClock, Speed, Tick};
    let mut r = PinotRecorder::new(6, 32, Codec::Stored);
    let mut vt = PinotVt::new(6, 32);
    vt.feed(&mut r, b"\x1b[?1049hA");
    r.commit_beat(0).unwrap();
    for b in b"BCDE" {
        vt.feed(&mut r, &[b'\r', *b]);
        r.capture_subbeat().unwrap();
    }
    r.commit_beat(1).unwrap();
    let mut p =
        PinotPlayer::from_archive(PinotArchive::decode(&r.finish().encode().unwrap()).unwrap());
    p.speed = Speed::from_shift(-7).unwrap();
    // 4 transitions -> 5 evenly spaced pictures (A,B,C,D,E) across BEAT_NS (62.5ms).
    // At 1/128x, each picture lasts 128 * (62.5ms / 5) = 1.6s.
    let mut clock = PlaybackClock::new(Tick::from_beat(1), 0);
    clock.set_rate(0, Some(p.speed), false);
    for (i, want) in ["A", "B", "C", "D", "E"].iter().enumerate() {
        p.step_at(&clock, i as u64 * 1_600_000_000).unwrap();
        assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(0, 0)[0]), *want);
    }
    clock.set_rate(6_400_000_000, Some(p.speed), true);
    for (i, want) in ["E", "D", "C", "B", "A"].iter().enumerate() {
        p.step_at(&clock, 6_400_000_000 + i as u64 * 1_600_000_000)
            .unwrap();
        assert_eq!(p.glyphs.resolve(p.spatial.grid.get_cell(0, 0)[0]), *want);
    }
}

#[test]
fn in_place_spinner_preserves_each_picture_and_graduates_once() {
    use th::pinot::Tick;
    let data = "steps ⠋\x08⠙\x08⠹\x08⠸\x08⠼\x08⠴\x08⠦\x08⠧\r\n";
    let mut previous = None;
    for stride in [data.len(), 1] {
        let mut r = PinotRecorder::new(8, 40, Codec::Stored);
        let mut v = PinotVt::new(8, 40);
        for bytes in data.as_bytes().chunks(stride) {
            v.feed(&mut r, bytes);
        }
        r.commit_beat(1).unwrap();
        let bytes = r.finish().encode().unwrap();
        if let Some(prior) = &previous {
            assert_eq!(&bytes, prior);
        }
        previous = Some(bytes.clone());
        let mut p = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
        let mut seen = vec![];
        for t in 0..16 {
            p.speed = th::pinot::Speed::from_shift(-7).unwrap();
            p.step_to(Tick::new(1, t)).unwrap();
            let view = p.compose_native();
            let s = p.glyphs.resolve(view.screen.get_cell(0, 6)[0]).to_owned();
            if seen.last() != Some(&s) {
                seen.push(s);
            }
        }
        assert_eq!(seen.concat(), "⠋⠙⠹⠸⠼⠴⠦⠧");
        p.seek_beat(1).unwrap();
        assert_eq!(p.spatial.h_spatial, 0);
        assert_eq!(p.get_line(0).unwrap().text, "steps ⠧");
    }
}

#[test]
fn cursor_style_is_beat_metadata_even_during_an_idle_screen() {
    let mut rec = PinotRecorder::new(22, 96, Codec::Stored);
    let mut vt = PinotVt::new(22, 96);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[5;7H\x1b[5 q\x1b[?25h");
    rec.commit_beat(0).unwrap();
    vt.feed(&mut rec, b"\x1b[4 q");
    rec.commit_beat(1).unwrap();
    vt.feed(&mut rec, b"\x1b[?25l");
    rec.commit_beat(2).unwrap();
    let mut player =
        PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    for (beat, flags) in [(2, 4), (0, 11), (1, 5)] {
        player.seek_beat(beat).unwrap();
        assert_eq!(
            player.spatial.cursor,
            CursorState::Spatial {
                row: 4,
                col: 6,
                flags
            }
        );
    }
}

#[test]
fn overstrikes_on_two_lines_keep_both_edit_sequences() {
    use th::pinot::{search_pinot::dump_view_text, Speed, Tick};
    let data = b"abc\rXYZ\x08Q\rT\rT\r\n|\r/\r-\r\\";
    let want = [
        "a", "ab", "abc", "Xbc", "XYc", "XYZ", "XYQ", "TYQ", "TYQ\n|", "TYQ\n/", "TYQ\n-",
        "TYQ\n\\",
    ];
    let mut encoded = None;
    for stride in [data.len(), 1] {
        let mut r = PinotRecorder::new(6, 32, Codec::Stored);
        let mut vt = PinotVt::new(6, 32);
        for bytes in data.chunks(stride) {
            vt.feed(&mut r, bytes);
        }
        r.commit_beat(0).unwrap();
        let bytes = r.finish().encode().unwrap();
        if let Some(prior) = encoded {
            assert_eq!(prior, bytes);
        }
        let mut p = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
        encoded = Some(bytes);
        p.speed = Speed::from_shift(-7).unwrap();
        for reverse in [false, true] {
            let mut seen = vec![];
            for i in 0..16 {
                p.step_to(Tick::new(0, if reverse { 15 - i } else { i }))
                    .unwrap();
                let v = p.compose_native();
                let text = dump_view_text(&v, &p.glyphs).trim_end().to_owned();
                if seen.last() != Some(&text) {
                    seen.push(text);
                }
            }
            if reverse {
                seen.reverse();
            }
            assert_eq!(seen, want);
        }
    }
}

#[test]
fn first_inline_writes_follow_the_terminal_order() {
    use th::pinot::{Speed, Tick};
    let bytes = b"\x1b[5;1Habc\x1b[1;1Hx\x1b[3;1H|\r/\r-\r\\";
    let mut last = None;
    for stride in [bytes.len(), 1] {
        let mut r = PinotRecorder::new(6, 32, Codec::Stored);
        let mut vt = PinotVt::new(6, 32);
        for b in bytes.chunks(stride) {
            vt.feed(&mut r, b);
        }
        r.commit_beat(0).unwrap();
        let data = r.finish().encode().unwrap();
        if let Some(prior) = last {
            assert_eq!(prior, data);
        }
        let mut p = PinotPlayer::from_archive(PinotArchive::decode(&data).unwrap());
        last = Some(data);
        p.speed = Speed::from_shift(-7).unwrap();
        let mut seen = vec![];
        for t in 0..16 {
            p.step_to(Tick::new(0, t)).unwrap();
            let v = p.compose_native();
            let text = [(4, 0), (4, 1), (4, 2), (0, 0), (2, 0)]
                .into_iter()
                .map(|(y, x)| p.glyphs.resolve(v.screen.get_cell(y, x)[0]))
                .collect::<String>();
            if seen.last() != Some(&text) {
                seen.push(text);
            }
        }
        assert_eq!(
            seen,
            ["a", "ab", "abc", "abcx", "abcx|", "abcx/", "abcx-", "abcx\\"]
        );
    }
}

#[test]
fn clearing_the_primary_screen_replaces_visible_lines_without_erasing_the_past() {
    let mut r = PinotRecorder::new(10, 60, Codec::Stored);
    let mut vt = PinotVt::new(10, 60);
    vt.feed(&mut r, b"earlier-line\r\n");
    r.commit_beat(0).unwrap();
    vt.feed(&mut r, b"\x1b[H\x1b[2JPRIMARY-FRAME");
    vt.release_clear_hold(&mut r);
    r.commit_beat(1).unwrap();
    let mut p =
        PinotPlayer::from_archive(PinotArchive::decode(&r.finish().encode().unwrap()).unwrap());
    for (beat, want) in [
        (1, "PRIMARY-FRAME"),
        (0, "earlier-line"),
        (1, "PRIMARY-FRAME"),
    ] {
        p.seek_beat(beat).unwrap();
        let v = p.compose_native();
        assert_eq!(
            th::pinot::search_pinot::dump_view_text(&v, &p.glyphs).trim_end(),
            want
        );
    }
}

#[test]
fn logical_cursor_after_crlf_occupies_the_next_unwritten_row() {
    let mut r = PinotRecorder::new(10, 80, Codec::Stored);
    let mut vt = PinotVt::new(10, 80);
    vt.feed(&mut r, b"BEGIN\r\nMIDDLE\r\n");
    r.commit_beat(0).unwrap();
    vt.feed(&mut r, b"NEXT\r");
    r.commit_beat(1).unwrap();
    vt.feed(&mut r, b"\n");
    r.commit_beat(2).unwrap();
    let mut p = PinotPlayer::from_archive(r.finish());
    for beat in [1, 0, 1] {
        p.seek_beat(beat).unwrap();
        let view = p.compose(80, 10);
        assert_eq!((view.cursor_row, view.cursor_col), (2, 0), "beat {beat}");
    }
}

#[test]
fn f0_common_glyphs_use_a_single_zero_based_index() {
    use th::pinot::{
        layers::Screen,
        rle::{apply_spatial_xor, encode_spatial_xor},
    };
    let empty = Screen::new(1, 1);
    for slot in 0..256 {
        let mut cell = empty.clone();
        // IDs 1..=95 are the internal printable ASCII range.
        cell.set_cell(0, 0, [96 + slot, 0, 0, 0, 0, 0]);
        let bytes = encode_spatial_xor(&empty, &cell, None);
        if slot < 128 {
            assert_eq!(bytes, [0xf0, slot as u8, 0xff]);
        }
        apply_spatial_xor(&mut cell, &bytes).unwrap();
        assert_eq!(cell.get_cell(0, 0), [0; 6]);
        apply_spatial_xor(&mut cell, &bytes).unwrap();
        assert_eq!(cell.get_cell(0, 0)[0], 96 + slot);
    }
}
