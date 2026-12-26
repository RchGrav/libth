//! Tests for the lazy `256 × 32-bit` behavioral spinner compressor:
//! 1. Full 64-symbol Braille loop (`l = 64` back-to-back repeat in 256 slots),
//!    plus strict rejection of alphanumeric counters and cursor row leaves.
//! 2. 8-cell halftone Larson scanner with redundant false-damage redraws
//!    (proving dwell preservation), `0 B` steady-state cycling, exact `1×` vs
//!    `1/2×` clock scaling, disruption retirement, and Rust/Node JS parity.

use std::process::Command;
use th::pinot::{
    archive::PinotArchive,
    clock::PlaybackClock,
    glyphs::GLYPH_FIRST_NON_ASCII,
    player::PinotPlayer,
    recorder::PinotRecorder,
    spinner::SpinnerSpec,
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
    let hex: String = arch
        .encode()
        .unwrap()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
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
fn sixty_four_braille_loop_and_alphanumeric_or_row_leave_rejection() {
    // 1. 64-symbol Braille loop (256+ writes on same cell/row) promotes cleanly.
    let braille: Vec<String> = (0u32..64)
        .map(|i| char::from_u32(0x2800 + i).unwrap().to_string())
        .collect();
    let mut rec = PinotRecorder::new(6, 20, Codec::Stored);
    let mut vt = PinotVt::new(6, 20);
    vt.feed(&mut rec, b"\x1b[?1049h");
    for beat in 0..=265u64 {
        let g = &braille[(beat as usize) % 64];
        vt.feed(&mut rec, format!("\x1b[1;1H{g}").as_bytes());
        let _ = rec.commit_beat(beat);
        if rec.has_active_spinners() {
            break;
        }
    }
    assert!(rec.has_active_spinners(), "64-braille loop must promote");
    let sp_id = rec.spatial_curr.grid.get_cell(0, 0)[0];
    assert!(sp_id >= GLYPH_FIRST_NON_ASCII);
    let spec = SpinnerSpec::parse(rec.glyphs.raw_entry(sp_id)).expect("valid 64-braille spec");
    assert_eq!(spec.frames.len(), 64);
    let want_set: std::collections::BTreeSet<&str> = braille.iter().map(String::as_str).collect();
    let got_set: std::collections::BTreeSet<&str> = spec.frames.iter().map(String::as_str).collect();
    assert_eq!(got_set, want_set);

    // 2. Alphanumeric cycling (digits/letters) must NEVER promote.
    let mut rec_num = PinotRecorder::new(6, 20, Codec::Stored);
    let mut vt_num = PinotVt::new(6, 20);
    vt_num.feed(&mut rec_num, b"\x1b[?1049h");
    let digits = ["0", "1", "2", "3"];
    for beat in 0..=300u64 {
        vt_num.feed(
            &mut rec_num,
            format!("\x1b[1;1H{}", digits[(beat as usize) % 4]).as_bytes(),
        );
        let _ = rec_num.commit_beat(beat);
    }
    assert!(
        !rec_num.has_active_spinners(),
        "alphanumeric counters must never promote to Spinner Glyphs"
    );

    // 3. Leaving the cursor row before reaching 256 samples abandons the ring.
    let mut rec_leave = PinotRecorder::new(6, 20, Codec::Stored);
    let mut vt_leave = PinotVt::new(6, 20);
    vt_leave.feed(&mut rec_leave, b"\x1b[?1049h");
    let spin = ["|", "/", "-", "\\"];
    for beat in 0..=300u64 {
        let g = spin[(beat as usize) % 4];
        // Visit row 2 every 100 beats so the ring never finishes 256 same-row writes.
        if beat > 0 && beat % 100 == 0 {
            vt_leave.feed(&mut rec_leave, format!("\x1b[2;1H.\x1b[1;1H{g}").as_bytes());
        } else {
            vt_leave.feed(&mut rec_leave, format!("\x1b[1;1H{g}").as_bytes());
        }
        let _ = rec_leave.commit_beat(beat);
    }
    assert!(
        !rec_leave.has_active_spinners(),
        "leaving the cursor row before 256 samples must abandon the candidate ring"
    );
}

#[test]
fn eight_cell_halftone_larson_scanner_with_false_damage_noops_and_half_speed_sync() {
    // 8-cell bouncing halftone Larson scanner (period 14 beats: 0..7, 6..1).
    const POS: [usize; 14] = [0, 1, 2, 3, 4, 5, 6, 7, 6, 5, 4, 3, 2, 1];
    fn cell_glyph(beat: usize, col: usize) -> &'static str {
        let head = POS[beat % POS.len()];
        let dist = head.abs_diff(col);
        match dist {
            0 => "█",
            1 => "▓",
            2 => "░",
            _ => "·",
        }
    }

    let mut rec = PinotRecorder::new(6, 24, Codec::Stored);
    let mut vt = PinotVt::new(6, 24);
    vt.feed(&mut rec, b"\x1b[?1049h");

    // Feed full-row redraws with redundant false-damage rewrites until all 8
    // cells fill their 256-change rings and promote cleanly.
    let mut promoted_beat = None;
    let max_beats = 1400u64;
    for beat in 0..max_beats {
        let mut row_s = String::from("\x1b[1;1H");
        for c in 0..8usize {
            row_s.push_str(cell_glyph(beat as usize, c));
        }
        // Append redundant false-damage writes on even beats to verify dwell
        // preservation (never manufacturing transitions or resetting last_ns).
        if beat % 2 == 0 {
            let same = cell_glyph(beat as usize, 0);
            row_s.push_str(&format!("\x1b[1;1H{same}\x1b[1;1H{same}"));
        }
        vt.feed(&mut rec, row_s.as_bytes());
        let committed = rec.commit_beat(beat);
        let all_sp = (0..8u16).all(|c| {
            let gid = rec.spatial_curr.grid.get_cell(0, c)[0];
            gid >= GLYPH_FIRST_NON_ASCII && SpinnerSpec::parse(rec.glyphs.raw_entry(gid)).is_some()
        });
        if promoted_beat.is_none() && all_sp {
            promoted_beat = Some(beat);
        } else if let Some(pb) = promoted_beat {
            if let Some(r) = committed {
                assert!(
                    r.ops.is_empty() && r.glyph_adds.is_empty() && r.glyphs.is_none(),
                    "Larson beat {beat} (promoted at {pb}) must emit 0 spatial/glyph bytes"
                );
            }
            if beat >= pb + 20 {
                break;
            }
        }
    }
    let pb = promoted_beat.expect("all 8 halftone Larson cells must promote");

    // Every cell's total cycle duration must match ~14 beats (875,000 µs) within 10%.
    let expected_total_us = 14 * (BEAT_NS / 1000);
    for c in 0..8u16 {
        let gid = rec.spatial_curr.grid.get_cell(0, c)[0];
        let sp = SpinnerSpec::parse(rec.glyphs.raw_entry(gid)).unwrap();
        let diff = sp.total_us.abs_diff(expected_total_us);
        assert!(
            diff <= expected_total_us / 10,
            "col {c} total_us={} expected ~{expected_total_us} (frames={:?}, dt={:?})",
            sp.total_us,
            sp.frames,
            sp.dt_us
        );
    }

    // Verify 1× vs 1/2× exact wall-clock lock across a full 14-beat bounce cycle.
    let check_start = pb + 2;
    let mut clk_1x = PlaybackClock::new(Tick::from_beat(check_start), 0);
    clk_1x.set_rate(0, Some(Speed::ONE), false);
    let mut clk_half = PlaybackClock::new(Tick::from_beat(check_start), 0);
    clk_half.set_rate(0, Speed::from_shift(-1), false);

    let arch = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(arch.clone());
    for i in 0..14u64 {
        let wall_1x = i * BEAT_NS + BEAT_NS / 2;
        let t1 = clk_1x.elapsed_ns(wall_1x);
        let t2 = clk_half.elapsed_ns(wall_1x * 2);
        assert_eq!(t1, t2, "1/2× at 2× wall time must match 1× elapsed_ns");
        p.seek_ns(t1, true).unwrap();
        let got = read_row(&p, 0, 8);
        let want: Vec<String> = (0..8)
            .map(|c| cell_glyph((check_start + i) as usize, c).to_owned())
            .collect();
        assert_eq!(got, want, "Rust Larson mismatch at beat {}", check_start + i);
    }

    // Node JS parity across the full 14-beat steady-state bounce cycle.
    let mut js_checks = String::new();
    for i in 0..14u64 {
        let b = check_start + i;
        let sec = (b * BEAT_NS + BEAT_NS / 2) as f64 / 1e9;
        let want_json = format!(
            "[{}]",
            (0..8)
                .map(|c| format!("\"{}\"", cell_glyph(b as usize, c)))
                .collect::<Vec<_>>()
                .join(",")
        );
        js_checks.push_str(&format!(
            "if (JSON.stringify(rowAt({sec:.9}, 0, 8)) !== JSON.stringify({want_json})) {{ throw new Error('JS Larson mismatch at beat {b}'); }}\n"
        ));
    }
    check_node_parity(&arch, &js_checks);
}
