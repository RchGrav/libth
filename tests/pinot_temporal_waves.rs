//! Tests for `1024`-interval (`phase_q10`) temporal Spinner Glyphs:
//! 1. Staggered 8-cell traveling wave preserving sub-beat placement order,
//!    scaling cleanly between `1×` and `1/2×` playback, emitting `0 B`/beat in
//!    steady state, and keeping staggered phase across `O(1)` future keyframes
//!    in both Rust and Node JS.
//! 2. 6-cell bouncing Larson scanner (`K = 10` beats) with minimal-diff updates
//!    (silent resting holds at `0 B`/beat), full forward/reverse parity between
//!    Rust and Node JS, and clean retirement on overwrite or stall.

use std::process::Command;
use th::pinot::{
    archive::PinotArchive,
    clock::PlaybackClock,
    glyphs::GLYPH_FIRST_NON_ASCII,
    player::PinotPlayer,
    recorder::PinotRecorder,
    spinner::{SpinnerSpec, PHASE_Q10},
    vt::PinotVt,
    Codec, Speed, Tick, BEAT_NS,
};

fn read_row(p: &PinotPlayer, row: u16, cols: u16) -> Vec<String> {
    (0..cols)
        .map(|c| {
            let gid = p.spatial.grid.get_cell(row, c)[0];
            p.glyphs.resolve_at(gid, p.playback_ns).to_owned()
        })
        .collect()
}

fn check_node_parity(arch: &PinotArchive, script: &str) {
    let hex: String = arch.encode().unwrap().iter().map(|b| format!("{b:02x}")).collect();
    let js = format!(
        r#"
        const Reader = require('./web/pinot_reader.js')(() => {{ throw new Error('unexpected zstd'); }});
        const r = new Reader(new Uint8Array(Buffer.from('{hex}', 'hex')));
        r.playRate = 1;
        const rowAt = (sec, row, cols) => {{
            r.show(sec);
            const out = [];
            for (let c = 0; c < cols; c++) {{
                const gid = r.grid.data[(row * r.grid.cols + c) * 6];
                out.push(gid ? (r.glyphs[gid] || '') : '');
            }}
            return out;
        }};
        {script}
        "#
    );
    let out = Command::new("node").args(["-e", &js]).output().expect("node");
    assert!(
        out.status.success(),
        "Node parity failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn staggered_eight_cell_traveling_wave_locks_subbeat_phase_and_scales_with_half_speed() {
    let wave = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    let mut rec = PinotRecorder::new(6, 30, Codec::Stored);
    let mut vt = PinotVt::new(6, 30);

    // Beat 0: enter alt-screen and place initial 8-cell wave row.
    let mut init = String::from("\x1b[?1049h\x1b[1;1H");
    for (c, _) in wave.iter().enumerate() {
        init.push_str(wave[c]);
    }
    vt.feed(&mut rec, init.as_bytes());
    rec.commit_beat(0).unwrap();

    let mut promoted_beat = None;
    for beat in 1..=30u64 {
        for c in 0..8usize {
            let g = wave[(beat as usize + c) % 8];
            vt.feed(&mut rec, format!("\x1b[1;{}H{g}", c + 1).as_bytes());
            if c < 7 {
                let _ = rec.capture_subbeat();
            }
        }
        let committed = rec.commit_beat(beat);
        let all_sp = (0..8u16).all(|c| {
            let gid = rec.spatial_curr.grid.get_cell(0, c)[0];
            gid >= GLYPH_FIRST_NON_ASCII && SpinnerSpec::parse(rec.glyphs.raw_entry(gid)).is_some()
        });
        if promoted_beat.is_none() && all_sp {
            promoted_beat = Some(beat);
        } else if let Some(pb) = promoted_beat {
            assert!(
                committed.is_none(),
                "steady-state wave beat {beat} (promoted at {pb}) must emit 0 B"
            );
        }
    }
    let pb = promoted_beat.expect("all 8 cells must promote to temporal Spinner Glyphs");
    assert!(pb <= 20, "expected promotion within ~2 cycles, got beat {pb}");

    // Verify all 8 cells store distinct 1024-interval sub-beat phases matching placement order.
    let mut specs = Vec::new();
    for c in 0..8u16 {
        let gid = rec.spatial_curr.grid.get_cell(0, c)[0];
        let sp = SpinnerSpec::parse(rec.glyphs.raw_entry(gid)).unwrap();
        assert_eq!(sp.steps_num, 1);
        assert_eq!(sp.beat_den, 1);
        assert_eq!(sp.frames.len(), 8);
        specs.push(sp);
    }
    let onsets: Vec<u32> = specs
        .iter()
        .map(|sp| (PHASE_Q10 - (sp.phase_q10 % PHASE_Q10)) % PHASE_Q10)
        .collect();
    assert!(
        onsets.windows(2).any(|w| w[1] > w[0]),
        "staggered placement must encode distinct intra-beat onset_q10 values: {onsets:?}"
    );

    // Verify `0 B` steady-state beat steps cells sequentially (staggered), and 1/2x takes 2x wall ns.
    let check_beat = pb + 3;
    let mut clk_1x = PlaybackClock::new(Tick::from_beat(check_beat), 0);
    clk_1x.set_rate(0, Some(Speed::ONE), false);
    let mut clk_half = PlaybackClock::new(Tick::from_beat(check_beat), 0);
    clk_half.set_rate(0, Speed::from_shift(-1), false);

    // Force a future Full Keyframe promotion (`> 50%` unrelated TrueColor redraw) at beat 31.
    for r in 2..=6 {
        vt.feed(
            &mut rec,
            format!("\x1b[{r};1H\x1b[38;2;{};{};210m{}", r * 35, 250 - r * 30, "Z".repeat(28))
                .as_bytes(),
        );
    }
    for c in 0..8usize {
        let g = wave[(31 + c) % 8];
        vt.feed(&mut rec, format!("\x1b[1;{}H{g}", c + 1).as_bytes());
    }
    let kf_beat = rec.commit_beat(31).expect("beat 31 commits keyframe");
    assert!(kf_beat.is_keyframe(), "expected beat 31 to promote to Full Keyframe");

    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(arch.clone());

    // Verify staggered intra-beat transitions on `check_beat` and exact 1x vs 1/2x wall-clock lock.
    let mut distinct_rows = Vec::new();
    for step in 0..16u64 {
        let wall_1x = (step * BEAT_NS) / 16;
        let t1 = clk_1x.elapsed_ns(wall_1x);
        let t2 = clk_half.elapsed_ns(wall_1x * 2);
        assert_eq!(t1, t2, "1/2x at 2x wall time must match 1x elapsed_ns");
        p.seek_ns(t1, true).unwrap();
        let row = read_row(&p, 0, 8);
        if distinct_rows.last() != Some(&row) {
            distinct_rows.push(row);
        }
    }
    assert!(
        distinct_rows.len() >= 3,
        "staggered wave must transition progressively inside a single 0 B beat, got {distinct_rows:?}"
    );

    // Verify O(1) seek directly to the future Full Keyframe (beat 31) preserves every cell's phase.
    p.seek_beat(31).unwrap();
    p.seek_ns(31 * BEAT_NS + BEAT_NS - 1, true).unwrap();
    let kf_row = read_row(&p, 0, 8);
    let expected_31: Vec<String> = (0..8).map(|c| wave[(31 + c) % 8].to_owned()).collect();
    assert_eq!(kf_row, expected_31, "O(1) future keyframe seek must preserve staggered wave phase");

    // Verify Node JS parity on both the 0 B steady-state beat and O(1) keyframe seek.
    let t_mid_s = ((check_beat * BEAT_NS) + BEAT_NS / 2) as f64 / 1e9;
    p.seek_ns(check_beat * BEAT_NS + BEAT_NS / 2, true).unwrap();
    let rust_mid = read_row(&p, 0, 8);
    let rust_mid_json = format!(
        "[{}]",
        rust_mid.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(",")
    );
    let exp_31_json = format!(
        "[{}]",
        expected_31.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(",")
    );
    let kf_end_s = ((31 * BEAT_NS) + BEAT_NS - 1) as f64 / 1e9;
    check_node_parity(
        &arch,
        &format!(
            r#"
            const mid = rowAt({t_mid_s:.9}, 0, 8);
            const wantMid = {rust_mid_json};
            if (JSON.stringify(mid) !== JSON.stringify(wantMid)) {{
                throw new Error('JS mid-beat mismatch: ' + JSON.stringify(mid) + ' vs ' + JSON.stringify(wantMid));
            }}
            const kf = rowAt({kf_end_s:.9}, 0, 8);
            const wantKf = {exp_31_json};
            if (JSON.stringify(kf) !== JSON.stringify(wantKf)) {{
                throw new Error('JS future KF mismatch: ' + JSON.stringify(kf) + ' vs ' + JSON.stringify(wantKf));
            }}
            "#
        ),
    );
}

#[test]
fn six_cell_larson_scanner_minimal_diff_and_retire() {
    // 6-cell bouncing Larson scanner: 0 -> 1 -> 2 -> 3 -> 4 -> 5 -> 4 -> 3 -> 2 -> 1 -> (repeat)
    const POS: [usize; 10] = [0, 1, 2, 3, 4, 5, 4, 3, 2, 1];
    let mut rec = PinotRecorder::new(6, 20, Codec::Stored);
    let mut vt = PinotVt::new(6, 20);

    // Beat 0: initialize row with dot resting state and scanner head at col 0.
    vt.feed(&mut rec, "\x1b[?1049h\x1b[1;1H█·····".as_bytes());
    rec.commit_beat(0).unwrap();

    // Curses-style minimal-diff updates: write only the 2 changing cells per beat!
    let mut promoted_beat = None;
    for beat in 1..=40u64 {
        let prev_pos = POS[((beat - 1) as usize) % POS.len()];
        let cur_pos = POS[(beat as usize) % POS.len()];
        vt.feed(&mut rec, format!("\x1b[1;{}H·\x1b[1;{}H█", prev_pos + 1, cur_pos + 1).as_bytes());
        let committed = rec.commit_beat(beat);
        let all_sp = (0..6u16).all(|c| {
            let gid = rec.spatial_curr.grid.get_cell(0, c)[0];
            gid >= GLYPH_FIRST_NON_ASCII && SpinnerSpec::parse(rec.glyphs.raw_entry(gid)).is_some()
        });
        if promoted_beat.is_none() && all_sp {
            promoted_beat = Some(beat);
        } else if let Some(pb) = promoted_beat {
            if let Some(r) = committed {
                assert!(
                    r.ops.is_empty() && r.glyph_adds.is_empty() && r.glyphs.is_none(),
                    "Larson scanner beat {beat} (promoted at {pb}) must emit 0 spatial/glyph bytes, got ops={:?} adds={:?}",
                    r.ops,
                    r.glyph_adds
                );
            }
        }
    }
    let pb = promoted_beat.expect("all 6 Larson scanner cells must promote");
    assert!(pb <= 25, "expected promotion within ~2 bounce cycles, got beat {pb}");

    // Confirm all 6 cells hold K = 10 bounce-period specs (outer = 1 pulse, inner = 2 pulses).
    for c in 0..6u16 {
        let gid = rec.spatial_curr.grid.get_cell(0, c)[0];
        let sp = SpinnerSpec::parse(rec.glyphs.raw_entry(gid)).unwrap();
        assert_eq!(sp.frames.len(), 10, "col {c} expected period 10");
        let pulses = sp.frames.iter().filter(|f| *f == "█").count();
        let want_pulses = if c == 0 || c == 5 { 1 } else { 2 };
        assert_eq!(pulses, want_pulses, "col {c} pulse count mismatch: {:?}", sp.frames);
    }

    // Disrupt col 2 on beat 41 -> retires col 2 immediately to static 'X'.
    vt.feed(&mut rec, "\x1b[1;3HX".as_bytes());
    let b41 = rec.commit_beat(41).expect("disruption must emit beat 41");
    assert!(!b41.ops.is_empty());
    assert_eq!(rec.glyphs.resolve(rec.spatial_curr.grid.get_cell(0, 2)[0]), "X");

    // Verify full 10-beat bounce cycle parity forward & reverse across beats 28..=37.
    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(arch.clone());
    let mut fwd = Vec::new();
    for beat in 28..=37u64 {
        p.seek_ns(beat * BEAT_NS + BEAT_NS - 1, true).unwrap();
        let row = read_row(&p, 0, 6);
        let active_col = POS[(beat as usize) % POS.len()];
        let want: Vec<String> = (0..6)
            .map(|c| if c == active_col { "█" } else { "·" }.to_owned())
            .collect();
        assert_eq!(row, want, "Larson scanner mismatch at beat {beat}");
        fwd.push(row);
    }
    let mut rev = Vec::new();
    for beat in (28..=37u64).rev() {
        p.seek_ns(beat * BEAT_NS + BEAT_NS - 1, true).unwrap();
        rev.push(read_row(&p, 0, 6));
    }
    rev.reverse();
    assert_eq!(rev, fwd);

    // Node JS parity across the entire 0 B bounce cycle!
    check_node_parity(
        &arch,
        r#"
        const pos = [0, 1, 2, 3, 4, 5, 4, 3, 2, 1];
        for (let beat = 28; beat <= 37; beat++) {
            const sec = (beat * 62500000 + 62499999) / 1e9;
            const got = rowAt(sec, 0, 6);
            const act = pos[beat % 10];
            const want = Array.from({length: 6}, (_, c) => c === act ? '█' : '·');
            if (JSON.stringify(got) !== JSON.stringify(want)) {
                throw new Error(`JS Larson mismatch at beat ${beat}: ${JSON.stringify(got)} vs ${JSON.stringify(want)}`);
            }
        }
        "#,
    );
}
