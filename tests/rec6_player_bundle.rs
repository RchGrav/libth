//! Integration tests for `rec::bundle` (`THBIN006` + raw `.th6` append),
//! `rec::native_player` (forward/reverse, terminal scrollback, and
//! embedded log filter on `.th6`-only & in-memory bundles), and the `th` CLI
//! standalone recorder, inspector, and runnable binary exporter.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use th::rec::bundle::{
    export_standalone_binary, pack_bundle_trailer, unpack_from_bytes, BundleOptions,
};
use th::rec::native_player::{NativePlayer, PlayerAction, PlayerConfig, PlayerKey};
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::BEAT_NS;

fn temp_path(name: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("th_bundle_test_{}_{}_{}", std::process::id(), n, name));
    let _ = fs::remove_file(&p);
    p
}

fn put_row(fr: &mut FileRecorder, t: u64, row: u16, col: u16, width: usize, text: &str) {
    let mut chars: Vec<char> = text.chars().take(width).collect();
    while chars.len() < width {
        chars.push(' ');
    }
    let mut bufs = vec![[0u8; 4]; chars.len()];
    let mut lens = vec![0usize; chars.len()];
    for (i, &ch) in chars.iter().enumerate() {
        lens[i] = ch.encode_utf8(&mut bufs[i]).len();
    }
    let cells: Vec<CellIn<'_>> = bufs
        .iter()
        .zip(&lens)
        .map(|(b, &l)| CellIn {
            text: &b[..l],
            attr: 1 << 12,
            ..Default::default()
        })
        .collect();
    fr.recorder().write(t, row, col, &cells).unwrap();
}

fn build_multipane_th6(path: &std::path::Path) -> Vec<u8> {
    let origin = 5_000_000_000u64;
    let mut fr = FileRecorder::create(path, 8, 40, origin, 3).unwrap();
    fr.recorder().extra(origin, b"\0BM6T\x02SplitPane").unwrap();
    for step in 0..14usize {
        let t = origin + (step as u64) * BEAT_NS;
        fr.recorder().begin_change();
        put_row(&mut fr, t, 0, 0, 40, "HEADER FIXED");
        for r in 1..7u16 {
            let idx = step + (r as usize - 1);
            let ltxt = if idx == 4 {
                "L-04 fatal checksum mismatch".to_string()
            } else if idx.is_multiple_of(2) {
                format!("L-{idx:02} fatal worker retry noise")
            } else {
                format!("L-{idx:02} ok")
            };
            let rtxt = format!("R-{:02} pane", step * 2 + (r as usize - 1));
            put_row(&mut fr, t, r, 0, 19, &ltxt);
            put_row(&mut fr, t, r, 19, 2, "| ");
            put_row(&mut fr, t, r, 21, 19, &rtxt);
        }
        put_row(&mut fr, t, 7, 0, 40, "> FOOTER PROMPT");
        fr.recorder().end_change();
    }
    fr.finish(origin + 15 * BEAT_NS).unwrap();
    fs::read(path).unwrap()
}

#[test]
fn bundle_trailer_crc_tamper_raw_append_and_rebundle() {
    let th6_path = temp_path("sample.th6");
    let th6 = build_multipane_th6(&th6_path);

    let fake_elf = b"\x7fELF\x02\x01\x01\0fake-runner-with-rodata-THREC006-inside-sections\0\0\0\0";
    assert!(unpack_from_bytes(fake_elf).unwrap().is_none(), "plain ELF with THREC006 in rodata must not false-trigger");

    // 1. Structured THBIN006 bundle + CRC tamper check + re-bundle stripping
    let runner_path = temp_path("fake_runner");
    let bundled_1 = temp_path("bundled_1");
    let bundled_2 = temp_path("bundled_2");
    fs::write(&runner_path, fake_elf).unwrap();

    let opts = BundleOptions {
        title: "Demo Bundle".into(),
        initial_speed: -2.0,
        loop_playback: true,
        filter_enabled: false,
    };
    export_standalone_binary(&runner_path, &th6, Some(b"RUNS-DUMMY"), &opts, &bundled_1).unwrap();
    let b1_bytes = fs::read(&bundled_1).unwrap();
    let parsed = unpack_from_bytes(&b1_bytes).unwrap().expect("expected THBIN006 bundle");
    assert!(!parsed.raw_appended);
    assert_eq!(parsed.th6, th6);
    assert_eq!(parsed.runs.as_deref(), Some(&b"RUNS-DUMMY"[..]));
    assert_eq!(parsed.options, opts);

    // Flipping one byte inside payload must fail CRC32C
    let mut corrupted = b1_bytes.clone();
    corrupted[fake_elf.len() + 10] ^= 0x55;
    assert_eq!(unpack_from_bytes(&corrupted).unwrap_err(), th::Error::Corrupt);

    // Re-exporting using an already-bundled executable as `--runner` strips the old bundle!
    let opts2 = BundleOptions { title: "Second".into(), filter_enabled: true, ..BundleOptions::default() };
    export_standalone_binary(&bundled_1, &th6, None, &opts2, &bundled_2).unwrap();
    let b2_bytes = fs::read(&bundled_2).unwrap();
    assert_eq!(
        b2_bytes.len(),
        fake_elf.len() + pack_bundle_trailer(&th6, None, &opts2).unwrap().len()
    );

    // 2. Raw concatenation (`cat runner sample.th6 > raw_demo`)
    let mut raw_concat = fake_elf.to_vec();
    raw_concat.extend_from_slice(&th6);
    let raw_parsed = unpack_from_bytes(&raw_concat).unwrap().expect("expected raw appended .th6");
    assert!(raw_parsed.raw_appended);
    assert_eq!(raw_parsed.th6, th6);
}

#[test]
fn native_player_shuttle_fixed_screen_and_in_memory_log_filter() {
    let th6_path = temp_path("player.th6");
    let th6 = build_multipane_th6(&th6_path);
    let fake_runner = b"\x7fELF-mock-runner";
    let mut raw_bundle = fake_runner.to_vec();
    raw_bundle.extend_from_slice(&th6);
    let payload = unpack_from_bytes(&raw_bundle).unwrap().unwrap();

    // Verify `--no-filter` bundle disables filter at runtime
    let mut no_filt_payload = payload.clone();
    no_filt_payload.options.filter_enabled = false;
    let mut p_nofilt = NativePlayer::from_bundle(no_filt_payload, None).unwrap();
    assert!(!p_nofilt.is_filter_available());
    assert!(!p_nofilt.open_filter(None).unwrap());

    // Open full player from in-memory bundle (no files on disk required!)
    let mut player = NativePlayer::from_bundle(
        payload,
        Some(PlayerConfig { autoplay: false, ..PlayerConfig::default() }),
    )
    .unwrap();
    player.seek_ns(player.end_ns()).unwrap();
    let end_lines = player.plain_lines();
    assert!(end_lines[0].starts_with("HEADER FIXED"));
    assert!(end_lines[7].starts_with("> FOOTER PROMPT"));
    assert!(end_lines[1].contains("L-13"));
    assert!(end_lines[1].contains("R-26"));

    // No pointer location creates a separate timeline inside a fixed screen.
    for (row,col) in [(3,4),(3,28),(7,0)] {
        assert!(!player.handle_wheel(row,col,4).unwrap());
        assert_eq!(player.plain_lines(),end_lines);
        assert!(!player.handle_wheel(row,col,-4).unwrap());
        assert_eq!(player.plain_lines(),end_lines);
    }

    // Reverse shuttle playback (`r` + `Space` + `tick`) rewinds toward origin
    player.handle_key(PlayerKey::Char('r')).unwrap();
    assert!(player.speed() < 0.0);
    player.handle_key(PlayerKey::Char(' ')).unwrap();
    player.tick(4 * BEAT_NS).unwrap();
    assert!(player.position_ns() < player.end_ns());
    player.handle_key(PlayerKey::Char(' ')).unwrap(); // pause

    // Embedded log filter over in-memory .th6 (when compiled with default `log-filter` feature)
    if cfg!(feature = "log-filter") {
        assert!(player.is_filter_available());
        assert_eq!(player.handle_key(PlayerKey::Char('f')).unwrap(), PlayerAction::Redraw);
        assert!(player.is_filter_open());
        for ch in "fatal".chars() {
            player.handle_key(PlayerKey::Char(ch)).unwrap();
        }
        fn wait_ready(player: &mut NativePlayer) {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut pfd = libc::pollfd {
                fd: player.filter_fd().unwrap(),
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                let mut r = th::rec::native_player::StateAnsiRenderer::default();
                let bytes = player.render_ansi(20, 80, &mut r).unwrap();
                let ansi = String::from_utf8_lossy(&bytes);
                if ansi.contains("[Ready]") {
                    return;
                }
                let left = deadline.saturating_duration_since(Instant::now()).as_millis();
                // SAFETY: pfd remains valid and uniquely borrowed for this call.
                let signaled = unsafe { libc::poll(&mut pfd, 1, left as i32) };
                assert!(signaled > 0, "filter timed out: {ansi}");
                player.poll_filter();
            }
        }
        wait_ready(&mut player);
        // Exclude the first "worker retry noise" match, then jump to the remaining hit.
        player.handle_key(PlayerKey::Home).unwrap();
        wait_ready(&mut player);
        player.handle_key(PlayerKey::Insert).unwrap();
        wait_ready(&mut player);
        player.handle_key(PlayerKey::Enter).unwrap();
        assert!(!player.is_filter_open());
        let landed = player.plain_lines().join("\n");
        assert!(
            landed.contains("L-04 fatal checksum"),
            "expected word-profile exclusion + Enter to land on 'L-04 fatal checksum', got:\n{landed}"
        );
    }
}

#[test]
fn cli_rec_inspect_and_standalone_executable_binaries_run_end_to_end() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let build = Command::new("cargo")
        .args(["build", "--locked", "--example", "th", "--manifest-path"])
        .arg(&manifest)
        .output()
        .unwrap();
    assert!(build.status.success(), "cargo build --example th failed: {}", String::from_utf8_lossy(&build.stderr));

    // Locate compiled `examples/th` binary in workspace or crate target dir
    let th_bin = [
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/examples/th"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/th"),
    ]
    .into_iter()
    .find(|p| p.exists())
    .expect("compiled examples/th binary");

    let rec_file = temp_path("cli_rec.th6");
    let bin_trailer = temp_path("standalone_trailer_demo");
    let bin_raw = temp_path("standalone_raw_cat_demo");

    // 1. Record a real PTY command via `th rec`
    let rec_out = Command::new(&th_bin)
        .stdin(std::process::Stdio::null())
        .args(["rec", "-q", "--overwrite", "--size", "60x12", "-c", "printf 'STANDALONE-FORMAT6-OK\\n'"])
        .arg(&rec_file)
        .output()
        .unwrap();
    assert!(rec_out.status.success(), "th rec failed: {}", String::from_utf8_lossy(&rec_out.stderr));
    assert!(rec_file.exists());

    // 2. Inspect Format 6 recording via `th inspect --json`
    let insp_out = Command::new(&th_bin)
        .args(["inspect", "--json"])
        .arg(&rec_file)
        .output()
        .unwrap();
    assert!(insp_out.status.success());
    let insp_json = String::from_utf8_lossy(&insp_out.stdout);
    assert!(insp_json.contains("\"chunks\":1"), "unexpected inspect json: {insp_json}");

    // 3. Export standalone executable via `th export --binary --no-filter` and execute it directly!
    let exp_out = Command::new(&th_bin)
        .args(["export", "--binary", "--no-filter", "-o"])
        .arg(&bin_trailer)
        .arg(&rec_file)
        .output()
        .unwrap();
    assert!(exp_out.status.success(), "th export --binary failed: {}", String::from_utf8_lossy(&exp_out.stderr));

    let run_trailer = Command::new(&bin_trailer).arg("--cat").output().unwrap();
    assert!(run_trailer.status.success(), "standalone THBIN006 binary failed: {}", String::from_utf8_lossy(&run_trailer.stderr));
    assert!(
        String::from_utf8_lossy(&run_trailer.stdout).contains("STANDALONE-FORMAT6-OK"),
        "unexpected THBIN006 output: {}",
        String::from_utf8_lossy(&run_trailer.stdout)
    );

    // 4. Literally append `.th6` bytes onto the `th` binary (`cat th rec.th6 > bin_raw`) and execute it!
    let mut raw_bytes = fs::read(&th_bin).unwrap();
    raw_bytes.extend_from_slice(&fs::read(&rec_file).unwrap());
    fs::write(&bin_raw, &raw_bytes).unwrap();
    fs::set_permissions(&bin_raw, fs::Permissions::from_mode(0o755)).unwrap();

    let run_raw = Command::new(&bin_raw).arg("--cat").output().unwrap();
    assert!(run_raw.status.success(), "raw-appended binary failed: {}", String::from_utf8_lossy(&run_raw.stderr));
    assert!(
        String::from_utf8_lossy(&run_raw.stdout).contains("STANDALONE-FORMAT6-OK"),
        "unexpected raw-appended binary output: {}",
        String::from_utf8_lossy(&run_raw.stdout)
    );

    #[cfg(target_os = "linux")]
    {
        // Replace just the private copy, simulating a rebuild during recording.
        // Export must still embed the executable that started this session.
        let copy = temp_path("th");
        let output = temp_path("replaced.th6");
        let demo = temp_path("demo");
        fs::copy(&th_bin, &copy).unwrap();
        let rec = Command::new(&copy)
            .stdin(std::process::Stdio::null())
            .args(["rec", "-q", "--binary"]).arg(&demo).arg(&output)
            .args(["--", "/bin/sh", "-c", r#"rm -- "$1" && printf REPLACED-OK"#, "sh"])
            .arg(&copy)
            .output().unwrap();
        assert!(rec.status.success(), "{}", String::from_utf8_lossy(&rec.stderr));
        assert!(!copy.exists());
        let replay = Command::new(&demo).arg("--cat").output().unwrap();
        assert!(replay.status.success());
        assert!(String::from_utf8_lossy(&replay.stdout).contains("REPLACED-OK"));
        fs::remove_file(output).unwrap();
        fs::remove_file(demo).unwrap();
    }

    // 5. Live `th rec --stream` + `th attach --readonly --cat --save` end-to-end!
    let sock = temp_path("cli_live.sock");
    let stream_rec = temp_path("cli_stream_host.th6");
    let stream_saved = temp_path("cli_stream_client_saved.th6");
    let mut host_proc = Command::new(&th_bin)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .args([
            "rec", "--overwrite", "--size", "60x10", "--stream",
        ])
        .arg(&sock)
        .args(["-c", "sleep 0.3; printf 'LIVE-CLI-ATTACH-SAVED-OK\\n'; sleep 0.7"])
        .arg(&stream_rec)
        .spawn()
        .unwrap();
    let mut heading = String::new();
    let mut log = std::io::BufReader::new(host_proc.stderr.take().unwrap());
    std::io::BufRead::read_line(&mut log, &mut heading).unwrap();
    assert!(heading.contains("streaming live on"), "unexpected host banner {heading}");
    host_proc.stderr = Some(log.into_inner());
    assert!(sock.exists(), "th rec --stream did not create Unix socket");

    let attach_out = Command::new(&th_bin)
        .stdin(std::process::Stdio::null())
        .args(["attach", "--readonly", "--cat", "--save"])
        .arg(&stream_saved)
        .arg(&sock)
        .output()
        .unwrap();
    let host_out = host_proc.wait_with_output().unwrap();
    assert!(
        host_out.status.success(),
        "th rec --stream failed ({:?}): {}",
        host_out.status,
        String::from_utf8_lossy(&host_out.stderr)
    );
    assert!(attach_out.status.success(), "th attach failed: {}", String::from_utf8_lossy(&attach_out.stderr));
    assert!(
        String::from_utf8_lossy(&attach_out.stdout).contains("LIVE-CLI-ATTACH-SAVED-OK"),
        "th attach --cat missed live output: {}",
        String::from_utf8_lossy(&attach_out.stdout)
    );
    // Verify the client-side `--save` .th6 recording plays back the session independently!
    let replay_saved = Command::new(&th_bin)
        .args(["play", "--cat"])
        .arg(&stream_saved)
        .output()
        .unwrap();
    assert!(replay_saved.status.success(), "saved client .th6 failed playback: {}", String::from_utf8_lossy(&replay_saved.stderr));
    assert!(
        String::from_utf8_lossy(&replay_saved.stdout).contains("LIVE-CLI-ATTACH-SAVED-OK"),
        "saved client .th6 missing expected text: {}",
        String::from_utf8_lossy(&replay_saved.stdout)
    );

    let _ = fs::remove_file(&rec_file);
    let _ = fs::remove_file(&bin_trailer);
    let _ = fs::remove_file(&bin_raw);
    let _ = fs::remove_file(&stream_rec);
    let _ = fs::remove_file(&stream_saved);
}
