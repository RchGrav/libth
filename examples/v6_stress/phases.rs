//! Multi-phase Format 6 layout and bidirectional scroll stress workloads.
//!
//! Exercises:
//! 1. Fixed footer (AI CLI harness, including dynamic multiline footer resize).
//! 2. Fixed header (with live-ticking counter) + fixed footer.
//! 3. Left and right sidebars (distinct per-row items + moving highlight) + center scroll.
//! 4. Dual independent scrolling regions (side-by-side AND stacked).
//! 5. Bidirectional scroll reversal (reverse scroll back, pause, come forward, continue)
//!    across every phase.
//! 6. Wide CJK glyphs, dense `OP_BITMAP_GS` bursts, and mid-session `OP_RESIZE`.

use std::io::Write;

use super::grid::{pal, rgb, BeatExpectation, DriveMode, Rect, VirtualScreen};
use th::rec::recorder::Recorder;
use th::rec::regions::RegionChange;
use th::{Result, BEAT_NS};

/// Maintains an infinite deterministic document for one scrolling viewport,
/// tracking `top_line` (0-based index in `doc`) and the exact evicted history
/// stack matching Format 6's spatial history model (`Regions`).
pub struct RegionDoc {
    pub prefix: &'static str,
    pub rect: Rect,
    pub fg: u32,
    pub bg: u32,
    pub top_line: usize,
    pub evicted: Vec<String>,
}

impl RegionDoc {
    pub fn new(prefix: &'static str, rect: Rect, fg: u32, bg: u32) -> Self {
        Self {
            prefix,
            rect,
            fg,
            bg,
            top_line: 0,
            evicted: Vec::new(),
        }
    }

    pub fn line_text(&self, idx: usize) -> String {
        let wide = if idx.is_multiple_of(7) { " 漢字" } else { "" };
        let msg = match idx % 5 {
            0 => "scanning chunk lead-in and trailer",
            1 => "verifying 6-layer cell hash match",
            2 => "anchoring displaced viewport rows",
            3 => "checking reverse-scroll truncation",
            _ => "streaming lossless beat operations",
        };
        let raw = format!("{}-L{idx:03}{wide}: {msg}", self.prefix);
        truncate_cols(&raw, self.rect.width())
    }

    pub fn paint(&self, scr: &mut VirtualScreen) {
        let h = self.rect.height();
        for off in 0..h {
            let line = self.line_text(self.top_line + off);
            scr.put_text(
                self.rect.top + off as u16,
                self.rect.left,
                self.rect.right,
                &line,
                self.fg,
                self.bg,
                0,
            );
        }
    }

    /// Scrolls by `k` rows (`k > 0` forward/upward, `k < 0` reverse/downward).
    pub fn scroll_by(&mut self, k: i32) {
        if k > 0 {
            let step = k as usize;
            for i in 0..step {
                self.evicted.push(self.line_text(self.top_line + i));
            }
            self.top_line += step;
        } else if k < 0 {
            let back = (k.unsigned_abs() as usize).min(self.top_line);
            self.top_line -= back;
            self.evicted.truncate(self.evicted.len().saturating_sub(back));
        }
    }
}

fn truncate_cols(s: &str, max_cols: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let u = ch as u32;
        let w = if (0x2e80..=0x9fff).contains(&u) { 2 } else { 1 };
        if used + w > max_cols {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

fn paint_header(scr: &mut VirtualScreen, beat: u64, phase_name: &str) {
    let cols = scr.cols;
    let bar = format!(" [libth v6 stress] {phase_name} | beat={beat:03} | lossless=THK6 ");
    scr.put_text(0, 0, cols - 1, &bar, pal(15), rgb(24, 44, 78), 1);
    let rule: String = "─".repeat(usize::from(cols));
    scr.put_text(1, 0, cols - 1, &rule, pal(8), 0, 0);
}

fn paint_footer(scr: &mut VirtualScreen, top_row: u16, prompt: &str, beat: u64) {
    let cols = scr.cols;
    let rule: String = "─".repeat(usize::from(cols));
    scr.put_text(top_row, 0, cols - 1, &rule, pal(8), 0, 0);
    for r in (top_row + 1)..scr.rows {
        let rel = r - (top_row + 1);
        let text = match rel {
            0 => format!("❯ {prompt}"),
            1 => format!("  [model: gemini-v6] [tokens: {}] [region-scroll: active]", 1200 + beat * 17),
            _ => format!("  extra input line #{rel} (expanded multiline prompt buffer)"),
        };
        let fg = if rel == 0 { pal(14) } else { pal(7) };
        scr.put_text(r, 0, cols - 1, &text, fg, rgb(18, 20, 26), 0);
    }
    scr.cursor = (top_row + 1, (2 + prompt.len() as u16).min(cols - 1));
}

fn paint_sidebars(scr: &mut VirtualScreen, top: u16, bottom: u16, active_idx: usize, beat: u64) {
    let left_items = [
        " Explorer", "  src/rec/", "  recorder.rs", "  motion.rs", "  regions.rs",
        "  scrollback.rs", "  chunk.rs", "  playhead.rs", "  html.rs", " Web Player",
        "  player.js", "  reader.js", "  history.js", "  crt.js", "  search.js",
        " Diagnostics", "  ScrollIndex", "  Transport",
    ];
    for r in top..=bottom {
        let idx = usize::from(r - top);
        let label = left_items.get(idx).copied().unwrap_or("  ...");
        let sel = idx == active_idx % left_items.len();
        let (fg, bg, attr) = if sel {
            (pal(15), rgb(45, 85, 140), 1)
        } else {
            (pal(7), rgb(16, 18, 24), 0)
        };
        scr.put_text(r, 0, 17, label, fg, bg, attr);
        scr.put_text(r, 18, 18, "│", pal(8), 0, 0);

        scr.put_text(r, 61, 61, "│", pal(8), 0, 0);
        let tele = format!(" m{:02}:{:04}us", idx, (idx as u64 + 1) * 13 + (beat % 9));
        scr.put_text(r, 62, 79, &tele, pal(10), rgb(16, 22, 18), 0);
    }
}

pub struct WorkloadOutput {
    pub end_ns: u64,
    pub expectations: Vec<BeatExpectation>,
}

/// Runs all 6 stress phases into `rec` (if `Some`) and/or `ansi_out` (if `Some`),
/// returning ground-truth expectations for every recorded beat.
pub fn run_all_phases(
    mode: DriveMode,
    mut rec: Option<&mut Recorder>,
    mut ansi_out: Option<(&mut dyn Write, u64, bool)>,
) -> Result<WorkloadOutput> {
    let origin_ns = 1_000_000_000u64;
    let mut scr = VirtualScreen::new(24, 80);
    let mut beat = 0u64;
    let mut expectations = Vec::new();

    macro_rules! commit_beat {
        ($label:expr, $scrolls:expr, $docs:expr) => {{
            beat += 1;
            let now_ns = origin_ns + beat * BEAT_NS;
            if let Some(r) = rec.as_deref_mut() {
                match mode {
                    DriveMode::AtomicRedraw => {
                        scr.flush_atomic(r, now_ns, $label)?;
                    }
                    DriveMode::ExplicitMoves => {
                        r.begin_change();
                        for &(rect, k) in ($scrolls as &[(Rect, i32)]) {
                            scr.apply_explicit_scroll(r, now_ns, rect, k, None)?;
                        }
                        for row in 0..scr.rows {
                            let s = scr.idx(row, 0);
                            let e = s + usize::from(scr.cols);
                            if scr.cells[s..e] != scr.prev_sent[s..e] {
                                super::grid::write_vcell_row(r, now_ns, row, 0, &scr.cells[s..e])?;
                                scr.prev_sent[s..e].clone_from_slice(&scr.cells[s..e]);
                            }
                        }
                        scr.emit_metadata(r, now_ns, $label)?;
                        r.cursor(now_ns, scr.cursor.0, scr.cursor.1)?;
                        r.try_end_change()?;
                    }
                }
            }
            if let Some((ref mut out, delay_ms, sync_bracket)) = ansi_out {
                scr.write_ansi_frame(*out, sync_bracket).map_err(|_| th::Error::Io)?;
                if delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
            }
            let histories: Vec<(Rect, Vec<String>)> = ($docs as &[&RegionDoc])
                .iter()
                .map(|d| {
                    let mut viewport = d.rect;
                    if !scr.mouse_mode && viewport.top == 0 && viewport.left == 0 && viewport.right + 1 == scr.cols {
                        viewport.bottom = scr.rows - 1;
                    }
                    (viewport, d.evicted.clone())
                })
                .collect();
            expectations.push(BeatExpectation {
                label: $label,
                time_ns: now_ns,
                rows: scr.rows,
                cols: scr.cols,
                cells: scr.cells.clone(),
                region_histories: histories,
            });
        }};
    }

    macro_rules! reset_phase {
        ($mouse:expr) => {{
            beat += 1;
            let now_ns = origin_ns + beat * BEAT_NS;
            scr.mouse_mode = $mouse;
            scr.clear_rect(0, scr.rows - 1, 0, scr.cols - 1, 0);
            if let Some(r) = rec.as_deref_mut() {
                r.region(
                    now_ns,
                    &RegionChange {
                        id: 0,
                        top: 0,
                        bottom: 0,
                        left: 0,
                        right: 0,
                        rows_up: 0,
                        action: 2, // CLEAR_ALL history boundary between phases
                    },
                )?;
                scr.flush_atomic(r, now_ns, "phase-reset")?;
            }
            expectations.push(BeatExpectation {
                label: "phase-reset",
                time_ns: now_ns,
                rows: scr.rows,
                cols: scr.cols,
                cells: scr.cells.clone(),
                region_histories: Vec::new(),
            });
        }};
    }

    // =========================================================================
    // PHASE 1: Fixed Footer (AI CLI Harness) + Dynamic Footer Resize + Reverse/Forward
    // =========================================================================
    // Same redraws, different input ownership. Only the mouse-aware
    // application can keep its footer fixed during a viewer scroll.
    for mouse in [false, true] {
        reset_phase!(mouse);
        let r1 = Rect { id: 0, top: 0, bottom: 19, left: 0, right: 79 };
        let mut d1 = RegionDoc::new("P1", r1, pal(7), 0);
        d1.paint(&mut scr);
        paint_footer(&mut scr, 20, "test fixed footer scroll + reverse", beat);
        commit_beat!("phase1-init", &[], &[&d1]);

        // Scroll forward (+1 x 8, +2 x 3 = 14 evicted rows: L000..L013)
        for &step in &[1, 1, 1, 1, 2, 1, 1, 2, 1, 1, 2] {
            d1.scroll_by(step);
            d1.paint(&mut scr);
            paint_footer(&mut scr, 20, "streaming response...", beat);
            commit_beat!("phase1-forward", &[(d1.rect, step)], &[&d1]);
        }
        // Reverse scroll back (-1, -2, -2 = -5 rows: top_line goes 14 -> 9, evicted L000..L008)
        for &step in &[-1, -2, -2] {
            d1.scroll_by(step);
            d1.paint(&mut scr);
            paint_footer(&mut scr, 20, "reviewing earlier rows...", beat);
            commit_beat!("phase1-reverse", &[(d1.rect, step)], &[&d1]);
        }
        // Dynamic multiline footer expansion (footer grows 20..23 -> 17..23, scrolls, then shrinks back to 20..23!)
        let prev_rect = d1.rect;
        d1.rect.bottom = 16;
        d1.paint(&mut scr);
        paint_footer(&mut scr, 17, "pasted multiline prompt (footer expanded to 7 rows)", beat);
        let expanded_rect = d1.rect;
        d1.rect = prev_rect; // before any scroll at height 17, history bounds remain 0..=19
        commit_beat!("phase1-expand-prompt", &[], &[&d1]);
        d1.rect = expanded_rect;
        for &step in &[1, 2] {
            d1.scroll_by(step);
            d1.paint(&mut scr);
            paint_footer(&mut scr, 17, "multiline paste expanded footer to 7 rows!", beat);
            commit_beat!("phase1-expanded-footer", &[(d1.rect, step)], &[&d1]);
        }
        let prev_expanded = d1.rect;
        d1.rect.bottom = 19;
        d1.paint(&mut scr);
        paint_footer(&mut scr, 20, "submitted prompt (footer contracted to 4 rows)", beat);
        let contracted_rect = d1.rect;
        d1.rect = prev_expanded; // before next scroll at height 20, history bounds remain 0..=16
        commit_beat!("phase1-contract-prompt", &[], &[&d1]);
        d1.rect = contracted_rect;
        for &step in &[1, 2] {
            d1.scroll_by(step);
            d1.paint(&mut scr);
            paint_footer(&mut scr, 20, "footer contracted back to 4 rows!", beat);
            commit_beat!("phase1-contracted-footer", &[(d1.rect, step)], &[&d1]);
        }
        // Come forward again (+2, +3 = +5 rows) and continue (+1, +2, +3)
        for &step in &[2, 3, 1, 2, 3] {
            d1.scroll_by(step);
            d1.paint(&mut scr);
            paint_footer(&mut scr, 20, "resumed forward and continuing", beat);
            commit_beat!("phase1-continue", &[(d1.rect, step)], &[&d1]);
        }

    }

    // =========================================================================
    // PHASE 2: Fixed Header (ticking counter) + Fixed Footer + Reverse/Forward
    // =========================================================================
    reset_phase!(false);
    let r2 = Rect { id: 0, top: 2, bottom: 19, left: 0, right: 79 };
    let mut d2 = RegionDoc::new("P2", r2, pal(15), 0);
    paint_header(&mut scr, beat, "Phase 2: Header+Footer");
    d2.paint(&mut scr);
    paint_footer(&mut scr, 20, "fixed header + fixed footer", beat);
    commit_beat!("phase2-init", &[], &[&d2]);

    for &step in &[1, 1, 2, 1, 3, 2, -2, -3, -1, 2, 4, 1, 2, 2] {
        d2.scroll_by(step);
        paint_header(&mut scr, beat, "Phase 2: Header+Footer");
        d2.paint(&mut scr);
        paint_footer(&mut scr, 20, "header ticks every beat while body scrolls", beat);
        commit_beat!("phase2-scroll", &[(d2.rect, step)], &[&d2]);
    }

    // =========================================================================
    // PHASE 3: Left & Right Sidebars + Fixed Header & Footer + Reverse/Forward
    // =========================================================================
    reset_phase!(true);
    let r3 = Rect { id: 10, top: 2, bottom: 19, left: 19, right: 60 };
    let mut d3 = RegionDoc::new("P3", r3, pal(11), 0);
    paint_header(&mut scr, beat, "Phase 3: Sidebars");
    paint_sidebars(&mut scr, 2, 19, 0, beat);
    d3.paint(&mut scr);
    paint_footer(&mut scr, 20, "sidebars stationary while center scrolls", beat);
    commit_beat!("phase3-init", &[], &[&d3]);

    for (idx, &step) in [1, 1, 2, 2, 1, 3, -1, -2, -2, 2, 3, 1, 2, 2].iter().enumerate() {
        d3.scroll_by(step);
        paint_header(&mut scr, beat, "Phase 3: Sidebars");
        paint_sidebars(&mut scr, 2, 19, idx + 1, beat);
        d3.paint(&mut scr);
        paint_footer(&mut scr, 20, "center column bidirectional scroll", beat);
        commit_beat!("phase3-scroll", &[(d3.rect, step)], &[&d3]);
    }

    // =========================================================================
    // PHASE 4A: Two Independent Side-by-Side Scrolling Regions + Reverse/Forward
    // =========================================================================
    reset_phase!(true);
    let r4_left = Rect { id: 21, top: 2, bottom: 19, left: 0, right: 38 };
    let r4_right = Rect { id: 22, top: 2, bottom: 19, left: 40, right: 79 };
    let mut d4_l = RegionDoc::new("P4L", r4_left, pal(14), 0);
    let mut d4_r = RegionDoc::new("P4R", r4_right, pal(12), 0);
    let paint_vsplit = |scr: &mut VirtualScreen| {
        for r in 2..=19 {
            scr.put_text(r, 39, 39, "│", pal(8), 0, 0);
        }
    };
    paint_header(&mut scr, beat, "Phase 4A: Dual Side-by-Side");
    paint_vsplit(&mut scr);
    d4_l.paint(&mut scr);
    d4_r.paint(&mut scr);
    paint_footer(&mut scr, 20, "dual side-by-side panes", beat);
    commit_beat!("phase4a-init", &[], &[&d4_l, &d4_r]);

    let dual_steps: &[(i32, i32)] = &[
        (1, 0), (0, 2), (2, 1), (1, 3), (3, 2), (2, 2), // forward independent & simultaneous
        (-2, 0), (0, -3), (-2, -2), (-1, 1),            // reverse & asymmetric!
        (2, 2), (3, 3), (2, 1), (1, 2),                 // come forward again & continue!
    ];
    for &(kl, kr) in dual_steps {
        d4_l.scroll_by(kl);
        d4_r.scroll_by(kr);
        paint_header(&mut scr, beat, "Phase 4A: Dual Side-by-Side");
        paint_vsplit(&mut scr);
        d4_l.paint(&mut scr);
        d4_r.paint(&mut scr);
        paint_footer(&mut scr, 20, "independent + simultaneous + reverse/forward", beat);
        let mut moves = Vec::new();
        if kl != 0 { moves.push((d4_l.rect, kl)); }
        if kr != 0 { moves.push((d4_r.rect, kr)); }
        commit_beat!("phase4a-scroll", &moves, &[&d4_l, &d4_r]);
    }

    // =========================================================================
    // PHASE 4B: Two Independent Stacked (Top & Bottom) Scrolling Regions
    // =========================================================================
    reset_phase!(true);
    let r4_top = Rect { id: 31, top: 2, bottom: 10, left: 0, right: 79 };
    let r4_bot = Rect { id: 32, top: 12, bottom: 19, left: 0, right: 79 };
    let mut d4_t = RegionDoc::new("P4T", r4_top, pal(10), 0);
    let mut d4_b = RegionDoc::new("P4B", r4_bot, pal(13), 0);
    let hrule: String = "═".repeat(80);
    paint_header(&mut scr, beat, "Phase 4B: Dual Stacked");
    scr.put_text(11, 0, 79, &hrule, pal(8), 0, 0);
    d4_t.paint(&mut scr);
    d4_b.paint(&mut scr);
    paint_footer(&mut scr, 20, "dual stacked panes", beat);
    commit_beat!("phase4b-init", &[], &[&d4_t, &d4_b]);

    for &(kt, kb) in &[(1, 0), (0, 2), (2, 2), (2, 1), (-2, -1), (-1, -2), (3, 3), (2, 2)] {
        d4_t.scroll_by(kt);
        d4_b.scroll_by(kb);
        paint_header(&mut scr, beat, "Phase 4B: Dual Stacked");
        scr.put_text(11, 0, 79, &hrule, pal(8), 0, 0);
        d4_t.paint(&mut scr);
        d4_b.paint(&mut scr);
        paint_footer(&mut scr, 20, "stacked bidirectional scroll", beat);
        let mut moves = Vec::new();
        if kt != 0 { moves.push((d4_t.rect, kt)); }
        if kb != 0 { moves.push((d4_b.rect, kb)); }
        commit_beat!("phase4b-scroll", &moves, &[&d4_t, &d4_b]);
    }

    // =========================================================================
    // PHASE 5: Dense Truecolor Burst (OP_BITMAP_GS) + Live Terminal Resize
    // =========================================================================
    for frame_i in 0..3u8 {
        for r in 2..20u16 {
            for c in 0..80u16 {
                let idx = scr.idx(r, c);
                let ch = char::from(b'A' + ((r as u8 + c as u8 + frame_i) % 26));
                scr.cells[idx].text = ch.to_string();
                scr.cells[idx].fg = rgb((r as u8).wrapping_mul(11), (c as u8).wrapping_mul(3), frame_i.wrapping_mul(70));
                scr.cells[idx].bg = rgb(10 + frame_i * 5, 14, 24);
                scr.cells[idx].attr = u32::from((r + c) % 3 == 0);
                scr.cells[idx].width = 1;
            }
        }
        paint_header(&mut scr, beat, "Phase 5: Dense Bitmap & Resize");
        commit_beat!("phase5-dense", &[], &[]);
    }

    // Resize 24x80 -> 28x92
    beat += 1;
    let resize_ns = origin_ns + beat * BEAT_NS;
    scr.resize(28, 92);
    if let Some(r) = rec.as_deref_mut() {
        r.resize(resize_ns, 28, 92)?;
    }
    paint_header(&mut scr, beat, "Phase 5: Resized 28x92");
    paint_footer(&mut scr, 24, "post-resize redraw", beat);
    if let Some(r) = rec {
        scr.flush_atomic(r, resize_ns, "phase5-resized")?;
    }
    expectations.push(BeatExpectation {
        label: "phase5-resized",
        time_ns: resize_ns,
        rows: scr.rows,
        cols: scr.cols,
        cells: scr.cells.clone(),
        region_histories: Vec::new(),
    });

    Ok(WorkloadOutput {
        end_ns: origin_ns + (beat + 1) * BEAT_NS,
        expectations,
    })
}
