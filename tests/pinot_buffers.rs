//! Exercise the recorder across both the live and retained forms.
use th::pinot::{
    archive::PinotArchive,
    block::{BeatOp, BeatRecord},
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    Codec, Tick,
};

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

// Isolate one allocation size by choosing a nonstandard geometry and
// writing only ASCII glyphs. Each contiguous cell carries six fields.
const GRID_BYTES: usize = 197 * 257 * std::mem::size_of::<[u32; 6]>();
static COUNT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
struct Measure;
#[global_allocator]
static ALLOC: Measure = Measure;
// SAFETY: all requests and deallocations are delegated to System with
// their original layouts. The counter operations do not allocate.
unsafe impl GlobalAlloc for Measure {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() && l.size() == GRID_BYTES {
            PEAK.fetch_max(COUNT.fetch_add(1, Relaxed) + 1, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if l.size() == GRID_BYTES {
            COUNT.fetch_sub(1, Relaxed);
        }
        unsafe { System.dealloc(p, l) }
    }
}
#[test]
fn the_recorder_has_room_for_two_owned_spatial_states() {
    let mut r = PinotRecorder::new(197, 257, Codec::Stored);
    r.resize_spatial(257, 197, 197, 1, true);
    r.spatial_curr.grid.set_cell(0, 0, [1, 0, 0, 0, 0, 0]);
    r.commit_beat(0).unwrap();
    for i in 1..=32 {
        r.spatial_curr.grid.set_cell(0, i, [2, 0, 0, 0, 0, 0]);
        r.capture_subbeat(10).unwrap();
        r.spatial_curr.grid.set_cell(0, i, [3, 0, 0, 0, 0, 0]);
        r.commit_beat(u64::from(i)).unwrap();
        assert_eq!(COUNT.load(Relaxed), 2);
    }
    // A full-height rotation must not allocate a third trial grid.
    for y in 0..197 {
        for x in 0..257 {
            r.spatial_curr.grid.set_cell(
                y,
                x,
                [1 + (u32::from(x) + u32::from(y)) % 90, 0, 0, 0, 0, 0],
            );
        }
    }
    r.commit_beat(33).unwrap();
    r.spatial_curr.grid.rotate_rows(0, 196, 1);
    let frame = r.commit_beat(34).unwrap();
    assert!(frame
        .ops
        .iter()
        .any(|op| matches!(op, BeatOp::SpatialRotate { .. })));
    assert_eq!(PEAK.load(Relaxed), 2);
    let archive = r.finish();
    drop(r);
    assert_eq!(COUNT.load(Relaxed), 0);
    let mut player = PinotPlayer::from_archive(archive);
    for beat in [0, 33, 34, 0, 34] {
        player.seek_beat(beat).unwrap();
        assert_eq!(COUNT.load(Relaxed), 2);
        assert_eq!(PEAK.load(Relaxed), 2, "loading beat {beat}");
    }
    drop(player);
    assert_eq!(COUNT.load(Relaxed), 0);
}

#[test]
fn stored_differential_has_one_payload_and_reverses_to_the_prior_picture() {
    let mut r = PinotRecorder::new(8, 80, Codec::Stored);
    let mut vt = PinotVt::new(8, 80);
    vt.feed(
        &mut r,
        b"\x1b[?1049habcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ",
    );
    r.commit_beat(0).unwrap();
    for (i, c) in b"AaBb".iter().enumerate() {
        vt.feed(&mut r, &[*c]);
        let event = r.commit_beat(i as u64 + 1).unwrap();
        assert!(event.differential.is_some());
        let stored = r.current_block().records.last().unwrap();
        let is_live_step = (stored.flags & th::pinot::block::flags::LIVE_STEP) != 0;
        let has_spatial_step_op = stored
            .ops
            .iter()
            .any(|o| matches!(o, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }));
        assert_eq!(
            is_live_step,
            stored.differential.as_ref().unwrap().diff_from_kf.is_empty(),
            "single spatial payload invariant violated"
        );
        // Format v8 retains reversible step ops alongside direct anchors for bidirectional stepping.
        assert!(has_spatial_step_op, "step op must be retained on every changed beat");
    }
    let a = PinotArchive::decode(&r.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(a);
    for i in [0, 1, 2, 3, 4, 3, 2, 1, 0, 4, 1] {
        p.step_to(Tick::from_beat(i)).unwrap();
        for (j, c) in b"AaBb".iter().enumerate() {
            let id = p.spatial.grid.get_cell(0, 52 + j as u16)[0];
            assert_eq!(
                id,
                if j < i as usize { u32::from(c - 31) } else { 0 },
                "beat {i} column {j}"
            );
        }
    }
}

#[test]
fn live_sends_only_the_step_and_the_remote_recovers_the_direct_difference() {
    let mut r = PinotRecorder::new(8, 80, Codec::Stored);
    let mut vt = PinotVt::new(8, 80);
    let mut live = PinotPlayer::from_archive(PinotArchive::new(8, 80, Codec::Stored));
    let mut seen = 0;
    for (i, input) in [
        b"\x1b[?1049habcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ".as_slice(),
        b"A",
        b"B",
        b"\x1b[?25l",
        b"\x1b[1;53H  ",
    ]
    .iter()
    .enumerate()
    {
        vt.feed(&mut r, input);
        let frame = r.commit_beat(i as u64).unwrap();
        let mut bytes = vec![];
        frame.encode(&mut bytes);
        let (msg, len) = BeatRecord::decode(&bytes, i as u16).unwrap();
        assert_eq!(len, bytes.len());
        if let Some(d) = &msg.differential {
            assert!(d.diff_from_kf.is_empty());
            seen += 1;
        }
        live.apply_forward(&msg).unwrap();
        assert_eq!(live.spatial.grid, r.spatial_curr.grid);
        let stored = live.retain_current(&msg).unwrap();
        assert_eq!(stored.differential, frame.differential);
    }
    assert_eq!(seen, 4);
}

#[test]
fn direct_rotation_preserves_base_forward_reverse_and_seek() {
    let mut r = PinotRecorder::new(20, 80, Codec::Stored);
    r.resize_spatial(80, 20, 20, 1, true);
    for y in 0..20 {
        for x in 0..80 {
            r.spatial_curr.grid.set_cell(
                y,
                x,
                [1 + (u32::from(x) + u32::from(y)) % 90, 0, 0, 0, 0, 0],
            );
        }
    }
    r.commit_beat(0).unwrap();
    let mut frames = vec![r.spatial_curr.grid.clone()];
    for i in 1..=3 {
        r.spatial_curr.grid.rotate_rows(0, 19, 1);
        r.spatial_curr.grid.set_cell(19, 5, [93, 0, 0, 0, 0, 0]);
        let f = r.commit_beat(i).unwrap();
        let d = f
            .differential
            .expect("a rotation and residual fit under half the base");
        assert!(d.diff_from_kf.is_empty());
        assert!(f
            .ops
            .iter()
            .any(|o| matches!(o, BeatOp::SpatialRotate { .. })));
        let stored = r.current_block().records.last().unwrap();
        if (stored.flags & th::pinot::block::flags::LIVE_STEP) != 0 {
            assert!(stored
                .ops
                .iter()
                .any(|o| matches!(o, BeatOp::SpatialRotate { .. })));
        } else {
            assert_eq!(stored.differential.as_ref().unwrap().diff_from_kf[0], 0xf4);
        }
        frames.push(r.spatial_curr.grid.clone());
    }
    let bytes = r.finish().encode().unwrap();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    assert!(std::process::Command::new("node")
        .args(["web/check_timeline.js", "rotation", &hex])
        .status()
        .unwrap()
        .success());
    let a = PinotArchive::decode(&bytes).unwrap();
    let mut p = PinotPlayer::from_archive(a);
    for i in [1, 2, 3, 2, 1, 0, 3] {
        p.step_to(Tick::from_beat(i)).unwrap();
        assert_eq!(p.spatial.grid, frames[i as usize]);
        p.seek_beat(i).unwrap();
        assert_eq!(p.spatial.grid, frames[i as usize]);
    }
}

#[test]
fn wheel_exposes_the_displaced_text_without_blank_rows() {
    use th::pinot::logical::LineRecord;
    for flags in [0, 2] {
        let mut r = PinotRecorder::new(5, 12, Codec::Stored);
        for c in 'A'..='G' {
            r.logical_append(LineRecord::plain(c.to_string(), true));
        }
        r.resize_spatial(12, 2, 5, flags, false);
        for (y, c) in b"XY".iter().copied().enumerate() {
            r.spatial_curr
                .grid
                .set_cell(y as u16, 0, [u32::from(c - 31), 0, 0, 0, 0, 0]);
        }
        r.commit_beat(0).unwrap();
        let bytes = r.finish().encode().unwrap();
        let mut p = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
        p.seek_beat(0).unwrap();
        let expected = if flags == 0 {
            ["EFGXY", "DEFGX", "CDEFG", "ABCDE"]
        } else {
            ["EFGXY", "DEFXY", "CDEXY", "ABCXY"]
        };
        for (up, want) in [0, 1, 2, 4].into_iter().zip(expected) {
            p.scroll_up = up;
            let view = p.compose(7, 5);
            assert_eq!(view.screen.cols, 12);
            let text: String = (0..5)
                .map(|y| p.glyphs.resolve(view.screen.get_cell(y, 0)[0]))
                .collect();
            assert_eq!(text, want, "scroll by {up} flags {flags}");
        }
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert!(std::process::Command::new("node")
            .args(["web/check_timeline.js", "wheel", &hex])
            .status()
            .unwrap()
            .success());
    }
}

#[test]
fn a_resize_uses_the_addressable_previous_picture_without_copying_its_cells_to_undo() {
    let mut r = PinotRecorder::new(20, 80, Codec::Stored);
    r.resize_spatial(80, 20, 20, 1, true);
    for x in 0..80 {
        r.spatial_curr
            .grid
            .set_cell(0, x, [u32::from(x) + 1, 0, 0, 0, 0, 0]);
    }
    r.commit_beat(0).unwrap();
    r.resize_spatial(40, 12, 12, 1, false);
    r.commit_beat(1).unwrap();
    assert!(r.undo.byte_len() <= 9, "{} undo bytes", r.undo.byte_len());
    let mut p =
        PinotPlayer::from_archive(PinotArchive::decode(&r.finish().encode().unwrap()).unwrap());
    p.step_to(Tick::from_beat(1)).unwrap();
    p.step_to(Tick::from_beat(0)).unwrap();
    for x in 0..80 {
        assert_eq!(p.spatial.grid.get_cell(0, x)[0], u32::from(x) + 1);
    }
}

#[test]
fn transcript_only_updates_carry_no_spatial_payload() {
    use th::pinot::logical::LineRecord;
    let mut r = PinotRecorder::new(20, 80, Codec::Stored);
    r.resize_spatial(80, 2, 20, 2, false);
    for x in 0..80 {
        r.spatial_curr
            .grid
            .set_cell(0, x, [u32::from(x) + 1, 0, 0, 0, 0, 0]);
    }
    r.commit_beat(0).unwrap();
    r.spatial_curr.grid.set_cell(1, 10, [13, 0, 0, 0, 0, 0]);
    r.commit_beat(1).unwrap();
    for t in 2..10 {
        r.logical_append(LineRecord::plain("text".to_owned(), true));
        let f = r.commit_beat(t).unwrap();
        assert!(f.differential.unwrap().diff_from_kf.is_empty());
        assert!(r
            .current_block()
            .records
            .last()
            .unwrap()
            .differential
            .as_ref()
            .unwrap()
            .diff_from_kf
            .is_empty());
    }
    r.spatial_curr.grid.set_cell(1, 10, [0; 6]);
    r.commit_beat(10).unwrap();
    let mut p =
        PinotPlayer::from_archive(PinotArchive::decode(&r.finish().encode().unwrap()).unwrap());
    for beat in [9, 0, 1, 4, 10, 9, 1, 0] {
        p.step_to(Tick::from_beat(beat)).unwrap();
        assert_eq!(
            p.spatial.grid.get_cell(1, 10)[0],
            if beat > 0 && beat < 10 { 13 } else { 0 }
        );
    }
}

#[test]
fn pure_unicode_never_enters_the_spatial_dictionary() {
    for stride in [1, 1000] {
        let mut r = PinotRecorder::new(6, 12, Codec::Stored);
        let mut vt = PinotVt::new(6, 12);
        for (i, text) in ["a語🙂e\u{301}", "─┬🍊"].into_iter().enumerate() {
            for b in format!("{text}\r\n").as_bytes().chunks(stride) {
                vt.feed(&mut r, b);
            }
            let f = r.commit_beat(i as u64).unwrap();
            assert_eq!(r.logical.lines[i].text, text);
            assert_eq!(r.glyphs.next_id(), th::pinot::glyphs::GLYPH_FIRST_NON_ASCII);
            assert!(f.glyph_adds.is_empty() && f.glyphs.is_none());
            assert_eq!(r.spatial_curr.h_spatial, 0);
            assert_eq!(r.undo.byte_len(), 0);
        }
    }
}

#[test]
fn editable_bottom_line_stays_spatial_until_graduation() {
    use th::pinot::search_pinot::dump_view_text;
    let mut r = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);
    for (i, bytes) in [
        b"permanent\r\nabc\rXYZ".as_slice(),
        b"\x08Q",
        b"\rT",
        b"\r\n",
    ]
    .into_iter()
    .enumerate()
    {
        vt.feed(&mut r, bytes);
        let f = r.commit_beat(i as u64).unwrap();
        assert!(!f.ops.iter().any(|o| matches!(
            o,
            BeatOp::LogicalPatch { .. }
                | BeatOp::LogicalSplice { .. }
                | BeatOp::LogicalTruncate { .. }
        )));
        assert_eq!(r.spatial_curr.h_spatial, u16::from(i < 3));
        assert_eq!(r.logical.lines.len(), 1 + usize::from(i == 3));
        assert_eq!(r.logical.lines[0].text, "permanent");
    }
    assert_eq!(r.logical.lines[1].text, "TYQ");
    let mut p =
        PinotPlayer::from_archive(PinotArchive::decode(&r.finish().encode().unwrap()).unwrap());
    for (t, tail) in [(3, "TYQ"), (1, "XYQ"), (0, "XYZ"), (2, "TYQ")] {
        p.seek_beat(t).unwrap();
        assert_eq!(
            dump_view_text(&p.compose_native(), &p.glyphs).trim(),
            format!("permanent\n{tail}")
        );
    }
}

#[test]
fn only_backtracked_rows_get_cell_storage() {
    let mut vt = PinotVt::new(197, 257);
    let mut r = PinotRecorder::new(197, 257, Codec::Stored);
    assert_eq!(vt.active_screen().allocated_bytes(), 0);
    for _ in 0..250 {
        vt.feed(&mut r, "漢字📱 and prose\r\n".as_bytes());
    }
    vt.feed(&mut r, b"rule\r\ninput\r\nstatus");
    assert_eq!(vt.active_screen().allocated_bytes(), 0);
    vt.feed(&mut r, b"\x1b[2A\r");
    assert_eq!(vt.active_screen().allocated_bytes(), 3 * 257 * 24);
    assert_eq!(r.spatial_curr.h_spatial, 3);
    assert_eq!(r.logical.lines.len(), 250);
    assert_eq!(r.glyphs.next_id(), th::pinot::glyphs::GLYPH_FIRST_NON_ASCII);
    assert_eq!(r.glyphs.resolve(r.spatial_curr.grid.get_cell(0, 0)[0]), "r");
}

#[test]
fn bottom_prompt_repeated_cup_to_column_zero_replaces_in_place() {
    let mut r = PinotRecorder::new(22, 96, Codec::Stored);
    let mut vt = PinotVt::new(22, 96);
    for i in 0..100 {
        vt.feed(&mut r, format!("history {i:03}\r\n").as_bytes());
    }
    for (i, text) in ["a", "ab", "abc"].into_iter().enumerate() {
        vt.feed(&mut r, format!("\x1b[22;1H\x1b[2KCHAT> {text}").as_bytes());
        r.commit_beat(i as u64).unwrap();
    }
    let mut p =
        PinotPlayer::from_archive(PinotArchive::decode(&r.finish().encode().unwrap()).unwrap());
    for (beat, text) in [(2, "abc"), (1, "ab"), (0, "a"), (1, "ab")] {
        p.seek_beat(beat).unwrap();
        let v = p.compose_native();
        let picture = th::pinot::search_pinot::dump_view_text(&v, &p.glyphs);
        assert_eq!(
            picture.trim_end().lines().last(),
            Some(format!("CHAT> {text}").as_str())
        );
        assert_eq!(picture.matches("CHAT>").count(), 1);
    }
}
