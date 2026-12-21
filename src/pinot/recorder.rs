//! Dual-buffer 16fps Pinot recorder with drain-before-diff, cursor blink
//! suppression, Hybrid-Composer split-zone shifting, `< 128` glyph compaction,
//! and 16-beat Direct Diff Anchors with 90% promotion to Full Keyframe `K`.

use super::archive::PinotArchive;
use super::block::{flags, flags2, BeatRecord, ExtraMeta, PinotBlock, SubBeatEntry};
use super::glyphs::GlyphTable;
use super::layers::{FrameState, RowData};
use super::mouse::{MouseCoalescer, MouseEvent};
use super::rle::{encode_frame_xor, encode_full_keyframe};
use super::scrollback::{
    detect_cup_shift, encode_rows_patch, extract_evicted, pack_wrap_mask, ScrollSlice,
    ScrollbackStream,
};
use super::{Codec, RecordMode, ScrollKind, ANCHOR_INTERVAL, ANCHOR_PROMOTE_DEN, ANCHOR_PROMOTE_NUM, BLOCK_BEATS};

/// Pending scroll event queued during a beat window before commit.
#[derive(Clone, Debug)]
struct PendingScroll {
    top: u16,
    bot: u16,
    k: i16,
    kind: ScrollKind,
    evicted: Vec<RowData>,
    wrap_mask: Vec<u8>,
}

/// Pure-Rust stateful 16fps Pinot recorder (no PTY or OS dependencies).
pub struct PinotRecorder {
    pub b_prev: FrameState,
    pub b_curr: FrameState,
    pub b_sub_prev: FrameState,
    pub b_keyframe: FrameState,
    pub glyphs: GlyphTable,
    pub scrollback: ScrollbackStream,
    pub mouse: MouseCoalescer,
    pub mode: RecordMode,
    pub footer_rows: u16,
    pub footer_override: Option<u16>,
    pub mouse_mode: u8,
    pub beat: u64,
    pub dirty_row_min: Option<u16>,
    pub dirty_row_max: Option<u16>,
    pending_scrolls: Vec<PendingScroll>,
    pending_subbeats: Vec<SubBeatEntry>,
    pending_resize_barrier: bool,
    pending_alt_barrier: bool,
    last_mode: RecordMode,
    last_footer: u16,
    last_mouse_mode: u8,
    codec: Codec,
    blocks: Vec<PinotBlock>,
    cur_block: PinotBlock,
    committed_any: bool,
}

impl PinotRecorder {
    pub fn new(rows: u16, cols: u16, codec: Codec) -> Self {
        let initial = FrameState::new(rows, cols);
        Self {
            b_prev: initial.clone(),
            b_curr: initial.clone(),
            b_sub_prev: initial.clone(),
            b_keyframe: initial,
            glyphs: GlyphTable::new(),
            scrollback: ScrollbackStream::default(),
            mouse: MouseCoalescer::default(),
            mode: RecordMode::ScrollbackSplit,
            footer_rows: 0,
            footer_override: None,
            mouse_mode: 0,
            beat: 0,
            dirty_row_min: None,
            dirty_row_max: None,
            pending_scrolls: Vec::new(),
            pending_subbeats: Vec::new(),
            pending_resize_barrier: false,
            pending_alt_barrier: false,
            last_mode: RecordMode::ScrollbackSplit,
            last_footer: 0,
            last_mouse_mode: 0,
            codec,
            blocks: Vec::new(),
            cur_block: PinotBlock::new(0, rows, cols, 0),
            committed_any: false,
        }
    }

    /// Mark rows `r0..=r1` dirty for bounded delta scanning.
    #[inline]
    pub fn mark_dirty_rows(&mut self, r0: u16, r1: u16) {
        let (lo, hi) = (r0.min(r1), r0.max(r1));
        self.dirty_row_min = Some(self.dirty_row_min.map_or(lo, |m| m.min(lo)));
        self.dirty_row_max = Some(self.dirty_row_max.map_or(hi, |m| m.max(hi)));
    }

    /// Record a hosting-shell `AppBoundary` with `inherited_rows` pre-existing rows.
    pub fn set_inherited_rows(&mut self, inherited: u16) {
        self.scrollback.inherited_rows = inherited;
    }

    /// Override `footer_rows` explicitly (e.g. from OSC metadata).
    pub fn set_footer_override(&mut self, footer: Option<u16>) {
        self.footer_override = footer;
        if let Some(n) = footer {
            self.footer_rows = n.min(self.b_curr.rows());
            self.mode = if self.b_curr.active != 0 {
                RecordMode::FixedFrame
            } else if self.footer_rows > 0 {
                RecordMode::HybridComposer
            } else {
                RecordMode::ScrollbackSplit
            };
        }
    }

    /// Apply a resize barrier (`SIGWINCH` or `CTRL_RESIZE`).
    pub fn resize(&mut self, rows: u16, cols: u16) {
        if rows == self.b_curr.rows() && cols == self.b_curr.cols() {
            return;
        }
        self.b_curr.resize(rows, cols);
        self.b_prev.resize(rows, cols);
        self.b_sub_prev.resize(rows, cols);
        self.pending_resize_barrier = true;
        self.mark_dirty_rows(0, rows.saturating_sub(1));
    }

    /// Notify alt-screen switch (`1049`/`47`/`1047`), forcing a Full Keyframe barrier.
    pub fn set_alt_screen(&mut self, alt: bool) {
        let target = u8::from(alt);
        if self.b_curr.active != target {
            self.b_curr.active = target;
            self.pending_alt_barrier = true;
            self.mode = if alt {
                RecordMode::FixedFrame
            } else if self.footer_rows > 0 {
                RecordMode::HybridComposer
            } else {
                RecordMode::ScrollbackSplit
            };
            self.mark_dirty_rows(0, self.b_curr.rows().saturating_sub(1));
        }
    }

    /// Record a scroll of rows `top..=bot` by `k` (called after `b_curr` is updated or before shift).
    /// Coalesces consecutive scrolls sharing `(top, bot, kind)` and direction `k.signum()`.
    pub fn record_scroll_from_curr(&mut self, top: u16, bot: u16, k: i32, kind: ScrollKind) {
        if k == 0 || top > bot || bot >= self.b_curr.rows() {
            return;
        }
        let (evicted, wrap_mask) = extract_evicted(self.b_curr.current(), top, bot, k);
        self.b_curr.current_mut().shift_rows(top, bot, k);
        if let Some(last) = self.pending_scrolls.last_mut() {
            if last.top == top
                && last.bot == bot
                && last.kind == kind
                && last.k.signum() == (k as i16).signum()
            {
                let mut wraps: Vec<bool> = Vec::with_capacity(last.evicted.len() + evicted.len());
                for r in &last.evicted {
                    wraps.push(r.wrapped);
                }
                for r in &evicted {
                    wraps.push(r.wrapped);
                }
                last.k = last.k.saturating_add(k as i16);
                last.evicted.extend(evicted);
                last.wrap_mask = pack_wrap_mask(&wraps);
                self.mark_dirty_rows(top, bot);
                return;
            }
        }
        self.pending_scrolls.push(PendingScroll {
            top,
            bot,
            k: k as i16,
            kind,
            evicted,
            wrap_mask,
        });
        self.mark_dirty_rows(top, bot);
    }

    /// Queue a pointer event anchored to the current beat.
    pub fn push_mouse(&mut self, ev: MouseEvent) {
        self.mouse.push(ev);
    }

    /// Capture a sub-beat live delta (Section 4.4) reusing Section 4.3 bytecode.
    /// Returns the emitted `SubBeatEntry` if cells actually changed (idle/fake-damage = None).
    pub fn capture_subbeat(&mut self, subtick: u8) -> Option<SubBeatEntry> {
        let range = self.dirty_row_min.zip(self.dirty_row_max);
        let payload = encode_frame_xor(&self.b_sub_prev, &self.b_curr, range);
        if payload.is_empty() {
            return None;
        }
        self.b_sub_prev = self.b_curr.clone();
        let entry = SubBeatEntry {
            subtick: subtick & 63,
            payload,
        };
        self.pending_subbeats.push(entry.clone());
        Some(entry)
    }

    /// Commit Beat `beat`, emitting `Some(BeatRecord)` iff mutations, scrolls,
    /// barriers, or mouse events occurred (Idle Beat Elision = `None`, 0 bytes!).
    pub fn commit_beat(&mut self, beat: u64) -> Option<BeatRecord> {
        let block_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let beat_in_block = (beat % u64::from(BLOCK_BEATS)) as u16;
        if block_idx != self.cur_block.block_index {
            self.rotate_block(block_idx);
        }

        // Section 4.2(c): automatic CUP shift detection when K_vt == 0 and no override.
        let mut scrolls: Vec<ScrollSlice> = Vec::new();
        if self.pending_scrolls.is_empty()
            && self.b_curr.active == 0
            && self.footer_override.is_none()
            && self.committed_any
            && !self.pending_resize_barrier
            && !self.pending_alt_barrier
        {
            if let Some((n, k)) = detect_cup_shift(&self.b_prev.screens[0], &self.b_curr.screens[0]) {
                self.footer_rows = n;
                self.mode = RecordMode::HybridComposer;
                let h = self.b_prev.rows().saturating_sub(n);
                let bot = h.saturating_sub(1);
                let (evicted, wrap_mask) = extract_evicted(&self.b_prev.screens[0], 0, bot, i32::from(k));
                self.b_prev.screens[0].shift_rows(0, bot, i32::from(k));
                let offset = self.scrollback.push_batch(ScrollKind::PrimaryHistory, self.glyphs.epoch, evicted);
                scrolls.push(ScrollSlice {
                    top: 0,
                    bot,
                    k,
                    kind: ScrollKind::PrimaryHistory,
                    evict_offset: offset,
                    keyframe_epoch: self.glyphs.epoch,
                    wrap_mask,
                    unshift_patch: Vec::new(),
                });
            }
        } else if !self.pending_scrolls.is_empty() {
            let pending = std::mem::take(&mut self.pending_scrolls);
            let s = usize::from(self.b_prev.active & 1);
            for sc in pending {
                // Capture true pre-scroll b_prev edge rows if any pre-scroll write mutated them
                // in the same beat, so PRIMARY_HISTORY keeps printed lines while backward Unshift
                // restores b_prev bit-for-bit.
                let (prev_edge, _) = extract_evicted(&self.b_prev.screens[s], sc.top, sc.bot, i32::from(sc.k));
                let count = prev_edge.len();
                let mut patch_rows = Vec::new();
                if prev_edge != sc.evicted.iter().take(count).cloned().collect::<Vec<_>>() {
                    patch_rows = prev_edge;
                }
                let unshift_patch = encode_rows_patch(&patch_rows);
                self.b_prev.screens[s].shift_rows(sc.top, sc.bot, i32::from(sc.k));
                let offset = self.scrollback.push_batch(sc.kind, self.glyphs.epoch, sc.evicted);
                scrolls.push(ScrollSlice {
                    top: sc.top,
                    bot: sc.bot,
                    k: sc.k,
                    kind: sc.kind,
                    evict_offset: offset,
                    keyframe_epoch: self.glyphs.epoch,
                    wrap_mask: sc.wrap_mask,
                    unshift_patch,
                });
            }
        }

        let force_kf = !self.committed_any
            || self.pending_resize_barrier
            || self.pending_alt_barrier;
        let is_anchor_beat = beat > 0 && beat.is_multiple_of(u64::from(ANCHOR_INTERVAL));
        let range = if force_kf || is_anchor_beat || !scrolls.is_empty() {
            None
        } else {
            self.dirty_row_min.zip(self.dirty_row_max)
        };

        let delta_payload = encode_frame_xor(&self.b_prev, &self.b_curr, range);
        let cursor_moved = (self.b_curr.cursor_row, self.b_curr.cursor_col)
            != (self.b_prev.cursor_row, self.b_prev.cursor_col);
        let mouse_events = self.mouse.take();
        let subbeats = std::mem::take(&mut self.pending_subbeats);
        let mode_changed = self.mode != self.last_mode
            || self.footer_rows != self.last_footer
            || self.mouse_mode != self.last_mouse_mode;

        // Cursor blink suppression: DECTCEM / blink-flag-only change with no cell mutation = idle!
        if !force_kf
            && !is_anchor_beat
            && delta_payload.is_empty()
            && scrolls.is_empty()
            && !cursor_moved
            && mouse_events.is_empty()
            && !mode_changed
        {
            self.b_prev.cursor_flags = self.b_curr.cursor_flags;
            self.dirty_row_min = None;
            self.dirty_row_max = None;
            return None;
        }

        let mut rec_flags = (self.mode as u8) << flags::MODE_SHIFT;
        let mut rec_flags2 = 0u8;
        if self.pending_resize_barrier {
            rec_flags2 |= flags2::IS_RESIZE_BARRIER;
        }
        if self.pending_alt_barrier {
            rec_flags2 |= flags2::IS_ALT_BARRIER;
        }

        let (payload, anchor_prev_payload, glyphs, glyph_adds) = if force_kf {
            rec_flags |= flags::KEYFRAME;
            let snap = self.glyphs.compact_on_keyframe(&mut self.b_curr.screens);
            let p = encode_full_keyframe(&self.b_curr);
            self.b_keyframe = self.b_curr.clone();
            (p, Vec::new(), Some(snap), Vec::new())
        } else if is_anchor_beat {
            // Section 5.1: Direct Diff Anchor B_K ^ B_A with 90% promotion rule.
            let diff_ka = encode_frame_xor(&self.b_keyframe, &self.b_curr, None);
            let full_a = encode_full_keyframe(&self.b_curr);
            let promote = diff_ka.len().saturating_mul(ANCHOR_PROMOTE_DEN)
                >= full_a.len().saturating_mul(ANCHOR_PROMOTE_NUM);
            if promote || self.glyphs.has_evictable_above_senior(&self.b_curr.screens) {
                rec_flags |= flags::KEYFRAME;
                let snap = self.glyphs.compact_on_keyframe(&mut self.b_curr.screens);
                let p = encode_full_keyframe(&self.b_curr);
                self.b_keyframe = self.b_curr.clone();
                (p, Vec::new(), Some(snap), Vec::new())
            } else {
                rec_flags |= flags::ANCHOR;
                (diff_ka, delta_payload, None, self.glyphs.take_additions())
            }
        } else {
            (delta_payload, Vec::new(), None, self.glyphs.take_additions())
        };

        let extra = if force_kf || mode_changed {
            Some(ExtraMeta {
                mouse_mode: (force_kf || self.mouse_mode != self.last_mouse_mode)
                    .then_some(self.mouse_mode),
                footer_rows: (force_kf || self.footer_rows != self.last_footer)
                    .then_some(self.footer_rows),
                inherited_rows: (!self.committed_any && self.scrollback.inherited_rows > 0)
                    .then_some(self.scrollback.inherited_rows),
                rows: force_kf.then_some(self.b_curr.rows()),
                cols: force_kf.then_some(self.b_curr.cols()),
                active_screen: force_kf.then_some(self.b_curr.active),
            })
        } else {
            None
        };

        let rec = BeatRecord {
            beat_in_block,
            flags: rec_flags,
            flags2: rec_flags2,
            cursor: (force_kf || cursor_moved)
                .then_some((self.b_curr.cursor_row, self.b_curr.cursor_col, self.b_curr.cursor_flags)),
            scrolls,
            extra,
            glyphs,
            glyph_adds,
            payload,
            anchor_prev_payload,
            subbeats,
            mouse: mouse_events,
        };

        self.cur_block.push(rec.clone());
        self.b_prev = self.b_curr.clone();
        self.b_sub_prev = self.b_curr.clone();
        self.dirty_row_min = None;
        self.dirty_row_max = None;
        self.pending_resize_barrier = false;
        self.pending_alt_barrier = false;
        self.last_mode = self.mode;
        self.last_footer = self.footer_rows;
        self.last_mouse_mode = self.mouse_mode;
        self.committed_any = true;
        self.beat = beat;
        Some(rec)
    }

    fn rotate_block(&mut self, next_idx: u32) {
        if !self.cur_block.records.is_empty() {
            let done = std::mem::replace(
                &mut self.cur_block,
                PinotBlock::new(
                    next_idx,
                    self.b_curr.rows(),
                    self.b_curr.cols(),
                    self.scrollback.batches.len() as u64,
                ),
            );
            self.blocks.push(done);
        } else {
            self.cur_block.block_index = next_idx;
            self.cur_block.initial_rows = self.b_curr.rows();
            self.cur_block.initial_cols = self.b_curr.cols();
            self.cur_block.scrollback_stream_offset = self.scrollback.batches.len() as u64;
        }
    }

    /// Number of completed (sealed) 15-second `PNK1` blocks.
    pub fn sealed_block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Borrow a completed `PNK1` block by ordinal index.
    pub fn sealed_block(&self, idx: usize) -> Option<&PinotBlock> {
        self.blocks.get(idx)
    }

    /// Borrow the active in-progress `PNK1` block.
    pub fn current_block(&self) -> &PinotBlock {
        &self.cur_block
    }

    /// Seal all recorded blocks and `ScrollbackStream` into a `PinotArchive`.
    pub fn finish(&self) -> PinotArchive {
        let mut archive = PinotArchive::new(self.b_curr.rows(), self.b_curr.cols(), self.codec);
        archive.total_beats = self.beat.saturating_add(1);
        archive.blocks = self.blocks.clone();
        if !self.cur_block.records.is_empty() {
            archive.blocks.push(self.cur_block.clone());
        }
        archive.scrollback = self.scrollback.clone();
        archive
    }
}
