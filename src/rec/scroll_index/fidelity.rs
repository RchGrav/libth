use super::{capture_row, EvictedRow, Frame, HashMap, Instant, Playhead, Recording, Result};

/// Compare each displaced row in forward replay with an independent seek
/// to its scroll operation. Return row count, matches and mean seek time in µs.
pub fn verify_seek_move_fidelity(th5_path: &std::path::Path) -> Result<(usize, usize, f64)> {
    use crate::rec::chunk::Chunk;
    use crate::rec::moves::{OP_BEAT, OP_BEATS, OP_SCROLL, OP_SCROLL_ROWS, OP_SLICE};
    use crate::rec::play::Player;
    use crate::rec::replay::load_chunk_records;
    use crate::rec::{unzig, Rd, SLICE_BEATS};
    use crate::BEAT_NS;

    let (_, recs) = load_chunk_records(th5_path)?;
    let mut chunks = Vec::with_capacity(recs.len());
    let mut by_start: HashMap<u64, usize> = HashMap::new();
    for rec in &recs {
        let (c, _) = Chunk::parse(rec)?;
        by_start.insert(c.start_ns, chunks.len());
        chunks.push(c);
    }

    // Ground-truth entries: (time_ns, move_index_before, top, k, evicted_rows)
    let mut checks: Vec<(u64, usize, u16, u16, Vec<EvictedRow>)> = Vec::new();
    let mut cached_full: Option<(u64, usize, Frame)> = None;

    for ci in 0..chunks.len() {
        let c = &chunks[ci];
        let glyphs = c.glyphs();
        for slice in 0..c.slices() {
            let (mut f, start_pos) = match (0..=slice).rev().find(|&i| c.map() >> i & 1 == 1) {
                Some(fs) => {
                    if !cached_full.as_ref().is_some_and(|x| x.0 == c.start_ns && x.1 == fs) {
                        let (ff, _) = c.full_at_with_pos(fs)?;
                        cached_full = Some((c.start_ns, fs, ff));
                    }
                    if fs == slice {
                        c.full_at_with_pos(slice)?
                    } else {
                        c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)?
                    }
                }
                None => {
                    let (bns, bs) = c.base().ok_or(crate::Error::Corrupt)?;
                    if !cached_full.as_ref().is_some_and(|x| x.0 == bns && x.1 == bs) {
                        let bi = *by_start.get(&bns).ok_or(crate::Error::NotFound)?;
                        let (ff, _) = chunks[bi].full_at_with_pos(bs)?;
                        cached_full = Some((bns, bs, ff));
                    }
                    c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)?
                }
            };
            let slice_ns = c.start_ns + slice as u64 * u64::from(SLICE_BEATS) * BEAT_NS;
            let raw = c.slice_bytes(slice);
            let mut rd = Rd { b: raw, i: start_pos };
            let mut p = Player::default();
            let mut ordinal = 0usize;

            while !rd.end() {
                let op = rd.byte()?;
                if op == OP_SLICE {
                    break;
                }
                if op == OP_BEAT || op == OP_BEATS {
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    p.beat = p.beat.checked_add(n).ok_or(crate::Error::Corrupt)?;
                    ordinal = 0;
                    p.inside = false;
                    continue;
                }
                let move_idx_before = if p.inside { (1 << 31) | (rd.i - 1) } else { ordinal };
                if !p.inside { ordinal += 1; }
                if matches!(op, OP_SCROLL | OP_SCROLL_ROWS) {
                    let saved = rd.i;
                    let top = u16::try_from(rd.var()?).map_err(|_| crate::Error::Corrupt)?;
                    let bottom = u16::try_from(rd.var()?).map_err(|_| crate::Error::Corrupt)?;
                    let k = i32::try_from(unzig(rd.var()?)).map_err(|_| crate::Error::Corrupt)?;
                    rd.i = saved;
                    if k > 0 {
                        let now_ns = slice_ns + u64::from(p.beat) * BEAT_NS;
                        let count = (k as u16).min(bottom - top + 1);
                        let mut rows = Vec::with_capacity(usize::from(count));
                        for i in 0..count {
                            if top + i < f.rows {
                                rows.push(capture_row(&f, glyphs, top + i, now_ns, top, bottom, true));
                            }
                        }
                        checks.push((now_ns, move_idx_before, top, count, rows));
                    }
                }
                p.apply(op, &mut rd, &mut f, glyphs, None)?;
            }
        }
    }

    let mut rec = Recording::open(th5_path)?;
    let mut ph = Playhead::default();
    let mut total_rows = 0usize;
    let mut exact_rows = 0usize;
    let t0 = Instant::now();
    for (time_ns, move_idx, top, _, gt_rows) in &checks {
        let frame = ph.seek_move(&mut rec, *time_ns, *move_idx)?.clone();
        let glyphs = rec.glyphs_at(*time_ns)?;
        for (i, gt) in gt_rows.iter().enumerate() {
            total_rows += 1;
            let row = *top + i as u16;
            if row < frame.rows {
                let recon = capture_row(&frame, glyphs, row, *time_ns, gt.top, gt.bottom, true);
                if recon.cells.len() == gt.cells.len()
                    && recon.cells.iter().zip(&gt.cells).all(|((ta, ca), (tb, cb))| ta == tb && ca[1..] == cb[1..])
                {
                    exact_rows += 1;
                }
            }
        }
    }
    let avg_us = if checks.is_empty() {
        0.0
    } else {
        t0.elapsed().as_secs_f64() * 1e6 / checks.len() as f64
    };
    Ok((total_rows, exact_rows, avg_us))
}
