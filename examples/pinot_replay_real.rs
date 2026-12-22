//! Replay a Format 6 (`.html` or `.th6`) recording through `PinotVt` + `PinotRecorder`
//! (`PINOT002` Quad-Stream Split-Plane v2.0), verify screen parity & random-access seeking,
//! and benchmark Stored vs Zstd levels (L3 / L6 / L9 / L12 / L15).
//!
//! Usage:
//!   cargo run --release --example pinot_replay_real -- [INPUT.html|.th6] [--out-pinot FILE] [--out-html FILE]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use th::pinot::archive::PinotArchive;
use th::pinot::export::export_html;
use th::pinot::glyphs::GlyphTable;
use th::pinot::layers::L_GLYPH;
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::vt::PinotVt;
use th::pinot::{Codec, BEAT_NS, BLOCK_BEATS};
use th::rec::replay::{extract_replay, LoadedRecording, OwnedCell, ReplayEvent};

const DEFAULT_INPUT: &str = "/Users/rich/backmux/real.html";

struct ReplayStats {
    vt_bytes: usize,
    max_beat: u64,
    committed_beats: usize,
    resizes: Vec<(u64, u16, u16)>,
    snapshots: Vec<(u64, u16, u16, bool, Vec<String>)>,
}

#[derive(Clone, Default)]
struct RefScreen {
    rows: u16,
    cols: u16,
    cells: Vec<String>,
}

impl RefScreen {
    fn new(rows: u16, cols: u16) -> Self {
        Self { rows, cols, cells: vec![String::new(); usize::from(rows) * usize::from(cols)] }
    }

    fn set_cell(&mut self, r: u16, c: u16, text: &str) {
        if r < self.rows && c < self.cols {
            let idx = usize::from(r) * usize::from(self.cols) + usize::from(c);
            self.cells[idx].clear();
            self.cells[idx].push_str(text);
        }
    }

    fn scroll(&mut self, top: u16, bot: u16, k: i32) {
        if k == 0 || top > bot || bot >= self.rows { return; }
        let (cols, span) = (usize::from(self.cols), usize::from(bot - top + 1));
        let shift = (k.unsigned_abs() as usize).min(span);
        if k > 0 {
            for r in usize::from(top)..=(usize::from(bot) - shift) {
                for c in 0..cols { self.cells[r * cols + c] = std::mem::take(&mut self.cells[(r + shift) * cols + c]); }
            }
            for r in (usize::from(bot) + 1 - shift)..=usize::from(bot) {
                for c in 0..cols { self.cells[r * cols + c].clear(); }
            }
        } else {
            for r in (usize::from(top) + shift..=usize::from(bot)).rev() {
                for c in 0..cols { self.cells[r * cols + c] = std::mem::take(&mut self.cells[(r - shift) * cols + c]); }
            }
            for r in usize::from(top)..(usize::from(top) + shift) {
                for c in 0..cols { self.cells[r * cols + c].clear(); }
            }
        }
    }

    fn dump_trimmed(&self) -> Vec<String> {
        let cols = usize::from(self.cols);
        (0..usize::from(self.rows)).map(|r| {
            let mut line = String::with_capacity(cols);
            for c in 0..cols {
                let t = &self.cells[r * cols + c];
                if t.is_empty() { line.push(' '); } else { line.push_str(t); }
            }
            line.trim_end().to_string()
        }).collect()
    }
}

struct AnsiEmitter {
    buf: Vec<u8>,
    rows: u16,
    cols: u16,
    margin_top: u16,
    margin_bot: u16,
    cur_row: Option<u16>,
    cur_col: Option<u16>,
    fg: u32,
    bg: u32,
    attr_bits: u32,
    ul_color: u32,
    total_bytes: usize,
}

impl AnsiEmitter {
    fn new(rows: u16, cols: u16) -> Self {
        Self { buf: Vec::with_capacity(4096), rows, cols, margin_top: 0, margin_bot: rows.saturating_sub(1), cur_row: Some(0), cur_col: Some(0), fg: 0, bg: 0, attr_bits: 0, ul_color: 0, total_bytes: 0 }
    }
    fn push_bytes(&mut self, b: &[u8]) { self.buf.extend_from_slice(b); }
    fn push_fmt(&mut self, s: &str) { self.buf.extend_from_slice(s.as_bytes()); }
    fn flush(&mut self, vt: &mut PinotVt, rec: &mut PinotRecorder) {
        if !self.buf.is_empty() { self.total_bytes += self.buf.len(); vt.feed(rec, &self.buf); self.buf.clear(); }
    }

    fn move_cursor(&mut self, row: u16, col: u16, tmp: &mut String) {
        if self.cur_row == Some(row) && self.cur_col == Some(col) {
            return;
        }
        let full_margins = self.margin_top == 0 && self.margin_bot + 1 >= self.rows;
        if full_margins && col == 0 && self.cur_row.is_some_and(|r| r + 1 == row) {
            self.push_bytes(b"\r\n");
        } else {
            tmp.clear();
            let _ = write!(tmp, "\x1b[{};{}H", row + 1, col + 1);
            self.push_fmt(tmp);
        }
        self.cur_row = Some(row);
        self.cur_col = Some(col);
    }

    fn set_sgr(&mut self, c: &OwnedCell, tmp: &mut String) {
        let ab = c.attr & 0x07ff;
        if c.fg == self.fg && c.bg == self.bg && ab == self.attr_bits && c.underline_color == self.ul_color {
            return;
        }
        tmp.clear();
        tmp.push_str("\x1b[0");
        if (ab & 1) != 0 { tmp.push_str(";1"); }
        if (ab & 2) != 0 { tmp.push_str(";2"); }
        if (ab & 4) != 0 { tmp.push_str(";3"); }
        if (ab & 8) != 0 { tmp.push_str(";5"); }
        if (ab & 16) != 0 { tmp.push_str(";7"); }
        if (ab & 32) != 0 { tmp.push_str(";8"); }
        if (ab & 64) != 0 { tmp.push_str(";9"); }
        match (ab >> 8) & 7 {
            1 => tmp.push_str(";4"),
            2 => tmp.push_str(";4:2"),
            3 => tmp.push_str(";4:3"),
            4 => tmp.push_str(";4:4"),
            5 => tmp.push_str(";4:5"),
            _ => {}
        }
        if (1..=256).contains(&c.fg) {
            let _ = write!(tmp, ";38;5;{}", c.fg - 1);
        }
        if (1..=256).contains(&c.bg) {
            let _ = write!(tmp, ";48;5;{}", c.bg - 1);
        }
        if (1..=256).contains(&c.underline_color) {
            let _ = write!(tmp, ";58;5;{}", c.underline_color - 1);
        }
        tmp.push('m');
        self.push_fmt(tmp);
        self.fg = c.fg;
        self.bg = c.bg;
        self.attr_bits = ab;
        self.ul_color = c.underline_color;
    }

    fn reset_after_resize(&mut self, rows: u16, cols: u16) {
        self.rows = rows;
        self.cols = cols;
        self.margin_top = 0;
        self.margin_bot = rows.saturating_sub(1);
        self.cur_row = None;
        self.cur_col = None;
    }
}

fn event_time(ev: &ReplayEvent) -> Option<u64> {
    match ev {
        ReplayEvent::Write { now_ns, .. }
        | ReplayEvent::Cursor { now_ns, .. }
        | ReplayEvent::CursorFlags { now_ns, .. }
        | ReplayEvent::Scroll { now_ns, .. }
        | ReplayEvent::Resize { now_ns, .. }
        | ReplayEvent::Screen { now_ns, .. }
        | ReplayEvent::Extra { now_ns, .. }
        | ReplayEvent::Bell { now_ns } => Some(*now_ns),
        ReplayEvent::BeginChange | ReplayEvent::EndChange => None,
    }
}

fn dump_composed(screen: &th::pinot::layers::Screen, glyphs: &GlyphTable) -> Vec<String> {
    let mut out = Vec::with_capacity(usize::from(screen.rows));
    for r in 0..screen.rows {
        let mut line = String::with_capacity(usize::from(screen.cols));
        for c in 0..screen.cols {
            let cell = screen.get_cell(r, c);
            if (cell[3] & th::pinot::color::attr::WIDE_TRAIL) != 0 {
                continue;
            }
            let gid = cell[L_GLYPH];
            if gid == 0 {
                line.push(' ');
            } else {
                line.push_str(glyphs.resolve(gid));
            }
        }
        out.push(line.trim_end().to_string());
    }
    out
}

fn replay_events_to_pinot(loaded: &LoadedRecording, codec: Codec, sample_every: u64) -> (PinotArchive, ReplayStats) {
    let mut rec = PinotRecorder::new(loaded.init_rows, loaded.init_cols, codec);
    let mut vt = PinotVt::new(loaded.init_rows, loaded.init_cols);
    let mut em = AnsiEmitter::new(loaded.init_rows, loaded.init_cols);
    let mut tmp = String::with_capacity(64);

    let mut screens = [
        RefScreen::new(loaded.init_rows, loaded.init_cols),
        RefScreen::new(loaded.init_rows, loaded.init_cols),
    ];
    let mut active = 0usize;
    let mut cur_beat = 0u64;
    let mut in_sync = false;
    let mut committed_beats = 0usize;
    let mut resizes = Vec::new();
    let mut snapshots = Vec::new();
    let mut next_sample = 0u64;
    let mut saw_any = false;

    for ev in &loaded.events {
        if let Some(now_ns) = event_time(ev) {
            let beat = now_ns.saturating_sub(loaded.origin_ns) / BEAT_NS;
            if saw_any && beat > cur_beat && !in_sync {
                em.flush(&mut vt, &mut rec);
                if rec.commit_beat(cur_beat).is_some() {
                    committed_beats += 1;
                }
                if cur_beat >= next_sample {
                    let s = &screens[active];
                    snapshots.push((cur_beat, s.rows, s.cols, active != 0, s.dump_trimmed()));
                    next_sample = cur_beat.saturating_add(sample_every);
                }
                cur_beat = beat;
            } else if !saw_any {
                cur_beat = beat;
                saw_any = true;
            }
        }

        match ev {
            ReplayEvent::BeginChange => {
                in_sync = true;
                em.push_bytes(b"\x1b[?2026h");
            }
            ReplayEvent::EndChange => {
                em.push_bytes(b"\x1b[?2026l");
                in_sync = false;
            }
            ReplayEvent::Resize { rows, cols, .. } => {
                em.flush(&mut vt, &mut rec);
                vt.on_resize(&mut rec, *rows, *cols);
                em.reset_after_resize(*rows, *cols);
                screens[0] = RefScreen::new(*rows, *cols);
                screens[1] = RefScreen::new(*rows, *cols);
                resizes.push((cur_beat, *rows, *cols));
                // Capture snapshot right after resize settles.
                next_sample = cur_beat;
            }
            ReplayEvent::Screen { alternate, .. } => {
                em.push_bytes(if *alternate { b"\x1b[?1049h" } else { b"\x1b[?1049l" });
                em.cur_row = None;
                em.cur_col = None;
                active = usize::from(*alternate);
                if *alternate {
                    screens[1] = RefScreen::new(em.rows, em.cols);
                }
            }
            ReplayEvent::Scroll { top, bottom, k, .. } => {
                if *top != em.margin_top || *bottom != em.margin_bot {
                    tmp.clear();
                    if *top == 0 && *bottom + 1 >= em.rows {
                        tmp.push_str("\x1b[r");
                    } else {
                        let _ = write!(tmp, "\x1b[{};{}r", top + 1, bottom + 1);
                    }
                    em.push_fmt(&tmp);
                    em.margin_top = *top;
                    em.margin_bot = *bottom;
                }
                if *k > 0 {
                    tmp.clear();
                    let _ = write!(tmp, "\x1b[{}S", *k);
                    em.push_fmt(&tmp);
                } else if *k < 0 {
                    tmp.clear();
                    let _ = write!(tmp, "\x1b[{}T", -*k);
                    em.push_fmt(&tmp);
                }
                screens[active].scroll(*top, *bottom, *k);
            }
            ReplayEvent::Write { row, col, cells, .. } => {
                em.move_cursor(*row, *col, &mut tmp);
                let mut cpos = *col;
                let mut skip_trail = false;
                for c in cells {
                    let width = (c.attr >> 12) & 3;
                    if skip_trail && width == 0 && c.text.is_empty() {
                        skip_trail = false;
                        screens[active].set_cell(*row, cpos, "");
                        cpos = cpos.saturating_add(1);
                        continue;
                    }
                    skip_trail = width == 2;
                    em.set_sgr(c, &mut tmp);
                    if c.text.is_empty() {
                        em.push_bytes(b" ");
                        screens[active].set_cell(*row, cpos, " ");
                    } else if let Ok(s) = std::str::from_utf8(&c.text) {
                        em.push_fmt(s);
                        screens[active].set_cell(*row, cpos, s);
                    } else {
                        em.push_bytes(b" ");
                        screens[active].set_cell(*row, cpos, " ");
                    }
                    cpos = cpos.saturating_add(if width == 2 { 2 } else { 1 });
                }
                em.cur_row = Some(*row);
                em.cur_col = Some(cpos.min(em.cols));
            }
            ReplayEvent::Cursor { row, col, .. } => {
                em.move_cursor(*row, *col, &mut tmp);
            }
            ReplayEvent::CursorFlags { flags, .. } => {
                em.push_bytes(if (*flags & 1) != 0 { b"\x1b[?25h" } else { b"\x1b[?25l" });
            }
            ReplayEvent::Bell { .. } => em.push_bytes(b"\x07"),
            ReplayEvent::Extra { .. } => {}
        }
    }

    if in_sync {
        em.push_bytes(b"\x1b[?2026l");
    }
    em.flush(&mut vt, &mut rec);
    if rec.commit_beat(cur_beat).is_some() {
        committed_beats += 1;
    }
    let s = &screens[active];
    snapshots.push((cur_beat, s.rows, s.cols, active != 0, s.dump_trimmed()));

    let stats = ReplayStats {
        vt_bytes: em.total_bytes,
        max_beat: cur_beat,
        committed_beats,
        resizes,
        snapshots,
    };
    (rec.finish(), stats)
}

fn verify_parity(archive: &PinotArchive, snapshots: &[(u64, u16, u16, bool, Vec<String>)]) -> (usize, usize, Option<String>) {
    let mut player = PinotPlayer::from_archive(archive.clone());
    let mut exact = 0usize;
    let mut first_diff = None;
    for (beat, rows, cols, _alt, ref_rows) in snapshots {
        if player.seek_beat(*beat).is_err() {
            if first_diff.is_none() {
                first_diff = Some(format!("beat {beat}: seek_beat failed"));
            }
            continue;
        }
        let view = player.compose(*cols, *rows);
        let got_rows = dump_composed(&view.screen, &player.glyphs);
        if &got_rows == ref_rows {
            exact += 1;
        } else if first_diff.is_none() {
            for r in 0..ref_rows.len().min(got_rows.len()) {
                if ref_rows[r] != got_rows[r] {
                    first_diff = Some(format!(
                        "beat {beat} ({rows}x{cols}) row {r}:\n  ref: {:?}\n  got: {:?}",
                        ref_rows[r], got_rows[r]
                    ));
                    break;
                }
            }
        }
    }
    (exact, snapshots.len(), first_diff)
}

fn parse_args() -> (PathBuf, Option<PathBuf>, Option<PathBuf>) {
    let mut input = PathBuf::from(DEFAULT_INPUT);
    let mut out_pinot = None;
    let mut out_html = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--out-pinot" => out_pinot = args.next().map(PathBuf::from),
            "--out-html" => out_html = args.next().map(PathBuf::from),
            _ => input = PathBuf::from(a),
        }
    }
    (input, out_pinot, out_html)
}

fn section_breakdown(archive: &PinotArchive) -> (usize, usize, usize, usize) {
    let blocks_raw: usize = archive.blocks.iter().map(|b| b.encode().len()).sum();
    (blocks_raw, archive.logical.encode().len(), archive.undo.encode().len(), 8 + archive.blocks.len() * 20 + 28)
}

fn print_pnk2_breakdown(archive: &PinotArchive) {
    use th::pinot::block::BeatOp;
    let (mut kf_n, mut kf_b, mut an_n, mut an_dk, mut an_ps) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut sx_n, mut sx_b, mut sr_n, mut sr_b) = (0usize, 0usize, 0usize, 0usize);
    let (mut gl_n, mut gl_b, mut ga_b, mut lg_b, mut cur_n) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut tmp = Vec::with_capacity(256);
    for blk in &archive.blocks {
        for r in &blk.records {
            if let Some(kf) = &r.keyframe { kf_n += 1; kf_b += kf.spatial_snapshot.len(); }
            if let Some(an) = &r.differential { an_n += 1; an_dk += an.diff_from_kf.len(); an_ps += r.ops.iter().map(|o|match o {th::pinot::block::BeatOp::SpatialXor(v)=>v.len(),_=>0}).sum::<usize>(); }
            if let Some(g) = &r.glyphs { tmp.clear(); g.encode(&mut tmp); gl_n += 1; gl_b += tmp.len(); }
            for (_, t) in &r.glyph_adds { ga_b += t.len() + 2; }
            for op in &r.ops {
                match op {
                    BeatOp::SpatialXor(p) => { sx_n += 1; sx_b += p.len(); }
                    BeatOp::SpatialResize { kf_planes, .. } => { sr_n += 1; sr_b += kf_planes.len(); }
                    BeatOp::Cursor(_) => cur_n += 1,
                    other => { tmp.clear(); other.encode(&mut tmp); lg_b += tmp.len(); }
                }
            }
        }
    }
    println!(
        "PNK2 breakdown: keyframes={kf_n} ({kf_b} B)  differentials={an_n} (diff_kf={an_dk} B, prev_sp={an_ps} B)  \
spatial_xor={sx_n} ({sx_b} B)  spatial_resize={sr_n} ({sr_b} B)  glyph_tables={gl_n} ({gl_b} B, adds={ga_b} B)  \
logical_ops={lg_b} B  cursor_ops={cur_n}"
    );
}

fn main() {
    let (input, out_pinot, out_html) = parse_args();
    let t0 = Instant::now();
    let loaded = extract_replay(Path::new(&input)).unwrap_or_else(|e| {
        eprintln!("extract_replay({}) failed: {e:?}", input.display());
        std::process::exit(1);
    });
    let extract_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let dur_s = loaded.beat_timestamps.last().copied().unwrap_or(loaded.origin_ns).saturating_sub(loaded.origin_ns) as f64 / 1e9;
    println!("=== Format 6 Source: {} ===", input.display());
    println!("duration={dur_s:.3}s  init={}x{}  chunks={}  f6_comp={} B  f6_raw={} B  extract={extract_ms:.1} ms", loaded.init_rows, loaded.init_cols, loaded.orig_chunks, loaded.orig_compressed_bytes, loaded.orig_raw_bytes);
    println!("events={}  beats={}  scrolls={}  one_changes={}  resizes={}  screen_switches={}", loaded.events.len(), loaded.beat_timestamps.len(), loaded.explicit_scrolls, loaded.one_changes, loaded.resizes, loaded.screen_switches);

    let t1 = Instant::now();
    let (mut archive, stats) = replay_events_to_pinot(&loaded, Codec::Stored, u64::from(BLOCK_BEATS) * 16);
    let replay_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let (blocks_raw, lg_raw, un_raw, ix_raw) = section_breakdown(&archive);
    let stored = archive.encode().expect("stored encode");
    println!("\n=== Pinot v2.0 (PINOT002) Replay ===");
    println!("vt_bytes={} B  committed_beats={}  max_beat={}  blocks={}  logical_lines={}  replay={replay_ms:.1} ms", stats.vt_bytes, stats.committed_beats, stats.max_beat, archive.blocks.len(), archive.logical.lines.len());
    println!("resizes: {}", stats.resizes.len());
    println!("stored_total={} B  (PNK2={blocks_raw} B, PNLG={lg_raw} B, PNUN={un_raw} B, PNIX={ix_raw} B)", stored.len());
    print_pnk2_breakdown(&archive);

    println!("\n=== Compression Comparison (vs Format 6 {} B) ===", loaded.orig_compressed_bytes);
    archive.codec = Codec::Zstd;
    let mut zstd12_bytes = Vec::new();
    for lvl in [3, 6, 9, 12, 15] {
        let tz = Instant::now();
        let enc = archive.encode_with_level(&[], lvl).expect("zstd encode");
        let ms = tz.elapsed().as_secs_f64() * 1000.0;
        let ratio_f6 = loaded.orig_compressed_bytes as f64 / enc.len().max(1) as f64;
        let ratio_vt = stats.vt_bytes as f64 / enc.len().max(1) as f64;
        println!("  zstd L{lvl:<2}: {:>8} B  ({ratio_f6:.2}x vs f6, {ratio_vt:.2}x vs VT)  {ms:>6.1} ms", enc.len());
        if lvl == 12 { zstd12_bytes = enc; }
    }

    let decoded = PinotArchive::decode(&zstd12_bytes).expect("decode round-trip");
    assert_eq!(decoded.blocks.len(), archive.blocks.len(), "block count mismatch");
    assert_eq!(decoded.logical.lines.len(), archive.logical.lines.len(), "logical lines mismatch");
    assert_eq!(decoded.total_beats, archive.total_beats, "total_beats mismatch");
    println!("\nround-trip decode(zstd L12): OK");

    let (exact, total, first_diff) = verify_parity(&decoded, &stats.snapshots);
    println!("screen parity: {exact}/{total} sampled snapshots exact");
    if let Some(d) = first_diff { println!("first parity diff:\n{d}"); }

    let mut player = PinotPlayer::from_archive(decoded.clone());
    println!("\n=== Seek Benchmark ===");
    for pct in [0u64, 10, 25, 50, 75, 90, 100] {
        let target = stats.max_beat * pct / 100;
        let ts = Instant::now();
        player.seek_beat(target).expect("seek");
        let us = ts.elapsed().as_secs_f64() * 1e6;
        println!("  {pct:>3}% beat={target:>6}  blocks={}  ops={}  {us:>6.1} us", player.last_seek_blocks, player.last_seek_ops);
    }
    if let Some(p) = out_pinot { std::fs::write(&p, &zstd12_bytes).expect("write pinot"); println!("wrote {} ({} B)", p.display(), zstd12_bytes.len()); }
    if let Some(h) = out_html { let html = export_html(&decoded, "real-2h30m").expect("export_html"); std::fs::write(&h, html.as_bytes()).expect("write html"); println!("wrote {} ({} B)", h.display(), html.len()); }
}
