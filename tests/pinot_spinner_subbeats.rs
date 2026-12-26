//! Tests for unindexed ordered sub-beats, `0 B`-steady-state Spinner Glyphs
//! (`5,400 FPS` FreeBSD `twiddle()`), scrubbing span glyph tables (Direct Diff
//! anchors, `keyframe M.n` spares, slot reuse across eviction), and clipped
//! HTML export `keyframe_bitmap` (`kfBm`) + Node browser-bundle playback.

use std::process::Command;
use th::pinot::{
    archive::PinotArchive,
    block::{flags, BeatOp, BeatRecord, KeyframeHeader, PinotBlock},
    export::export_html,
    glyphs::{GlyphSnapshot, GlyphTable, GLYPH_FIRST_NON_ASCII},
    layers::Screen,
    live_seek::seek_recorder_tick,
    player::PinotPlayer,
    recorder::PinotRecorder,
    rle::{encode_spatial_keyframe, encode_spatial_xor},
    spinner::SpinnerSpec,
    vt::PinotVt,
    Codec, Tick, BEAT_NS, BLOCK_BEATS,
};

fn build_twiddle_burst(cycles: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(cycles * 8);
    let seq = *b"|/-\\";
    for i in 0..cycles {
        for &g in &seq {
            if i > 0 || g != b'|' {
                out.push(0x08);
            }
            out.push(g);
        }
    }
    out
}

#[test]
fn freebsd_twiddle_5400fps_promotes_spinner_and_emits_zero_bytes_steady_state() {
    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);

    // 84 full 4-frame cycles = 336 writes (~5,376 FPS in a 62.5 ms beat).
    let burst = build_twiddle_burst(84);
    let mut init = Vec::from(b"\x1b[?1049h".as_slice());
    init.extend_from_slice(&burst);
    vt.feed(&mut rec, &init);
    let b0 = rec.commit_beat(0).expect("beat 0 promotes spinner");
    assert!(b0.is_keyframe());
    let sp_id = rec.spatial_curr.grid.get_cell(0, 0)[0];
    assert!(sp_id >= GLYPH_FIRST_NON_ASCII, "cell (0,0) must hold a Spinner Glyph ID");
    let raw = rec.glyphs.raw_entry(sp_id);
    let spec = SpinnerSpec::parse(raw).expect("valid SpinnerSpec");
    assert_eq!(spec.frames, vec!["|", "/", "-", "\\"]);
    assert_eq!(spec.beat_den, 1);
    assert!(spec.steps_num >= 335, "expected ~336 steps/beat, got {}", spec.steps_num);
    assert!(
        !b0.ops.iter().any(|op| matches!(op, BeatOp::SubBeat(v) if v.len() > 2)),
        "spinner sub-beats must collapse into Spinner Glyph on beat 0"
    );

    // Beats 1..=8: uninterrupted 5,400 FPS spinning emits 0 B per beat!
    let mut steady = vec![0x08];
    steady.extend_from_slice(&build_twiddle_burst(84));
    for beat in 1..=8u64 {
        vt.feed(&mut rec, &steady);
        assert!(
            rec.commit_beat(beat).is_none(),
            "steady-state spinning beat {beat} must emit 0 B"
        );
    }

    // Beat 9: stall with zero further PTY bytes -> retires Spinner Glyph to static resting glyph.
    assert!(rec.has_active_spinners());
    let b9 = rec.commit_beat(9).expect("stalled spinner must retire with 1 Cell-XOR");
    assert!(!rec.has_active_spinners());
    let resting_id = rec.spatial_curr.grid.get_cell(0, 0)[0];
    assert!(resting_id < GLYPH_FIRST_NON_ASCII, "retired cell must hold static ASCII glyph");
    assert_eq!(b9.ops.iter().filter(|op| matches!(op, BeatOp::SpatialXor(_))).count(), 1);

    // Beat 10: silence after retirement emits 0 B.
    assert!(rec.commit_beat(10).is_none());

    // Slow-motion 1/1024x continuous playback steps smoothly forward and reverse!
    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(arch.clone());
    p.seek_ns(BEAT_NS, true).unwrap();
    let mut seen_fwd = Vec::new();
    let step_ns = BEAT_NS / u64::from(spec.steps_num);
    for i in 0..8u64 {
        let t = BEAT_NS + i * step_ns + step_ns / 2;
        p.seek_ns(t, true).unwrap();
        let gid = p.spatial.grid.get_cell(0, 0)[0];
        let ch = p.glyphs.resolve_at(gid, p.playback_ns).to_owned();
        seen_fwd.push(ch);
    }
    assert_eq!(seen_fwd.len(), 8);
    // Consecutive frames must advance around `| -> / -> - -> \`.
    let ring = ["|", "/", "-", "\\"];
    for w in seen_fwd.windows(2) {
        let i0 = ring.iter().position(|x| *x == w[0]).unwrap();
        let i1 = ring.iter().position(|x| *x == w[1]).unwrap();
        assert_eq!((i0 + 1) % 4, i1, "expected forward cycle step, got {:?}", seen_fwd);
    }
    // Reverse playback spins backward.
    let mut seen_rev = Vec::new();
    for i in (0..8u64).rev() {
        let t = BEAT_NS + i * step_ns + step_ns / 2;
        p.seek_ns(t, true).unwrap();
        let gid = p.spatial.grid.get_cell(0, 0)[0];
        seen_rev.push(p.glyphs.resolve_at(gid, p.playback_ns).to_owned());
    }
    seen_rev.reverse();
    assert_eq!(seen_rev, seen_fwd);

    // Beat 9 retired cell resolves to static glyph.
    p.seek_ns(9 * BEAT_NS, true).unwrap();
    let g9 = p.spatial.grid.get_cell(0, 0)[0];
    assert_eq!(p.glyphs.resolve_at(g9, p.playback_ns), p.glyphs.resolve(resting_id));

    // Verify browser JS player animates the exact same Spinner Glyph definition.
    let hex: String = arch.encode().unwrap().iter().map(|b| format!("{b:02x}")).collect();
    let js = format!(
        r#"
        const C = require('./web/pinot_codec.js');
        const Reader = require('./web/pinot_reader.js')(() => {{ throw new Error('unexpected zstd'); }});
        const buf = Buffer.from('{hex}', 'hex');
        const r = new Reader(new Uint8Array(buf));
        r.playRate = 1;
        const stepS = (1 / 16) / {spb};
        const out = [];
        for (let i = 0; i < 8; i++) {{
            r.show(1 / 16 + i * stepS + stepS / 2);
            const g = r.glyphs[r.grid.data[0]];
            out.push(g);
        }}
        const ring = ['|','/','-','\\'];
        for (let i = 0; i < out.length - 1; i++) {{
            if ((ring.indexOf(out[i]) + 1) % 4 !== ring.indexOf(out[i + 1])) {{
                throw new Error('JS spinner mismatch: ' + JSON.stringify(out));
            }}
        }}
        r.show(9 / 16);
        if (r.grid.data[0] >= 96) throw new Error('expected retired static glyph at beat 9');
        "#,
        spb = spec.steps_num
    );
    let status = Command::new("node").args(["-e", &js]).status().expect("node");
    assert!(status.success(), "JS Spinner Glyph check failed");
}

#[test]
fn spinner_disruption_by_overwrite_retires_to_new_glyph() {
    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);
    let mut init = Vec::from(b"\x1b[?1049h".as_slice());
    init.extend_from_slice(&build_twiddle_burst(12));
    vt.feed(&mut rec, &init);
    let _ = rec.commit_beat(0).unwrap();
    assert!(rec.has_active_spinners());

    // Disrupt the spinner with a completely different glyph.
    vt.feed(&mut rec, b"\x08!");
    let b1 = rec.commit_beat(1).expect("disruption must emit beat 1");
    assert!(!rec.has_active_spinners());
    let g = rec.spatial_curr.grid.get_cell(0, 0)[0];
    assert_eq!(rec.glyphs.resolve(g), "!");
    assert!(rec.commit_beat(2).is_none(), "post-disruption silence must emit 0 B");
    let _ = b1;
}

#[test]
fn scrubbing_uses_full_span_glyph_table_across_direct_diff_and_spare_keyframe() {
    // Build a deterministic archive:
    // - Beat 0: KF 1.0 with empty table, blank 2x4 grid.
    // - Beat 1: LIVE_STEP introducing newcomer slot 0 = "雪".
    // - Beat 2: Direct Diff anchor (`!LIVE_STEP`) placing "雪" at (0,0) and slot 1 = "雨" at (0,1).
    // - Beat 3: LIVE_STEP placing "雨" at (0,2).
    // - Beat 4: Spare Keyframe 1.1 carrying full snapshot ["雪", "雨"].
    // - Beat 5: LIVE_STEP introducing slot 2 = "風" at (0,3) (trailing open span).
    let mut glyphs = GlyphTable::new();
    let mut g0 = Screen::new(2, 4);
    let g_snow = glyphs.intern("雪");
    let mut g1 = g0.clone();
    g1.set_cell(0, 0, [g_snow, 0, 0, 0, 0, 0]);
    let g_rain = glyphs.intern("雨");
    let mut g2 = g1.clone();
    g2.set_cell(0, 1, [g_rain, 0, 0, 0, 0, 0]);
    let mut g3 = g2.clone();
    g3.set_cell(0, 2, [g_rain, 0, 0, 0, 0, 0]);
    let g_wind = glyphs.intern("風");
    let mut g5 = g3.clone();
    g5.set_cell(0, 3, [g_wind, 0, 0, 0, 0, 0]);
    let _ = &mut g0;

    let mut blk = PinotBlock::new(0, 4, 2, 0);
    let make_diff = |beat: u16, base_kf_major: u32, live: bool, diff_kf: Vec<u8>, ops: Vec<BeatOp>, adds: Vec<(u32, String)>| BeatRecord {
        beat_in_block: beat,
        cursor: Default::default(),
        flags: flags::DIFFERENTIAL | if live { flags::LIVE_STEP } else { 0 },
        mouse_mode: None,
        keyframe: None,
        differential: Some(th::pinot::block::Differential {
            base_kf_major,
            logical_line_head: 0,
            logical_tail_bytes: 0,
            undo_arena_offset: 1,
            spatial_w: 4,
            spatial_h: 2,
            spatial_flags: 1,
            diff_from_kf: diff_kf,
        }),
        glyphs: None,
        glyph_adds: adds,
        ops,
    };
    blk.push(BeatRecord {
        beat_in_block: 0,
        cursor: Default::default(),
        flags: flags::KEYFRAME | flags::HAS_GLYPHS,
        mouse_mode: None,
        keyframe: Some(KeyframeHeader {
            kf_major: 1,
            kf_minor: 0,
            logical_line_head: 0,
            logical_tail_bytes: 0,
            undo_arena_offset: 1,
            active_thalt: 0,
            term_rows: 2,
            term_cols: 4,
            spatial_h: 2,
            spatial_flags: 1,
            mouse_mode: 0,
            spatial_snapshot: encode_spatial_keyframe(&g0),
        }),
        differential: None,
        glyphs: Some(GlyphSnapshot { epoch: 1, entries: vec![] }),
        glyph_adds: Vec::new(),
        ops: Vec::new(),
    });
    blk.push(make_diff(
        1, 1, true, vec![],
        vec![BeatOp::SpatialXor(encode_spatial_xor(&g0, &g1, None))],
        vec![(g_snow, "雪".into())],
    ));
    blk.push(make_diff(
        2, 1, false,
        encode_spatial_xor(&g0, &g2, None),
        vec![BeatOp::SpatialXor(encode_spatial_xor(&g1, &g2, None))],
        vec![(g_rain, "雨".into())],
    ));
    blk.push(make_diff(
        3, 1, true, vec![],
        vec![BeatOp::SpatialXor(encode_spatial_xor(&g2, &g3, None))],
        vec![],
    ));
    blk.push(BeatRecord {
        beat_in_block: 4,
        cursor: Default::default(),
        flags: flags::KEYFRAME | flags::SPARE_KEYFRAME | flags::HAS_GLYPHS,
        mouse_mode: None,
        keyframe: Some(KeyframeHeader {
            kf_major: 1,
            kf_minor: 1,
            logical_line_head: 0,
            logical_tail_bytes: 0,
            undo_arena_offset: 1,
            active_thalt: 0,
            term_rows: 2,
            term_cols: 4,
            spatial_h: 2,
            spatial_flags: 1,
            mouse_mode: 0,
            spatial_snapshot: encode_spatial_keyframe(&g3),
        }),
        differential: None,
        glyphs: Some(GlyphSnapshot { epoch: 1, entries: vec!["雪".into(), "雨".into()] }),
        glyph_adds: Vec::new(),
        ops: vec![BeatOp::SpatialXor(Vec::new())],
    });
    blk.push(make_diff(
        5, 1, true, vec![],
        vec![BeatOp::SpatialXor(encode_spatial_xor(&g3, &g5, None))],
        vec![(g_wind, "風".into())],
    ));

    let mut arch = PinotArchive::new(2, 4, Codec::Stored);
    arch.total_beats = 6;
    arch.blocks.push(blk);
    let encoded = arch.encode().unwrap();
    let decoded = PinotArchive::decode(&encoded).unwrap();
    let mut p = PinotPlayer::from_archive(decoded);

    // Rust player scrubbing in arbitrary order across direct diff anchor and spare keyframe.
    for (beat, want) in [
        (3u64, ["雪", "雨", "雨", ""]),
        (2, ["雪", "雨", "", ""]),
        (5, ["雪", "雨", "雨", "風"]),
        (1, ["雪", "", "", ""]),
        (4, ["雪", "雨", "雨", ""]),
        (2, ["雪", "雨", "", ""]),
    ] {
        p.seek_beat(beat).unwrap();
        let got: Vec<&str> = (0..4u16)
            .map(|c| p.glyphs.resolve(p.spatial.grid.get_cell(0, c)[0]))
            .collect();
        assert_eq!(got, want, "Rust scrub mismatch at beat {beat}");
    }

    // Web JS player must resolve the exact same glyphs when jumping straight to beats 2, 3, 4, 5!
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    let js = format!(
        r#"
        const Reader = require('./web/pinot_reader.js')(() => {{ throw new Error('unexpected zstd'); }});
        const buf = Buffer.from('{hex}', 'hex');
        for (const [beat, want] of [[2, ['雪','雨','','']], [3, ['雪','雨','雨','']], [4, ['雪','雨','雨','']], [5, ['雪','雨','雨','風']]]) {{
            const r = new Reader(new Uint8Array(buf));
            r.seekBeat(beat);
            const got = [0,1,2,3].map(c => r.glyphs[r.grid.data[c*6]] || '');
            if (JSON.stringify(got) !== JSON.stringify(want)) {{
                throw new Error('JS scrub mismatch at beat ' + beat + ': ' + JSON.stringify(got));
            }}
        }}
        "#
    );
    let status = Command::new("node").args(["-e", &js]).status().expect("node");
    assert!(status.success(), "JS scrubbing glyph-table test failed");
}

#[test]
fn clipped_html_export_sets_kfbm_and_keeps_whole_beat_during_subbeat_playback() {
    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HBEAT0");
    rec.commit_beat(0).unwrap();
    for beat in 1..=6u64 {
        vt.feed(&mut rec, format!("\x1b[1;1HFRAME{beat}").as_bytes());
        if beat == 3 {
            vt.feed(&mut rec, b"\x1b[1;1HSTEP1");
            rec.capture_subbeat().unwrap();
            vt.feed(&mut rec, b"\x1b[1;1HSTEP2");
            rec.capture_subbeat().unwrap();
            vt.feed(&mut rec, b"\x1b[1;1HFINAL");
        }
        rec.commit_beat(beat).unwrap();
    }
    let arch = rec.finish();
    let _ = export_html(&arch, "ClipTest").unwrap();

    // Clip `[2..6)` via C export FFI so clip_archive builds a synthetic KF 0 with `blk.push`.
    let tmp = std::env::temp_dir().join(format!("pinot_clip_kfbm_{}.html", std::process::id()));
    let mut play = Box::new(th::ffi_rec::th_play::pinot(Box::new(
        th::ffi_rec::PinotViewport::from_archive(arch, 0, 0).unwrap(),
    )));
    let file = std::fs::File::create(&tmp).unwrap();
    use std::os::fd::AsRawFd;
    let rc = unsafe {
        th::ffi_html::th_play_export_html_fd(
            &mut *play,
            std::ptr::null_mut(),
            file.as_raw_fd(),
            c"Clip".as_ptr(),
            std::ptr::null(),
            2 * BEAT_NS,
            6 * BEAT_NS,
            -1,
            false,
            24,
            None,
            std::ptr::null_mut(),
        )
    };
    drop(file);
    assert_eq!(rc, 0);
    let html = std::fs::read_to_string(&tmp).unwrap();
    let _ = std::fs::remove_file(&tmp);
    let marker = "data-pinot-beats=\"4\">";
    let start = html.find(marker).expect("data-pinot-archive tag") + marker.len();
    let end = html[start..].find("</script>").unwrap() + start;
    let b64 = &html[start..end];

    let js = format!(
        r#"
        const fzstd = require('./web/fzstd.js');
        const Reader = require('./web/pinot_reader.js')(b => fzstd.decompress(b));
        const raw = Uint8Array.from(Buffer.from('{b64}', 'base64'));
        const r = new Reader(raw);
        r.playRate = 1;
        // kfBm bit 0 MUST be set on clipped block 0 so seekBeat never throws 'missing base'.
        if ((r.arch.blocks[0].kfBm[0] & 1) !== 1) throw new Error('kfBm bit 0 unset');
        r.seekBeat(0);
        // Sub-beats live on relative beat 1 (original beat 3): wholeBeat MUST remain 1 across frames!
        r.show(1 / 16 + 0.005);
        if (r.wholeBeat !== 1) throw new Error('wholeBeat cleared during sub-beat show: ' + r.wholeBeat);
        const wbBefore = r.wholeBeat;
        r.show(1 / 16 + 0.030);
        if (r.wholeBeat !== wbBefore) throw new Error('wholeBeat mutated across sub-beat frame');
        r.show(1 / 16 + 0.055);
        if (r.wholeBeat !== wbBefore) throw new Error('wholeBeat mutated on final sub-beat frame');
        const row = [0,1,2,3,4].map(c => r.glyphs[r.grid.data[c*6]] || '').join('');
        if (row !== 'FINAL') throw new Error('expected FINAL, got ' + row);
        "#
    );
    let status = Command::new("node").args(["-e", &js]).status().expect("node");
    assert!(status.success(), "Clipped HTML export kfBm/wholeBeat JS test failed");
    let _ = (Tick::from_beat(0), BLOCK_BEATS, seek_recorder_tick);
}
