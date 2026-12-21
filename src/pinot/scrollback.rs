//! Section 4.2 scrollback stream (`PRIMARY_HISTORY` / `REGION_EVICT`),
//! Hybrid-Composer `footer_rows = N` automatic detection, `AppBoundary`
//! `inherited_rows`, and `scroll_up` footer slide-out view composition.

use super::layers::{RowData, Screen, NUM_LAYERS};
use super::rle::{apply_plane_xor, encode_plane_xor};
use super::{get_varint, put_varint, ScrollKind};
use crate::{Error, Result};

/// One scroll event recorded with its beat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrollSlice {
    pub top: u16,
    pub bot: u16,
    /// Positive = scrolled upward, negative = scrolled downward.
    pub k: i16,
    pub kind: ScrollKind,
    /// Offset into the owning `ScrollbackStream` slice list (or evict buffer).
    pub evict_offset: u64,
    pub keyframe_epoch: u32,
    pub wrap_mask: Vec<u8>,
    /// Optional planar XOR patch restoring `b_prev` rows overwritten in the same
    /// beat prior to scrolling (so `PRIMARY_HISTORY` keeps printed lines while
    /// backward `Unshift` recovers `b_prev` bit-for-bit).
    pub unshift_patch: Vec<u8>,
}

impl ScrollSlice {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.top.to_le_bytes());
        out.extend_from_slice(&self.bot.to_le_bytes());
        out.extend_from_slice(&self.k.to_le_bytes());
        out.push(self.kind as u8);
        put_varint(out, self.evict_offset);
        put_varint(out, u64::from(self.keyframe_epoch));
        put_varint(out, self.wrap_mask.len() as u64);
        out.extend_from_slice(&self.wrap_mask);
        put_varint(out, self.unshift_patch.len() as u64);
        out.extend_from_slice(&self.unshift_patch);
    }

    pub fn decode(src: &[u8]) -> Option<(Self, usize)> {
        if src.len() < 7 {
            return None;
        }
        let top = u16::from_le_bytes([src[0], src[1]]);
        let bot = u16::from_le_bytes([src[2], src[3]]);
        let k = i16::from_le_bytes([src[4], src[5]]);
        let kind = ScrollKind::from_u8(src[6])?;
        let mut off = 7;
        let (evict_offset, n) = get_varint(&src[off..])?;
        off += n;
        let (epoch, n) = get_varint(&src[off..])?;
        off += n;
        let (wlen, n) = get_varint(&src[off..])?;
        off += n;
        let wlen = usize::try_from(wlen).ok()?;
        if off + wlen > src.len() {
            return None;
        }
        let wrap_mask = src[off..off + wlen].to_vec();
        off += wlen;
        let (plen, n) = get_varint(&src[off..])?;
        off += n;
        let plen = usize::try_from(plen).ok()?;
        if off + plen > src.len() {
            return None;
        }
        let unshift_patch = src[off..off + plen].to_vec();
        off += plen;
        Some((
            Self {
                top,
                bot,
                k,
                kind,
                evict_offset,
                keyframe_epoch: epoch as u32,
                wrap_mask,
                unshift_patch,
            },
            off,
        ))
    }
}

/// Evicted row batch tagged with its originating `keyframe_epoch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvictedBatch {
    pub kind: ScrollKind,
    pub keyframe_epoch: u32,
    pub rows: Vec<RowData>,
}

/// Encode a single `RowData` compactly with Section 4.3 planar RLE per active layer.
pub fn encode_row_data(row: &RowData, out: &mut Vec<u8>) {
    out.extend_from_slice(&row.cols.to_le_bytes());
    let mut flags = u8::from(row.wrapped);
    let mut lmask = 0u8;
    let mut plane_max = [0usize; NUM_LAYERS];
    for (l, vals) in row.layers.iter().enumerate() {
        if let Some(&mv) = vals.iter().max() {
            if mv != 0 {
                lmask |= 1 << l;
                plane_max[l] = ((32 - mv.leading_zeros()) as usize).div_ceil(8);
            }
        }
    }
    flags |= lmask << 1;
    out.push(flags);
    let cols = usize::from(row.cols);
    let mut plane_buf = Vec::new();
    for (l, &pcount) in plane_max.iter().enumerate() {
        if (lmask & (1 << l)) == 0 {
            continue;
        }
        out.push(pcount as u8);
        for p in 0..pcount {
            plane_buf.clear();
            plane_buf.resize(cols, 0);
            for (c, &v) in row.layers[l].iter().take(cols).enumerate() {
                plane_buf[c] = ((v >> (p * 8)) & 0xff) as u8;
            }
            let mut enc = Vec::new();
            encode_plane_xor(&plane_buf, &mut enc);
            put_varint(out, enc.len() as u64);
            out.extend_from_slice(&enc);
        }
    }
}

/// Decode a single `RowData` encoded by `encode_row_data`.
pub fn decode_row_data(src: &[u8]) -> Result<(RowData, usize)> {
    if src.len() < 3 {
        return Err(Error::Corrupt);
    }
    let cols = u16::from_le_bytes([src[0], src[1]]);
    let flags = src[2];
    let wrapped = (flags & 1) != 0;
    let lmask = (flags >> 1) & 0x3f;
    let mut off = 3usize;
    let mut layers: [Vec<u32>; NUM_LAYERS] = std::array::from_fn(|_| Vec::new());
    let ncols = usize::from(cols);
    let mut plane_buf = Vec::new();
    for (l, slot) in layers.iter_mut().enumerate() {
        if (lmask & (1 << l)) == 0 {
            continue;
        }
        let pcount = *src.get(off).ok_or(Error::Corrupt)? as usize;
        off += 1;
        if pcount > 4 {
            return Err(Error::Corrupt);
        }
        let mut vals = vec![0u32; ncols];
        for p in 0..pcount {
            let (elen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let elen = usize::try_from(elen).map_err(|_| Error::Corrupt)?;
            if off + elen > src.len() {
                return Err(Error::Corrupt);
            }
            plane_buf.clear();
            plane_buf.resize(ncols, 0);
            apply_plane_xor(&mut plane_buf, &src[off..off + elen])?;
            off += elen;
            for (c, &b) in plane_buf.iter().enumerate() {
                vals[c] |= u32::from(b) << (p * 8);
            }
        }
        *slot = vals;
    }
    Ok((RowData { cols, layers, wrapped }, off))
}

/// Encode a `Vec<RowData>` patch (used for `ScrollSlice::unshift_patch`).
pub fn encode_rows_patch(rows: &[RowData]) -> Vec<u8> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    put_varint(&mut out, rows.len() as u64);
    for r in rows {
        encode_row_data(r, &mut out);
    }
    out
}

/// Decode a `Vec<RowData>` patch produced by `encode_rows_patch`.
pub fn decode_rows_patch(src: &[u8]) -> Result<Vec<RowData>> {
    if src.is_empty() {
        return Ok(Vec::new());
    }
    let (cnt, mut off) = get_varint(src).ok_or(Error::Corrupt)?;
    let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
    let mut rows = Vec::with_capacity(cnt);
    for _ in 0..cnt {
        let (r, n) = decode_row_data(&src[off..])?;
        off += n;
        rows.push(r);
    }
    Ok(rows)
}

/// Indexed store for `PRIMARY_HISTORY` and `REGION_EVICT` rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrollbackStream {
    pub batches: Vec<EvictedBatch>,
    /// Primary transcript rows in chronological order (oldest first).
    pub primary_rows: Vec<(u32, RowData)>,
    /// Pre-launch hosting-shell rows skipped by scoped agent history.
    pub inherited_rows: u16,
}

impl ScrollbackStream {
    pub fn push_batch(&mut self, kind: ScrollKind, epoch: u32, rows: Vec<RowData>) -> u64 {
        let idx = self.batches.len() as u64;
        if kind == ScrollKind::PrimaryHistory {
            for row in &rows {
                self.primary_rows.push((epoch, row.clone()));
            }
        }
        self.batches.push(EvictedBatch {
            kind,
            keyframe_epoch: epoch,
            rows,
        });
        idx
    }

    pub fn batch(&self, offset: u64) -> Option<&EvictedBatch> {
        usize::try_from(offset).ok().and_then(|i| self.batches.get(i))
    }

    /// Scoped `PRIMARY_HISTORY` rows excluding `inherited_rows` pre-launch prefix.
    pub fn scoped_primary_len(&self) -> usize {
        self.primary_rows.len().saturating_sub(usize::from(self.inherited_rows))
    }

    /// Slice of `PRIMARY_HISTORY` rows `[before_row.saturating_sub(count) .. before_row]`.
    pub fn primary_slice(&self, before_row: usize, count: usize) -> &[(u32, RowData)] {
        let skip = usize::from(self.inherited_rows).min(self.primary_rows.len());
        let scoped = &self.primary_rows[skip..];
        let end = before_row.min(scoped.len());
        let start = end.saturating_sub(count);
        &scoped[start..end]
    }

    /// Serialize the full `ScrollbackStream` for `PINOT001`'s `PNSB` section.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.inherited_rows.to_le_bytes());
        put_varint(&mut out, self.batches.len() as u64);
        for batch in &self.batches {
            out.push(batch.kind as u8);
            put_varint(&mut out, u64::from(batch.keyframe_epoch));
            put_varint(&mut out, batch.rows.len() as u64);
            for row in &batch.rows {
                encode_row_data(row, &mut out);
            }
        }
        out
    }

    /// Deserialize a `PNSB` section back into `ScrollbackStream` (rebuilding `primary_rows`).
    pub fn decode(src: &[u8]) -> Result<Self> {
        if src.len() < 3 {
            return Err(Error::Corrupt);
        }
        let inherited_rows = u16::from_le_bytes([src[0], src[1]]);
        let (bcnt, mut off) = get_varint(&src[2..]).ok_or(Error::Corrupt)?;
        off += 2;
        let bcnt = usize::try_from(bcnt).map_err(|_| Error::Corrupt)?;
        let mut stream = Self {
            batches: Vec::with_capacity(bcnt),
            primary_rows: Vec::new(),
            inherited_rows,
        };
        for _ in 0..bcnt {
            let kind = ScrollKind::from_u8(*src.get(off).ok_or(Error::Corrupt)?)
                .ok_or(Error::Corrupt)?;
            off += 1;
            let (epoch, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let (rcnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let rcnt = usize::try_from(rcnt).map_err(|_| Error::Corrupt)?;
            let mut rows = Vec::with_capacity(rcnt);
            for _ in 0..rcnt {
                let (row, n) = decode_row_data(&src[off..])?;
                off += n;
                rows.push(row);
            }
            stream.push_batch(kind, epoch as u32, rows);
        }
        Ok(stream)
    }
}

/// Pack `wraps` flags into a compact bitmask byte vector.
pub fn pack_wrap_mask(wraps: &[bool]) -> Vec<u8> {
    if wraps.iter().all(|&w| !w) {
        return Vec::new();
    }
    let mut out = vec![0u8; wraps.len().div_ceil(8)];
    for (i, &w) in wraps.iter().enumerate() {
        if w {
            out[i >> 3] |= 1 << (i & 7);
        }
    }
    out
}

/// Extract `min(|k|, span)` rows evicted from `screen` before shifting `[top..=bot]` by `k`.
pub fn extract_evicted(screen: &Screen, top: u16, bot: u16, k: i32) -> (Vec<RowData>, Vec<u8>) {
    let span = usize::from(bot.saturating_sub(top)) + 1;
    let count = (k.unsigned_abs() as usize).min(span);
    let mut rows = Vec::with_capacity(count);
    let mut wraps = Vec::with_capacity(count);
    if k > 0 {
        for r in top..top + count as u16 {
            let rd = screen.extract_row(r);
            wraps.push(rd.wrapped);
            rows.push(rd);
        }
    } else if k < 0 {
        let start = bot + 1 - count as u16;
        for r in start..=bot {
            let rd = screen.extract_row(r);
            wraps.push(rd.wrapped);
            rows.push(rd);
        }
    }
    (rows, pack_wrap_mask(&wraps))
}

/// Section 4.2 reversible backward `Unshift`:
/// Given `work = B_t ^ Delta_t`, shift `[top..=bot]` backward by `-k` and restore
/// `evicted[0 .. min(|k|, span)]` into the vacated edge rows.
/// In Hybrid-Composer mode (`top = 0, bot = H - 1`), rows `[H .. rows - 1]` are untouched.
pub fn unshift_rows(work: &mut Screen, top: u16, bot: u16, k: i32, evicted: &[RowData]) {
    if k == 0 || top > bot || bot >= work.rows {
        return;
    }
    let span = usize::from(bot - top) + 1;
    let count = (k.unsigned_abs() as usize).min(span);
    work.shift_rows(top, bot, -k);
    if k > 0 {
        for (i, row) in evicted.iter().take(count).enumerate() {
            work.write_row(top + i as u16, row);
        }
    } else {
        let start = bot + 1 - count as u16;
        for (i, row) in evicted.iter().take(count).enumerate() {
            work.write_row(start + i as u16, row);
        }
    }
}

/// Section 4.2(c) dual-buffer 64-bit row-fingerprint correlation.
/// When `K_vt == 0` (pure CUP redraw without DECSTBM or `\n`), detect
/// `hash_curr[0..H-K] == hash_prev[K..H]` (`>= 2` non-blank matching rows)
/// above an unshifted bottom `N = rows - H` band (`1 <= N <= rows / 2`).
/// Returns `Some((footer_rows, scroll_k))`.
pub fn detect_cup_shift(prev: &Screen, curr: &Screen) -> Option<(u16, i16)> {
    let rows = prev.rows;
    if rows < 4 || rows != curr.rows || prev.cols != curr.cols {
        return None;
    }
    let hp: Vec<u64> = (0..rows).map(|r| prev.row_hash64(r)).collect();
    let hc: Vec<u64> = (0..rows).map(|r| curr.row_hash64(r)).collect();
    let bp: Vec<bool> = (0..rows).map(|r| prev.row_is_blank(r)).collect();
    let bc: Vec<bool> = (0..rows).map(|r| curr.row_is_blank(r)).collect();

    // Find bottom stationary band N (rows that did not move or belong to pinned composer).
    let max_n = rows / 2;
    let mut best: Option<(u16, i16, usize)> = None;
    for n in 1..=max_n {
        let h = rows - n;
        if h < 3 {
            break;
        }
        // Check that at least one bottom row stays non-blank (composer/HUD anchor).
        let footer_non_blank = (h..rows).any(|r| !bp[usize::from(r)] || !bc[usize::from(r)]);
        if !footer_non_blank {
            continue;
        }
        for k in 1..h {
            let mut matched = 0usize;
            let mut ok = true;
            for r in 0..(h - k) {
                let ci = usize::from(r);
                let pi = usize::from(r + k);
                if hc[ci] != hp[pi] {
                    ok = false;
                    break;
                }
                if !bc[ci] {
                    matched += 1;
                }
            }
            if ok && matched >= 2 {
                // Prefer highest match count, then smallest footer band N.
                if best.is_none_or(|(_, _, bm)| matched > bm) {
                    best = Some((n, k as i16, matched));
                }
            }
        }
    }
    best.map(|(n, k, _)| (n, k))
}

/// Compose a scrolled view (`scroll_up = u`) for Hybrid-Composer or Scrollback-Split.
/// At `u == 0`, renders `[B_live[0..H]] ++ [B_live[H..rows]]`.
/// At `u > 0`, scrolls upper transcript back across `PRIMARY_HISTORY` and slides
/// the live `N`-line footer downward off the bottom edge (`visible_footer = max(0, N - u)`).
pub fn compose_scrolled_view(
    live: &Screen,
    history: &ScrollbackStream,
    footer_rows: u16,
    scroll_up: usize,
) -> Screen {
    if scroll_up == 0 {
        return live.clone();
    }
    let rows = live.rows;
    let n = footer_rows.min(rows);
    let h = rows.saturating_sub(n);
    let visible_footer = usize::from(n).saturating_sub(scroll_up);
    let transcript_rows = usize::from(rows) - visible_footer;

    let skip = usize::from(history.inherited_rows).min(history.primary_rows.len());
    let hist = &history.primary_rows[skip..];
    let total_transcript = hist.len() + usize::from(h);
    let live_end = total_transcript.saturating_sub(scroll_up);
    let live_start = live_end.saturating_sub(transcript_rows);

    let mut out = Screen::new(rows, live.cols);
    for r in 0..transcript_rows {
        let src_idx = live_start + r;
        if src_idx < hist.len() {
            out.write_row(r as u16, &hist[src_idx].1);
        } else {
            let live_r = src_idx - hist.len();
            if live_r < usize::from(h) {
                let rd = live.extract_row(live_r as u16);
                out.write_row(r as u16, &rd);
            }
        }
    }
    for fr in 0..visible_footer {
        let src_r = h + (fr as u16);
        let dst_r = (transcript_rows + fr) as u16;
        let rd = live.extract_row(src_r);
        out.write_row(dst_r, &rd);
    }
    // Keep unused layers compact.
    for layer in &mut out.layers {
        layer.reclaim_zero_planes();
    }
    out
}
