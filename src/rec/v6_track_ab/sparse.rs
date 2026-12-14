use super::*;

/// Track B: Entropy audit & sparse MoveWriter opcode compression experiments.
#[derive(Clone, Debug, Default)]
pub struct TrackBSparseReport {
    pub total_raw_bytes: usize,
    pub total_zstd_bytes: usize,
    // Byte shares by category
    pub bytes_literals: usize,
    pub bytes_move: usize,
    pub bytes_set: usize,
    pub bytes_repeat: usize,
    pub bytes_meta: usize,
    // Cursor displacement stats
    pub moves_total: usize,
    pub moves_same_row_small: usize,   // dr==0, 1<=dc<=16
    pub moves_next_row_nonzero: usize, // dr==1, dc!=0
    // Style transition clustering
    pub set_runs_total: usize,
    pub set_runs_multi_layer: usize,
    // Experimental sparse encodings (raw / zstd)
    pub op_style_raw: usize,
    pub op_style_zstd: usize,
    pub short_move_raw: usize,
    pub short_move_zstd: usize,
    pub style_and_short_move_raw: usize,
    pub style_and_short_move_zstd: usize,
    pub split_streams_raw: usize,
    pub split_streams_zstd: usize,
}

fn zlen(b: &[u8], level: i32) -> Result<usize> {
    if b.is_empty() {
        return Ok(0);
    }
    Ok(compress(b, level)?.map_or(b.len(), |v| v.len()))
}

/// Audits the sparse MoveWriter stream inside `arch` and benchmarks Track B optimizations.
pub fn run_track_b_sparse(arch: &HybridArchive, zstd_level: i32) -> Result<TrackBSparseReport> {
    let mut rep = TrackBSparseReport::default();
    let mut orig_moves = Vec::new();
    let mut style_stream = Vec::new();
    let mut short_move_stream = Vec::new();
    let mut both_stream = Vec::new();

    // Split streams: ops+literals, coords, styles, repeats/other
    let (mut sp_ops, mut sp_coords, mut sp_styles, mut sp_args) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());

    let mut style_map: HashMap<StyleTuple, u32> = HashMap::new();
    let mut style_list: Vec<StyleTuple> = vec![[0; 5]];
    style_map.insert([0; 5], 0);

    for ch in &arch.chunks {
        for (si, &(_, off)) in ch.slice_starts.iter().enumerate() {
            let end = ch.slice_starts.get(si + 1).map_or(ch.raw_body.len(), |x| x.1);
            let mut rd = Rd {
                b: &ch.raw_body[..end],
                i: off,
            };
            let _cols = Frame::skip(&mut rd)?;
            let slice_start = rd.i;
            orig_moves.extend_from_slice(&ch.raw_body[slice_start..end]);

            let mut pen = Pen::default();
            let mut pending_set_count = 0usize;

            let flush_style = |pen: &Pen,
                               pending: &mut usize,
                               style_map: &mut HashMap<StyleTuple, u32>,
                               style_list: &mut Vec<StyleTuple>,
                               s_out: &mut Vec<u8>,
                               b_out: &mut Vec<u8>,
                               sp_ops: &mut Vec<u8>,
                               sp_styles: &mut Vec<u8>,
                               rep: &mut TrackBSparseReport| {
                if *pending == 0 {
                    return;
                }
                rep.set_runs_total += 1;
                if *pending > 1 {
                    rep.set_runs_multi_layer += 1;
                }
                let st: StyleTuple = [pen.set[1], pen.set[2], pen.set[3], pen.set[4], pen.set[5]];
                let sid = *style_map.entry(st).or_insert_with(|| {
                    let id = style_list.len() as u32;
                    style_list.push(st);
                    id
                });
                // Emit 1-opcode OP_STYLE (247) + varint sid.
                s_out.push(247);
                put_var(s_out, u64::from(sid));
                b_out.push(247);
                put_var(b_out, u64::from(sid));
                sp_ops.push(247);
                put_var(sp_styles, u64::from(sid));
                *pending = 0;
            };

            while !rd.end() {
                let op_start = rd.i;
                let op = rd.byte()?;
                if (228..=232).contains(&op) {
                    let v = rd.var32()?;
                    pen.set[usize::from(op - OP_SET) + 1] = v;
                    pending_set_count += 1;
                    rep.bytes_set += rd.i - op_start;
                    short_move_stream.extend_from_slice(&ch.raw_body[op_start..rd.i]);
                    continue;
                }
                flush_style(
                    &pen,
                    &mut pending_set_count,
                    &mut style_map,
                    &mut style_list,
                    &mut style_stream,
                    &mut both_stream,
                    &mut sp_ops,
                    &mut sp_styles,
                    &mut rep,
                );
                match op {
                    0..=223 => {
                        rep.bytes_literals += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                    }
                    OP_MOVE => {
                        let dr = unzig(rd.var()?);
                        let dc = unzig(rd.var()?);
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_move += raw_slice.len();
                        rep.moves_total += 1;
                        style_stream.extend_from_slice(raw_slice);
                        sp_ops.push(OP_MOVE);
                        put_var(&mut sp_coords, zig(dr));
                        put_var(&mut sp_coords, zig(dc));
                        if dr == 0 && (1..=16).contains(&dc) {
                            rep.moves_same_row_small += 1;
                            // 1-byte short skip (248..=255 or 2-byte) -> test 1-byte code for 1..=8, 2-byte for 9..=16.
                            let code = 248u8;
                            short_move_stream.push(code);
                            both_stream.push(code);
                            if dc > 8 {
                                short_move_stream.push(dc as u8);
                                both_stream.push(dc as u8);
                            }
                        } else if dr == 1 && dc != 0 {
                            rep.moves_next_row_nonzero += 1;
                            short_move_stream.push(249);
                            put_var(&mut short_move_stream, zig(dc));
                            both_stream.push(249);
                            put_var(&mut both_stream, zig(dc));
                        } else {
                            short_move_stream.extend_from_slice(raw_slice);
                            both_stream.extend_from_slice(raw_slice);
                        }
                    }
                    OP_NEXT_ROW => {
                        rep.bytes_move += 1;
                        rep.moves_total += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                    }
                    OP_REPEAT => {
                        let n = rd.var32()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_repeat += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_ops.push(op);
                        put_var(&mut sp_args, u64::from(n));
                    }
                    OP_SLICE => {
                        rep.bytes_meta += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                        break;
                    }
                    OP_BITMAP_CELL | OP_BITMAP_GS => {
                        // Copy rest of slice verbatim (already optimal bitmap).
                        let rest = &ch.raw_body[op_start..end];
                        style_stream.extend_from_slice(rest);
                        short_move_stream.extend_from_slice(rest);
                        both_stream.extend_from_slice(rest);
                        sp_args.extend_from_slice(rest);
                        break;
                    }
                    OP_EXTRA => {
                        let l = rd.var()? as usize;
                        rd.take(l)?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_args.extend_from_slice(raw_slice);
                    }
                    OP_SCROLL => {
                        for _ in 0..3 {
                            rd.var()?;
                        }
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_ops.push(op);
                        sp_args.extend_from_slice(&raw_slice[1..]);
                    }
                    OP_RESIZE => {
                        rd.var()?;
                        rd.var()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_args.extend_from_slice(raw_slice);
                    }
                    OP_CURSOR | OP_SCREEN => {
                        rd.byte()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_args.extend_from_slice(raw_slice);
                    }
                    OP_BEATS | OP_PAGE | OP_GLYPH => {
                        rd.var()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_ops.push(op);
                        sp_args.extend_from_slice(&raw_slice[1..]);
                    }
                    _ => {
                        rep.bytes_meta += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                    }
                }
            }
        }
    }

    // Serialize style table overhead once.
    let mut st_tbl = Vec::new();
    for st in &style_list {
        for &v in st {
            put_var(&mut st_tbl, u64::from(v));
        }
    }
    style_stream.extend_from_slice(&st_tbl);
    both_stream.extend_from_slice(&st_tbl);

    let mut split_all =
        Vec::with_capacity(sp_ops.len() + sp_coords.len() + sp_styles.len() + sp_args.len() + st_tbl.len());
    split_all.extend_from_slice(&st_tbl);
    split_all.extend_from_slice(&sp_ops);
    split_all.extend_from_slice(&sp_coords);
    split_all.extend_from_slice(&sp_styles);
    split_all.extend_from_slice(&sp_args);

    rep.total_raw_bytes = orig_moves.len();
    rep.total_zstd_bytes = zlen(&orig_moves, zstd_level)?;
    rep.op_style_raw = style_stream.len();
    rep.op_style_zstd = zlen(&style_stream, zstd_level)?;
    rep.short_move_raw = short_move_stream.len();
    rep.short_move_zstd = zlen(&short_move_stream, zstd_level)?;
    rep.style_and_short_move_raw = both_stream.len();
    rep.style_and_short_move_zstd = zlen(&both_stream, zstd_level)?;
    rep.split_streams_raw = split_all.len();
    rep.split_streams_zstd = zlen(&split_all, zstd_level)?;

    Ok(rep)
}
