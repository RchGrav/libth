//! Host region markers (`\0BM6R`) and dynamic-footer region continuity for Format 6 (`THK6`).

use crate::{Error, Result};
use super::{Event, Rect, Regions};

impl Regions {
    pub(super) fn find_resizable_zero_id(&self, event: &Event, rect: Rect) -> Option<usize> {
        if event.id != 0 || event.action != 0 || event.reference.k <= 0 {
            return None;
        }
        let mut found = None;
        for (idx, r) in self.regions.iter().enumerate() {
            if r.id == 0 && r.rect.left == rect.left && r.rect.right == rect.right && r.rect.top == rect.top {
                if found.is_some() {
                    return None;
                }
                found = Some(idx);
            }
        }
        let idx = found?;
        let overlaps_other = self.regions.iter().enumerate().any(|(j, o)| {
            j != idx
                && !(o.id == 0 && o.rows.is_empty())
                && o.rect.left <= rect.right
                && rect.left <= o.rect.right
                && o.rect.top <= rect.bottom
                && rect.top <= o.rect.bottom
        });
        (!overlaps_other).then_some(idx)
    }
}

/// Optional region identity from the host. Zero identifies a region by
/// its bounds. A stable nonzero id lets a region move or change size.
#[repr(C)]
pub struct RegionChange {
    pub id: u16,
    pub top: u16,
    pub bottom: u16,
    pub left: u16,
    pub right: u16,
    pub rows_up: i32,
    pub action: u8,
}

impl super::super::recorder::Recorder {
    /// Record the displacement before the host reports replacement cells.
    /// Reapply the previous title so consecutive identical moves stay distinct.
    pub fn region(&mut self, now: u64, change: &RegionChange) -> Result<()> {
        let c = change;
        if c.action > 3
            || c.top > c.bottom
            || c.left > c.right
            || (c.action == 0 && (c.bottom >= self.frame().rows || c.right >= self.frame().cols))
            || c.rows_up.unsigned_abs() > 1 + u32::from(c.bottom - c.top)
        {
            return Err(Error::InvalidArg);
        }
        let mut mark = Vec::from(&b"\0BM6R"[..]);
        mark.push(c.action);
        for n in [c.id, c.top, c.bottom, c.left, c.right] {
            mark.extend(n.to_le_bytes());
        }
        mark.extend(c.rows_up.to_le_bytes());
        self.marker(now, &mark)
    }

    pub(crate) fn marker(&mut self, now: u64, mark: &[u8]) -> Result<()> {
        let old = self.frame().extra.clone();
        let single = !self.changing();
        if single {
            self.begin_change();
        } else {
            self.skip_inferred_motion_in_change();
        }
        self.extra(now, mark)?;
        self.extra(now, &old)?;
        if single {
            self.try_end_change()?;
        }
        Ok(())
    }
}
