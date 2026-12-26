//! Wire frame builders (`DN_WELCOME`, `DN_DICT`, `DN_FRAME`, `DN_TIMED_FRAME`,
//! `DN_HISTORY`, catch-up streams) split from `holder.rs` to keep both files cohesive.

use super::block::{flags, BeatOp, BeatRecord, KeyframeHeader};
use super::glyphs::GlyphTable;
use super::holder::HolderCore;
use super::hooks::HolderHooks;
use super::layers::SpatialState;
use super::logical::LogicalArena;
use super::rle::encode_spatial_keyframe;
use super::wire::{encode_history_slice, TimedFrameKind, WireFrame};

impl<H: HolderHooks> HolderCore<H> {
    /// Build a canonical `BeatRecord` Full Keyframe encoding `(spatial, visible logical tail)`.
    pub fn build_frame_keyframe_bytes(
        spatial: &SpatialState,
        glyphs: &GlyphTable,
        logical: &LogicalArena,
        logical_head: u64,
        tail_bytes: u32,
        mouse_mode: u8,
    ) -> Vec<u8> {
        let mut ops = Vec::new();
        let take = usize::from(spatial.term_rows).min(logical_head as usize);
        let start = (logical_head as usize).saturating_sub(take);
        if start < logical_head as usize {
            let lines = logical.lines[start..logical_head as usize].to_vec();
            ops.push(BeatOp::LogicalAppend(lines));
        }
        let rec = BeatRecord {
            beat_in_block: 0,
            cursor: spatial.cursor,
            flags: flags::KEYFRAME,
            mouse_mode: Some(mouse_mode),
            keyframe: Some(KeyframeHeader {
                kf_major: glyphs.kf_major,
                kf_minor: glyphs.kf_minor,
                logical_line_head: logical_head,
                logical_tail_bytes: tail_bytes,
                undo_arena_offset: 0,
                active_thalt: 0,
                term_rows: spatial.term_rows,
                term_cols: spatial.term_cols,
                spatial_h: spatial.h_spatial,
                spatial_flags: spatial.flags,
                mouse_mode,
                spatial_snapshot: encode_spatial_keyframe(&spatial.grid),
            }),
            differential: None,
            glyphs: Some(glyphs.snapshot()),
            glyph_adds: Vec::new(),
            ops,
        };
        let mut enc = Vec::new();
        rec.encode(&mut enc);
        enc
    }

    /// Bootstrap frames sent on mid-session attach: `DN_WELCOME`, `DN_DICT`, Keyframe `DN_FRAME`.
    pub fn bootstrap_frames(&self) -> [WireFrame; 3] {
        let (sp, gl, lh, tb, mm) = if self.beat_dirty && !self.rec.will_force_keyframe() {
            self.rec.committed_resync_state()
        } else {
            (
                self.rec.spatial_curr.clone(),
                self.rec.glyphs.clone(),
                self.rec.logical.len() as u64,
                self.rec.current_tail_bytes(),
                self.rec.mouse_mode,
            )
        };
        let mut dict_bytes = Vec::new();
        gl.snapshot().encode(&mut dict_bytes);
        let frame_bytes =
            Self::build_frame_keyframe_bytes(&sp, &gl, &self.rec.logical, lh, tb, mm);
        let mut welcome = self.welcome();
        welcome.rows = sp.term_rows;
        welcome.cols = sp.term_cols;
        welcome.h_spatial = sp.h_spatial;
        welcome.logical_lines = lh;
        welcome.epoch = gl.epoch;
        [
            WireFrame::Welcome(welcome),
            WireFrame::Dict(dict_bytes),
            WireFrame::Frame(frame_bytes),
        ]
    }

    pub fn current_abs_tick(&self) -> u64 {
        super::Tick::from_beat(self.rec.beat).0
    }

    pub fn timed_resync_frame(&self, kind: TimedFrameKind) -> WireFrame {
        let (sp, gl, lh, tb, mm) = if self.beat_dirty && !self.rec.will_force_keyframe() {
            self.rec.committed_resync_state()
        } else {
            (
                self.rec.spatial_curr.clone(),
                self.rec.glyphs.clone(),
                self.rec.logical.len() as u64,
                self.rec.current_tail_bytes(),
                self.rec.mouse_mode,
            )
        };
        let mut dict_bytes = Vec::new();
        gl.snapshot().encode(&mut dict_bytes);
        let frame_bytes =
            Self::build_frame_keyframe_bytes(&sp, &gl, &self.rec.logical, lh, tb, mm);
        WireFrame::TimedFrame {
            kind,
            abs_tick: self.current_abs_tick(),
            snapshot_gen: self.snapshot_gen,
            dict_bytes,
            frame_bytes,
        }
    }

    pub fn catchup_frames(&self) -> Vec<WireFrame> {
        super::catchup::build_catchup_wire_frames(
            &self.rec.finish(),
            self.welcome(),
            self.snapshot_gen,
            self.timed_resync_frame(TimedFrameKind::LiveResync),
        )
    }

    pub fn timed_live_frame(&self, abs_beat: u64, rec_bytes: Vec<u8>) -> WireFrame {
        WireFrame::TimedFrame {
            kind: TimedFrameKind::Live,
            abs_tick: super::Tick::from_beat(abs_beat).0,
            snapshot_gen: self.snapshot_gen,
            dict_bytes: Vec::new(),
            frame_bytes: rec_bytes,
        }
    }

    pub fn timed_seek_frame(&self, tick: u64) -> crate::Result<WireFrame> {
        let sf = super::live_seek::seek_recorder_tick(&self.rec, super::Tick(tick))?;
        Ok(WireFrame::TimedFrame {
            kind: TimedFrameKind::SeekPreview,
            abs_tick: tick,
            snapshot_gen: self.snapshot_gen,
            dict_bytes: sf.dict_bytes,
            frame_bytes: sf.frame_bytes,
        })
    }

    /// Build a real `DN_HISTORY` slice for `thalt_slot`.
    pub fn history_frame(&self, thalt_slot: u32, before_line: u64, count: u16) -> WireFrame {
        let lines = if thalt_slot == self.rec.active_thalt {
            self.rec.logical.lines.as_slice()
        } else {
            self.rec
                .thalt_slots
                .get(thalt_slot as usize)
                .map_or(&[][..], Vec::as_slice)
        };
        let total = lines.len();
        let skip = if thalt_slot == 0 {
            usize::from(self.rec.logical.inherited_rows).min(total)
        } else {
            0
        };
        let end = if before_line == 0 {
            total
        } else {
            (before_line as usize).min(total)
        };
        let start = end.saturating_sub(usize::from(count)).max(skip);
        WireFrame::History(encode_history_slice(
            thalt_slot,
            start as u64,
            &self.rec.logical.osc8,
            &lines[start..end],
        ))
    }

    pub fn pre_switch_history_frame(&self, rec: &BeatRecord) -> Option<WireFrame> {
        rec.ops
            .iter()
            .any(|op| matches!(op, BeatOp::ThaltSwitch { .. }))
            .then(|| {
                let slot = self.rec.active_thalt;
                let skip = if slot == 0 {
                    usize::from(self.rec.logical.inherited_rows).min(self.rec.logical.len())
                } else {
                    0
                };
                WireFrame::History(encode_history_slice(
                    slot,
                    skip as u64,
                    &self.rec.logical.osc8,
                    &self.rec.logical.lines[skip..],
                ))
            })
    }
}
