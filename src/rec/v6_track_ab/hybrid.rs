use super::*;

pub(super) fn seek_hybrid_mode(
    arch: &HybridArchive,
    time_ns: u64,
    frac: f64,
    mode: ProgressionMode,
) -> Result<Frame> {
    let chunk = arch
        .chunks
        .iter()
        .rev()
        .find(|c| c.start_ns <= time_ns)
        .or_else(|| arch.chunks.first())
        .ok_or(Error::NotFound)?;
    let target_beat: i64 = if time_ns < chunk.start_ns {
        -1
    } else {
        ((time_ns - chunk.start_ns) / BEAT_NS).min(CHUNK_BEATS - 1) as i64
    };
    let slice_idx = if target_beat < 0 {
        0
    } else {
        chunk
            .slice_starts
            .iter()
            .rposition(|&(b, _)| i64::from(b) <= target_beat)
            .unwrap_or(0)
    };
    let full_idx = (0..=slice_idx)
        .rev()
        .find(|&i| chunk.full_map[i])
        .ok_or(Error::Corrupt)?;
    let mut rd_full = Rd {
        b: &chunk.raw_body,
        i: chunk.slice_starts[full_idx].1,
    };
    let full_f = Frame::decode(&mut rd_full, None)?;
    let (mut f, mut rd) = if full_idx == slice_idx {
        (full_f, rd_full)
    } else {
        let mut r = Rd {
            b: &chunk.raw_body,
            i: chunk.slice_starts[slice_idx].1,
        };
        let df = Frame::decode(&mut r, Some(&full_f))?;
        (df, r)
    };
    let mut beat = i64::from(chunk.slice_starts[slice_idx].0);
    let mut pen = Pen::default();
    let mut inside = false;
    let mut done_w = 0usize;
    let mut limit_w: Option<usize> = None;

    let count_hyb = |b: &[u8], at: usize, fr: &Frame| -> usize {
        let mut r = Rd { b, i: at };
        let (mut w, mut ins) = (0usize, false);
        let (mut rows, mut cols) = (usize::from(fr.rows), usize::from(fr.cols));
        while let Ok(op) = r.byte() {
            match op {
                OP_BEAT | OP_BEATS | OP_SLICE => break,
                OP_ONE => {
                    ins = !ins;
                    if ins {
                        w += 1;
                    }
                    continue;
                }
                OP_REPEAT => {
                    let n = r.var32().unwrap_or(0) as usize;
                    if !ins {
                        w += if mode == ProgressionMode::CellWeighted {
                            n
                        } else {
                            1
                        };
                    }
                    continue;
                }
                OP_BITMAP_CELL | OP_BITMAP_GS => {
                    let _ = (r.var(), r.var());
                    let (rb, cb) = (rows.div_ceil(8), cols.div_ceil(8));
                    if let Ok(rm) = r.take(rb) {
                        let mut cnt = 0usize;
                        for row in 0..rows {
                            if (rm[row / 8] >> (row % 8)) & 1 != 0 {
                                if let Ok(cm) = r.take(cb) {
                                    cnt += cm.iter().map(|x| x.count_ones() as usize).sum::<usize>();
                                }
                            }
                        }
                        let vals = if op == OP_BITMAP_CELL { cnt } else { cnt * 2 };
                        for _ in 0..vals {
                            let _ = r.var();
                        }
                    }
                }
                OP_EXTRA => {
                    if let Ok(l) = r.var() {
                        let _ = r.take(l as usize);
                    }
                }
                OP_CURSOR | OP_SCREEN => {
                    let _ = r.byte();
                }
                OP_SCROLL => {
                    let _ = (r.var(), r.var(), r.var());
                }
                OP_RESIZE => {
                    rows = r.var().unwrap_or(1) as usize;
                    cols = r.var().unwrap_or(1) as usize;
                }
                OP_MOVE => {
                    let _ = (r.var(), r.var());
                }
                228..=232 | OP_PAGE | OP_GLYPH => {
                    let _ = r.var();
                }
                _ => {}
            }
            if !ins && (mode == ProgressionMode::RawOpcodes || !is_encoder_only(op)) {
                w += 1;
            }
        }
        w
    };

    while !rd.end() {
        if beat > target_beat {
            break;
        }
        let at = rd.i;
        if beat == target_beat && !inside && frac < 1.0 {
            let lim =
                *limit_w.get_or_insert_with(|| (frac * count_hyb(&chunk.raw_body, at, &f) as f64) as usize);
            if done_w >= lim {
                break;
            }
        }
        let op = rd.byte()?;
        if op == OP_SLICE {
            break;
        }
        if op == OP_BEAT || op == OP_BEATS {
            let n = if op == OP_BEAT { 1 } else { i64::from(rd.var32()?) };
            if beat + n > target_beat {
                break;
            }
            beat += n;
            done_w = 0;
            inside = false;
            continue;
        }
        if op == OP_REPEAT && mode == ProgressionMode::CellWeighted && !inside && beat == target_beat {
            let n = rd.var32()? as usize;
            let lim = limit_w.unwrap_or(usize::MAX);
            let take = n.min(lim.saturating_sub(done_w));
            let g = pen.last.ok_or(Error::Corrupt)?;
            for _ in 0..take {
                let cell = if g == 0 {
                    [0, 0, pen.set[L_BG], pen.set[L_ATTR] & BLANK_VISIBLE_ATTR, 0, 0]
                } else {
                    let mut c = pen.set;
                    c[L_GLYPH] = g;
                    c
                };
                let (s, idx) = (usize::from(f.active), f.index(f.cursor.0, f.cursor.1));
                f.screens[s].set(idx, &cell);
                f.cursor.1 += 1;
            }
            done_w += take;
            if done_w >= lim {
                break;
            }
            continue;
        }
        if !inside && (op == OP_ONE || mode == ProgressionMode::RawOpcodes || !is_encoder_only(op)) {
            done_w += 1;
        }
        // Apply op via v6_hybrid_play-compatible inline step (or delegate).
        apply_one_fast(op, &mut rd, &mut f, &mut pen, &mut inside, &arch.dicts)?;
    }
    Ok(f)
}

fn apply_one_fast(
    op: u8,
    rd: &mut Rd,
    f: &mut Frame,
    pen: &mut Pen,
    inside: &mut bool,
    dicts: &super::super::v6_hybrid::HybridDicts,
) -> Result<()> {
    let put = |f: &mut Frame, pen: &mut Pen, g: u32| {
        let cell = if g == 0 {
            [0, 0, pen.set[L_BG], pen.set[L_ATTR] & BLANK_VISIBLE_ATTR, 0, 0]
        } else {
            let mut c = pen.set;
            c[L_GLYPH] = g;
            c
        };
        let (s, idx) = (usize::from(f.active), f.index(f.cursor.0, f.cursor.1));
        f.screens[s].set(idx, &cell);
        f.cursor.1 += 1;
        pen.last = Some(g);
    };
    match op {
        0..=223 => put(f, pen, pen.page * PAGE + u32::from(op)),
        OP_ONE => *inside = !*inside,
        OP_MOVE => {
            f.cursor.0 = (i64::from(f.cursor.0) + unzig(rd.var()?)) as u16;
            f.cursor.1 = (i64::from(f.cursor.1) + unzig(rd.var()?)) as u16;
        }
        OP_NEXT_ROW => f.cursor = (f.cursor.0 + 1, 0),
        228..=232 => pen.set[usize::from(op - OP_SET) + 1] = rd.var32()?,
        OP_SCROLL => {
            let top = rd.var()? as u16;
            let bottom = rd.var()? as u16;
            let k = unzig(rd.var()?) as i32;
            let (a, b) = (f.index(top, 0), f.index(bottom, 0) + usize::from(f.cols));
            let n = k.unsigned_abs() as usize * usize::from(f.cols);
            let s = usize::from(f.active);
            for l in 0..LAYERS {
                let reg = &mut f.screens[s].layers[l][a..b];
                let len = reg.len();
                if k > 0 {
                    reg.copy_within(n.., 0);
                    reg[len - n..].fill(0);
                } else {
                    reg.copy_within(..len - n, n);
                    reg[..n].fill(0);
                }
            }
        }
        OP_REPEAT => {
            let g = pen.last.ok_or(Error::Corrupt)?;
            for _ in 0..rd.var32()? {
                put(f, pen, g);
            }
        }
        OP_PAGE => pen.page = rd.var32()?,
        OP_GLYPH => {
            let g = rd.var32()?;
            put(f, pen, g);
        }
        OP_RESIZE => {
            let (r, c) = (rd.var()? as u16, rd.var()? as u16);
            f.resize(r, c);
        }
        OP_CURSOR => f.cursor_flags = rd.byte()? & 15,
        OP_BELL => {}
        OP_SCREEN => f.active = rd.byte()? & 1,
        OP_EXTRA => {
            let n = rd.var()? as usize;
            f.extra = rd.take(n)?.to_vec();
        }
        OP_BITMAP_CELL | OP_BITMAP_GS => {
            let (cr, cc) = (rd.var()? as u16, rd.var()? as u16);
            let (nr, nc, s) = (usize::from(f.rows), usize::from(f.cols), usize::from(f.active));
            let (rb, cb) = (nr.div_ceil(8), nc.div_ceil(8));
            let rm = rd.take(rb)?;
            let mut pos = Vec::new();
            for r in 0..nr {
                if (rm[r / 8] >> (r % 8)) & 1 != 0 {
                    let cm = rd.take(cb)?;
                    for col in 0..nc {
                        if (cm[col / 8] >> (col % 8)) & 1 != 0 {
                            pos.push(r * nc + col);
                        }
                    }
                }
            }
            if op == OP_BITMAP_CELL {
                for idx in pos {
                    let (gid, sid) = dicts.cells[rd.var32()? as usize];
                    let st = dicts.styles[sid as usize];
                    f.screens[s].set(idx, &[gid, st[0], st[1], st[2], st[3], st[4]]);
                }
            } else {
                let mut gids = Vec::with_capacity(pos.len());
                for _ in 0..pos.len() {
                    gids.push(rd.var32()?);
                }
                for (idx, gid) in pos.into_iter().zip(gids) {
                    let st = dicts.styles[rd.var32()? as usize];
                    f.screens[s].set(idx, &[gid, st[0], st[1], st[2], st[3], st[4]]);
                }
            }
            f.cursor = (cr, cc);
        }
        _ => return Err(Error::Corrupt),
    }
    Ok(())
}
