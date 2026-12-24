//! Three-line upward seam alignment for visible prefix rows during streaming
//! inline updates (`vt_inline.rs::publish_prefix`). Handles BubbleTea frames
//! where `(2 + K)` bottom line feeds + `CUU` advance logical lines past the
//! chatbox seam by one more line than physical row-0 scrolls.

use super::compose::rows_to_line_record;
use super::logical::LineRecord;
use super::recorder::PinotRecorder;
use super::vt::PinotVt;
use super::vt_repaint::REPAINTED;

impl PinotVt {
    pub(super) fn align_prefix_seam(&mut self, rec: &mut PinotRecorder, stop: u16) -> bool {
        let active_ids: Vec<u64> = rec
            .logical
            .lines
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, l)| !l.truncated)
            .take(3)
            .map(|(i, _)| i as u64)
            .collect();
        if active_ids.len() < 3 {
            return false;
        }
        let mut vis: Vec<(u16, u16, LineRecord)> = Vec::new();
        let mut r = 0u16;
        while r < stop {
            let mut end = r;
            while end + 1 < stop && self.primary.wraps[end as usize] {
                end += 1;
            }
            let lr = rows_to_line_record(&self.primary, &rec.glyphs, r, end, true);
            vis.push((r, end + 1, lr));
            r = end + 1;
        }
        let n = vis.len();
        if n < 3 {
            return false;
        }
        let already_aligned = vis.iter().all(|(s, e, lr)| {
            self.row_lines[*s as usize]
                .filter(|&id| {
                    id != REPAINTED
                        && self.row_lines[*s as usize..*e as usize]
                            .iter()
                            .all(|&x| x == Some(id))
                })
                .and_then(|id| rec.logical.lines.get(id as usize))
                .is_some_and(|old| old.text == lr.text)
        });
        if already_aligned {
            return false;
        }
        let mut matched_end: Option<usize> = None;
        for end_idx in (3..=n).rev() {
            let ok = (0..3).all(|k| {
                let id = active_ids[k] as usize;
                vis[end_idx - 1 - k].2.text == rec.logical.lines[id].text
            });
            if ok {
                matched_end = Some(end_idx);
                break;
            }
        }
        let Some(end_idx) = matched_end else {
            return false;
        };
        for k in 0..3 {
            let id = active_ids[k];
            let (s, e, ref lr) = vis[end_idx - 1 - k];
            if rec.logical.lines[id as usize].spans != lr.spans {
                rec.logical_patch(id, lr.clone());
            }
            self.row_lines[s as usize..e as usize].fill(Some(id));
            self.row_bytes[s as usize] = 0;
        }
        for (s, e, lr) in vis.into_iter().skip(end_idx) {
            let id = rec.logical_append(lr);
            self.row_lines[s as usize..e as usize].fill(Some(id));
            self.row_bytes[s as usize] = 0;
            if e > s + 1 {
                let wrapped = super::compose::wrap_line(
                    id,
                    &rec.logical.lines[id as usize],
                    self.primary.cols,
                    None,
                );
                for (off, wr) in wrapped.iter().enumerate().take((e - s) as usize) {
                    self.row_bytes[s as usize + off] = wr.byte_start;
                }
            }
        }
        true
    }
}
