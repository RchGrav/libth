use super::*;
// The directory gives chunk starts, while PNLG heads give row positions.
// Keep a second bounded window for older pages. A crossing viewport includes
// the following chunk so it can be rendered without joining partial glyphs.
fn previous<'a>(
    tail: &Native,
    prior: &'a mut Option<Box<Native>>,
    top: u64,
    info: th_scroll_info,
    cancel: &AtomicBool,
) -> Result<&'a mut Native> {
    let list = tail.chunks.as_ref().ok_or(Error::NotFound)?;
    let mut lo = 1;
    let mut hi = tail.window.first + 1;
    let mut end = if top < u64::from(info.rows) * 4 {
        1
    } else {
        hi
    };
    let mut min = 2;
    loop {
        if let Some(n) = prior.as_ref() {
            let start = n.line_base();
            if top >= start && top - start <= n.limit as u64 && n.limit != 0 {
                return Ok(prior.as_deref_mut().unwrap());
            }
            if end > 1 && top < start && n.window.first != 0 {
                end = n.window.first + 1;
            }
        }
        let mut n = Native::decode(list, end, min, cancel)?;
        n.count(Some((info.rows, info.cols)))?;
        let start = n.line_base();
        if top < start {
            hi = end;
            if start - top <= u64::from(info.rows) * 4 {
                min += 1;
            } else if lo < hi {
                end = (lo + hi) / 2;
            } else {
                return Err(Error::Corrupt);
            }
        } else if top - start > n.limit as u64 || n.limit == 0 {
            lo = end + 1;
            if lo > list.len() {
                return Err(Error::Corrupt);
            }
            if top - start <= n.limit as u64 + u64::from(info.rows) * 4 {
                end = lo;
                min += 1;
            } else {
                end = ((lo + hi) / 2).max(lo);
            }
        } else {
            *prior = Some(Box::new(n));
            return Ok(prior.as_deref_mut().unwrap());
        }
        *prior = None;
    }
}
// Each join refers to the same logical ID in both windows. Retain just the
// visual span of visited windows and one decoded player besides the tail.
#[derive(Default)]
pub(super) struct History {
    head: Vec<Forward>,
    bands: Vec<Band>,
    loaded: Option<Box<Native>>,
}
struct Forward {
    end: usize,
    min: usize,
    lines: u64,
    rows: u64,
    origin: u64,
}
struct Band {
    min: usize,
    skip: u64,
    first: usize,
    end: usize,
    base: u64,
    up: u64,
}

impl History {
    // Walk from Home toward the tail. Each new window overlaps the
    // preceding one by enough logical lines to render the join. Retain
    // boundary coordinates, never the reflowed text of discarded windows.
    pub(super) fn forward(
        &mut self,
        tail: &Native,
        through: u64,
        info: &mut th_scroll_info,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let stop = self.bands.last().map_or(tail.line_base(), |b| b.base);
        let mut line = self.head.last().map_or(0, |b| b.lines);
        if line >= stop {
            return Ok(());
        }
        let list = tail.chunks.as_ref().ok_or(Error::NotFound)?;
        let mut end = self.head.last().map_or(1, |b| b.end + 1);
        let mut min = end.min(2);
        while line < stop && info.head_rows <= through && end <= list.len() {
            let mut n = Native::decode(list, end, min, cancel)?;
            n.count(Some((info.rows, info.cols)))?;
            if n.line_base() > line {
                if min >= end {
                    return Err(Error::Corrupt);
                }
                min = (min * 2).min(end);
                continue;
            }
            let last = n
                .offsets
                .partition_point(|&row| row <= n.limit)
                .saturating_sub(1);
            let lines = stop.min(n.line_base() + last as u64);
            if lines <= line {
                end += 1;
                min += 1;
                continue;
            }
            let join = n.offsets[(line - n.line_base()) as usize] as u64;
            let origin = info.head_rows.checked_sub(join).ok_or(Error::Corrupt)?;
            let rows = origin + n.offsets[(lines - n.line_base()) as usize] as u64;
            info.count = info.count + rows - info.head_rows - (lines - line);
            info.head_rows = rows;
            self.head.push(Forward {
                end,
                min,
                lines,
                rows,
                origin,
            });
            self.loaded = Some(Box::new(n));
            line = lines;
            end += 1;
            min = 2;
        }
        Ok(())
    }

    pub(super) fn page(
        &mut self,
        tail: &Native,
        up: u64,
        info: &mut th_scroll_info,
        cancel: &AtomicBool,
    ) -> Result<(&mut Native, u64)> {
        let list = tail.chunks.as_ref().ok_or(Error::NotFound)?;
        let dims = Some((info.rows, info.cols));
        let top = info.count - up;
        if top < info.head_rows {
            let b = &self.head[self.head.partition_point(|b| b.rows <= top)];
            if self.loaded.as_ref().is_none_or(|n| n.window.end != b.end) {
                let mut n = Native::decode(list, b.end, b.min, cancel)?;
                n.count(dims)?;
                self.loaded = Some(Box::new(n));
            }
            let n = self.loaded.as_deref_mut().unwrap();
            let local = (n.limit as u64)
                .checked_sub(top - b.origin)
                .ok_or(Error::Corrupt)?;
            return Ok((n, local));
        }
        let head = self.head.last().map_or(0, |b| b.lines);
        loop {
            let i = self.bands.partition_point(|b| b.up < up);
            if let Some(b) = self.bands.get(i) {
                if self
                    .loaded
                    .as_ref()
                    .is_none_or(|n| n.window.end != b.end || n.window.first != b.first)
                {
                    let mut n = Native::decode(list, b.end, b.min, cancel)?;
                    n.count(dims)?;
                    self.loaded = Some(Box::new(n));
                }
                let n = self.loaded.as_deref_mut().unwrap();
                let local = (n.limit as u64)
                    .checked_sub(b.skip + b.up - up)
                    .ok_or(Error::Corrupt)?;
                return Ok((n, local));
            }
            let (first, base, edge) = self.bands.last().map_or(
                (tail.window.first, tail.line_base(), tail.limit as u64),
                |b| (b.first, b.base, b.up),
            );
            if first == 0 {
                return Err(Error::Corrupt);
            }
            if up - edge > u64::from(info.rows) * 4 {
                let top = info.count - up - info.head_rows + head;
                let n = previous(tail, &mut self.loaded, top, *info, cancel)?;
                let local = (n.limit as u64)
                    .checked_sub(top - n.line_base())
                    .ok_or(Error::Corrupt)?;
                return Ok((n, local));
            }
            let mut end = first + 1;
            let (n, rows) = loop {
                let mut n = Native::decode(list, end, end - first + 1, cancel)?;
                n.count(dims)?;
                let offset = base.checked_sub(n.line_base()).ok_or(Error::Corrupt)? as usize;
                if let Some(&offset) = n.offsets.get(offset).filter(|&&o| o <= n.limit) {
                    break (n, offset as u64);
                }
                if end >= tail.window.end {
                    return Err(Error::Corrupt);
                }
                end += 1;
            };
            let skip = n.offsets[head.saturating_sub(n.line_base()) as usize] as u64;
            let next = Band {
                skip,
                min: end - first + 1,
                first: n.window.first,
                end,
                base: n.line_base().max(head),
                up: edge + rows - skip,
            };
            info.count = next.up + next.base - head + info.head_rows;
            self.bands.push(next);
            self.loaded = Some(Box::new(n));
        }
    }
}
