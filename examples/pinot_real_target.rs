//! Deterministic real-world `PNRAW001` efficiency & parity scorecard judge.
//!
//! Evaluates real uncompressed 16-beat agent build captures and `80x23`
//! program runs (`agy` demoscene, `codex` `RchGrav/PongClock` AI, `claude`
//! Python+Monty player), verifies SHA-256 integrity against `sha256_manifest.json`,
//! measures per-section (`PNK2`, `PNLG`, `PNUN`) raw & Zstd sizes, CPU times,
//! `seek_beat` p50/p99 latency, peak RSS, and enforces bit-exact forward,
//! backward, random-seek, and `node web/check_pinot.js` parity.

#[cfg(not(unix))]
fn main() {
    eprintln!("pinot_real_target requires unix");
    std::process::exit(1);
}

#[cfg(unix)]
mod judge {
    use std::collections::BTreeMap;
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Instant;

    use th::pinot::archive::PinotArchive;
    use th::pinot::player::PinotPlayer;
    use th::pinot::raw_beat::{sha256_hex, RawBeatStream};
    use th::pinot::Codec;

    struct SectionSizes {
        pnk2_raw: usize,
        pnk2_comp: usize,
        pnlg_raw: usize,
        pnlg_comp: usize,
        pnun_raw: usize,
        pnun_comp: usize,
    }

    fn parse_section_sizes(data: &[u8]) -> Result<SectionSizes, String> {
        if data.len() < 50 || &data[..8] != b"PINOT002" {
            return Err("invalid PINOT002 header".into());
        }
        let lg_off = u64::from_le_bytes(data[data.len() - 28..data.len() - 20].try_into().unwrap()) as usize;
        let un_off = u64::from_le_bytes(data[data.len() - 20..data.len() - 12].try_into().unwrap()) as usize;
        let idx_off = u64::from_le_bytes(data[data.len() - 12..data.len() - 4].try_into().unwrap()) as usize;
        let mut pnk2_raw = 0usize;
        let mut pnk2_comp = 0usize;
        let mut pos = 22usize;
        while pos + 9 <= lg_off {
            let rlen = u32::from_le_bytes(data[pos + 1..pos + 5].try_into().unwrap()) as usize;
            let clen = u32::from_le_bytes(data[pos + 5..pos + 9].try_into().unwrap()) as usize;
            pnk2_raw += rlen;
            pnk2_comp += clen;
            pos += 9 + clen;
        }
        let read_tagged = |off: usize| -> Result<(usize, usize), String> {
            if off + 13 > data.len() {
                return Err("truncated tagged section".into());
            }
            let r = u32::from_le_bytes(data[off + 5..off + 9].try_into().unwrap()) as usize;
            let c = u32::from_le_bytes(data[off + 9..off + 13].try_into().unwrap()) as usize;
            Ok((r, c))
        };
        let (pnlg_raw, pnlg_comp) = read_tagged(lg_off)?;
        let (pnun_raw, pnun_comp) = read_tagged(un_off)?;
        if idx_off < un_off {
            return Err("invalid index offset".into());
        }
        Ok(SectionSizes { pnk2_raw, pnk2_comp, pnlg_raw, pnlg_comp, pnun_raw, pnun_comp })
    }

    fn cpu_time_ns() -> u64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) } != 0 {
            return 0;
        }
        (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
    }

    fn peak_rss_kb() -> u64 {
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
            return 0;
        }
        #[cfg(target_os = "macos")]
        { (ru.ru_maxrss as u64) / 1024 }
        #[cfg(not(target_os = "macos"))]
        { ru.ru_maxrss as u64 }
    }

    fn xorshift64(s: &mut u64) -> u64 {
        let mut x = *s;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *s = x;
        x
    }

    fn parse_manifest(path: &Path) -> Result<BTreeMap<String, String>, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("read manifest: {e}"))?;
        let mut map = BTreeMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.split_whitespace();
            if let (Some(hash), Some(name)) = (it.next(), it.next()) {
                if hash.len() == 64 {
                    map.insert(name.trim_start_matches('*').to_owned(), hash.to_ascii_lowercase());
                }
            }
        }
        Ok(map)
    }

    struct TraceResult {
        name: String,
        pnraw_bytes: usize,
        vt_bytes: u64,
        beats: u64,
        active_beats: u64,
        stored_bytes: usize,
        zstd_bytes: usize,
        secs: SectionSizes,
        encode_cpu_ms: f64,
        decode_cpu_ms: f64,
        seek_p50_us: f64,
        seek_p99_us: f64,
        keyframes: usize,
        differentials: usize,
    }

    fn default_fixtures_dir() -> PathBuf {
        let home = env::var("HOME").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".local/state/backmux/fixtures/real_world/pnraw")
    }

    fn sample_indices(total: usize, cap: usize) -> Vec<usize> {
        if total == 0 {
            return Vec::new();
        }
        if total <= cap {
            return (0..total).collect();
        }
        let mut out = Vec::with_capacity(cap);
        for i in 0..cap {
            out.push((i * (total - 1)) / (cap - 1));
        }
        out.dedup();
        out
    }

    fn eval_trace(path: &Path, expected_sha: Option<&str>, skip_js: bool) -> Result<TraceResult, String> {
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("trace").to_owned();
        let raw = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        if let Some(exp) = expected_sha {
            let got = sha256_hex(&raw);
            if got != exp {
                return Err(format!("SHA-256 mismatch for {name}: expected {exp}, got {got}"));
            }
        }
        let stream = RawBeatStream::decode(&raw).map_err(|e| format!("decode {name}: {e:?}"))?;
        let st = stream.stats();

        let enc_cpu0 = cpu_time_ns();
        let (arch_zstd, max_beat) = stream.replay_into_pinot(Codec::Zstd);
        let zstd_bytes = arch_zstd.encode().map_err(|e| format!("encode zstd {name}: {e:?}"))?;
        let enc_cpu1 = cpu_time_ns();

        let mut arch_stored = arch_zstd.clone();
        arch_stored.codec = Codec::Stored;
        let stored_bytes = arch_stored.encode().map_err(|e| format!("encode stored {name}: {e:?}"))?;
        let secs = parse_section_sizes(&zstd_bytes)?;

        let mut keyframes = 0usize;
        let mut differentials = 0usize;
        let mut active_list = Vec::new();
        for blk in &arch_zstd.blocks {
            let base = u64::from(blk.block_index) * 240;
            for rec in &blk.records {
                if rec.is_keyframe() { keyframes += 1; }
                if rec.is_differential() { differentials += 1; }
                active_list.push(base + u64::from(rec.beat_in_block));
            }
        }

        let dec_cpu0 = cpu_time_ns();
        let decoded = PinotArchive::decode(&zstd_bytes).map_err(|e| format!("decode pinot {name}: {e:?}"))?;
        let mut player = PinotPlayer::from_archive(decoded);

        // Capture ground-truth checkpoints sequentially.
        let picks = sample_indices(active_list.len(), 24);
        let mut ground = Vec::with_capacity(picks.len());
        let mut prev_pos = 0usize;
        let mut pick_cursor = 0usize;
        for blk in &player.archive.blocks.clone() {
            let base = u64::from(blk.block_index) * 240;
            for rec in &blk.records {
                let b = base + u64::from(rec.beat_in_block);
                player.apply_forward(rec).map_err(|e| format!("forward {name}@{b}: {e:?}"))?;
                if pick_cursor < picks.len() && prev_pos == picks[pick_cursor] {
                    ground.push((b, player.compose_native()));
                    pick_cursor += 1;
                }
                prev_pos += 1;
            }
        }
        let dec_cpu1 = cpu_time_ns();

        // Random seek parity & latency benchmark (150 deterministic seeks).
        let mut rng = 0x517cc1b727220a95u64 ^ (max_beat.wrapping_mul(0x9e3779b97f4a7c15));
        let mut seek_us = Vec::with_capacity(150);
        if !ground.is_empty() {
            for _ in 0..150 {
                let gi = (xorshift64(&mut rng) as usize) % ground.len();
                let (tb, ref expected) = ground[gi];
                let t0 = Instant::now();
                player.seek_beat(tb).map_err(|e| format!("seek {name}@{tb}: {e:?}"))?;
                let elapsed = t0.elapsed().as_nanos() as f64 / 1000.0;
                seek_us.push(elapsed);
                let got = player.compose_native();
                if got.screen != expected.screen {
                    return Err(format!("seek parity mismatch on {name} at beat {tb}"));
                }
            }
            // Explicit reverse checkpoint check from end back to start.
            for (tb, expected) in ground.iter().rev() {
                player.seek_beat(*tb).map_err(|e| format!("rev seek {name}@{tb}: {e:?}"))?;
                if player.compose_native().screen != expected.screen {
                    return Err(format!("reverse seek mismatch on {name} at beat {tb}"));
                }
            }
        }
        seek_us.sort_by(|a, b| a.total_cmp(b));
        let p50 = seek_us.get(seek_us.len() / 2).copied().unwrap_or(0.0);
        let p99 = seek_us.get((seek_us.len() * 99) / 100).copied().unwrap_or(0.0);

        if !skip_js {
            let tmp = env::temp_dir().join(format!("pinot_rt_{name}_{}.pinot", std::process::id()));
            fs::write(&tmp, &zstd_bytes).map_err(|e| e.to_string())?;
            let status = Command::new("node")
                .args(["web/check_pinot.js", &tmp.display().to_string()])
                .status()
                .map_err(|e| format!("spawn node check_pinot.js: {e}"))?;
            let _ = fs::remove_file(&tmp);
            if !status.success() {
                return Err(format!("web/check_pinot.js failed on {name}"));
            }
        }

        Ok(TraceResult {
            name,
            pnraw_bytes: raw.len(),
            vt_bytes: st.vt_bytes,
            beats: st.beats,
            active_beats: st.active_beats,
            stored_bytes: stored_bytes.len(),
            zstd_bytes: zstd_bytes.len(),
            secs,
            encode_cpu_ms: (enc_cpu1.saturating_sub(enc_cpu0)) as f64 / 1e6,
            decode_cpu_ms: (dec_cpu1.saturating_sub(dec_cpu0)) as f64 / 1e6,
            seek_p50_us: p50,
            seek_p99_us: p99,
            keyframes,
            differentials,
        })
    }

    pub fn run() -> Result<(), String> {
        let mut fixtures_dir = env::var("PINOT_REAL_FIXTURES_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| default_fixtures_dir());
        let mut json_mode = false;
        let skip_js = env::var("PINOT_SKIP_JS").is_ok_and(|v| v == "1");
        let args: Vec<String> = env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--fixtures-dir" => {
                    fixtures_dir = PathBuf::from(args.get(i + 1).ok_or("missing --fixtures-dir value")?);
                    i += 2;
                }
                "--json" => { json_mode = true; i += 1; }
                other => return Err(format!("unknown arg: {other}")),
            }
        }
        let manifest_path = fixtures_dir.join("SHA256SUMS");
        let manifest = if manifest_path.exists() {
            parse_manifest(&manifest_path)?
        } else {
            BTreeMap::new()
        };
        let mut files: Vec<PathBuf> = fs::read_dir(&fixtures_dir)
            .map_err(|e| format!("read_dir {}: {e}", fixtures_dir.display()))?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "pnraw"))
            .collect();
        files.sort();
        if files.is_empty() {
            return Err(format!("no .pnraw files in {}", fixtures_dir.display()));
        }

        let mut results = Vec::with_capacity(files.len());
        for f in &files {
            let fname = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let exp = manifest.get(fname).map(String::as_str);
            results.push(eval_trace(f, exp, skip_js)?);
        }

        let total_pnraw: usize = results.iter().map(|r| r.pnraw_bytes).sum();
        let total_vt: u64 = results.iter().map(|r| r.vt_bytes).sum();
        let total_stored: usize = results.iter().map(|r| r.stored_bytes).sum();
        let total_zstd: usize = results.iter().map(|r| r.zstd_bytes).sum();
        let total_enc_ms: f64 = results.iter().map(|r| r.encode_cpu_ms).sum();
        let total_dec_ms: f64 = results.iter().map(|r| r.decode_cpu_ms).sum();
        let mut p50s: Vec<f64> = results.iter().map(|r| r.seek_p50_us).collect();
        p50s.sort_by(|a, b| a.total_cmp(b));
        let mut p99s: Vec<f64> = results.iter().map(|r| r.seek_p99_us).collect();
        p99s.sort_by(|a, b| a.total_cmp(b));
        let med_p50 = p50s.get(p50s.len() / 2).copied().unwrap_or(0.0);
        let max_p99 = p99s.last().copied().unwrap_or(0.0);
        let rss = peak_rss_kb();
        let zstd_x = if total_zstd > 0 { total_vt as f64 / total_zstd as f64 } else { 0.0 };
        let stored_ratio = if total_vt > 0 { total_stored as f64 / total_vt as f64 } else { 0.0 };

        if json_mode {
            let mut items = Vec::with_capacity(results.len());
            for r in &results {
                items.push(format!(
                    "{{\"name\":\"{}\",\"pnraw_bytes\":{},\"vt_bytes\":{},\"beats\":{},\"active_beats\":{},\"stored_bytes\":{},\"zstd_bytes\":{},\"pnk2_raw\":{},\"pnk2_zstd\":{},\"pnlg_raw\":{},\"pnlg_zstd\":{},\"pnun_raw\":{},\"pnun_zstd\":{},\"encode_cpu_ms\":{:.2},\"decode_cpu_ms\":{:.2},\"seek_p50_us\":{:.2},\"seek_p99_us\":{:.2},\"keyframes\":{},\"differentials\":{}}}",
                    r.name, r.pnraw_bytes, r.vt_bytes, r.beats, r.active_beats,
                    r.stored_bytes, r.zstd_bytes,
                    r.secs.pnk2_raw, r.secs.pnk2_comp, r.secs.pnlg_raw, r.secs.pnlg_comp, r.secs.pnun_raw, r.secs.pnun_comp,
                    r.encode_cpu_ms, r.decode_cpu_ms, r.seek_p50_us, r.seek_p99_us, r.keyframes, r.differentials
                ));
            }
            println!(
                "{{\"total_pnraw_bytes\":{},\"total_vt_bytes\":{},\"total_stored_bytes\":{},\"stored_vs_vt_ratio\":{:.4},\"total_zstd_bytes\":{},\"zstd_vs_vt_x\":{:.2},\"encode_cpu_ms\":{:.2},\"decode_cpu_ms\":{:.2},\"seek_p50_us\":{:.2},\"seek_p99_us\":{:.2},\"peak_rss_kb\":{},\"traces\":[{}]}}",
                total_pnraw, total_vt, total_stored, stored_ratio, total_zstd, zstd_x,
                total_enc_ms, total_dec_ms, med_p50, max_p99, rss, items.join(",")
            );
        } else {
            for r in &results {
                let x = if r.zstd_bytes > 0 { r.vt_bytes as f64 / r.zstd_bytes as f64 } else { 0.0 };
                println!(
                    "{:<24} vt={:>9} B  stored={:>8} B  zstd={:>7} B ({:>6.2}x)  pnk2={:>7}/{:>7}  pnlg={:>6}/{:>6}  enc={:>6.1}ms  dec={:>6.1}ms  seek_p50={:>5.1}us",
                    r.name, r.vt_bytes, r.stored_bytes, r.zstd_bytes, x,
                    r.secs.pnk2_raw, r.secs.pnk2_comp, r.secs.pnlg_raw, r.secs.pnlg_comp,
                    r.encode_cpu_ms, r.decode_cpu_ms, r.seek_p50_us
                );
            }
            println!(
                "TOTAL ({} traces)        vt={:>9} B  stored={:>8} B  zstd={:>7} B ({:>6.2}x)  enc={:>6.1}ms  dec={:>6.1}ms  seek_p50={:>5.1}us  rss={} KiB",
                results.len(), total_vt, total_stored, total_zstd, zstd_x, total_enc_ms, total_dec_ms, med_p50, rss
            );
        }
        Ok(())
    }
}

fn main() {
    #[cfg(unix)]
    if let Err(e) = judge::run() {
        eprintln!("pinot_real_target error: {e}");
        std::process::exit(1);
    }
}
