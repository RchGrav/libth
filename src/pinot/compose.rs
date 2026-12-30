//! Section 5.1 viewport composition, dynamic `W_play` soft-wrapping with East Asian
//! wide-grapheme handling, top-down `Y_spatial` placement, resize anchor preservation,
//! and zero-heap 64-bit FNV-1a row-hash shift detection.

use super::color::attr;
use super::glyphs::GlyphTable;
use super::layers::{CursorState, Screen, SpatialState, L_ATTR, L_BG, L_FG, L_GLYPH, L_LINK, L_UL_COLOR};
use super::logical::{LineRecord, StyleSpan};
use unicode_width::UnicodeWidthChar;

/// Composed playback viewport ready for rendering, ANSI emission, or text search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposedView {
    pub screen: Screen,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_flags: u8,
    pub y_spatial: u16,
    pub visible_spatial: u16,
    pub r_wrapped: usize,
}

/// Abstract read access to `LOGICAL_ARENA` (with optional player CoW overlay).
pub trait LogicalView {
    fn line_at(&self, id: usize) -> Option<&LineRecord>;
}

impl LogicalView for super::logical::LogicalArena {
    fn line_at(&self, id: usize) -> Option<&LineRecord> {
        self.lines.get(id)
    }
}

/// One soft-wrapped visual slice of a `LineRecord`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrappedRow<'a> {
    pub line_id: u64,
    pub byte_start: usize,
    pub byte_end: usize,
    pub text: &'a str,
    pub spans: &'a [StyleSpan],
}

/// Soft-wrap `line` to `w_play` columns using Unicode display width.
/// Width-2 CJK/emoji that cannot fit in 1 remaining column wrap cleanly to the next row.
pub fn wrap_line<'a>(
    line_id: u64,
    line: &'a LineRecord,
    w_play: u16,
    clamp_bytes: Option<usize>,
) -> Vec<WrappedRow<'a>> {
    let mut rows = Vec::new();
    wrap_into(&mut rows, line_id, line, w_play, clamp_bytes);
    rows
}

pub(crate) fn wrap_into<'a>(
    out: &mut Vec<WrappedRow<'a>>,
    line_id: u64,
    line: &'a LineRecord,
    w_play: u16,
    clamp_bytes: Option<usize>,
) {
    out.clear();
    let w = usize::from(w_play.max(1));
    let limit = clamp_bytes.map_or(line.text.len(), |b| b.min(line.text.len()));
    let mut end = limit;
    while end > 0 && !line.text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &line.text[..end];
    // UTF-8 byte length bounds display width, including wide characters.
    if end <= w {
        out.push(WrappedRow { line_id, byte_start: 0, byte_end: end, text: slice, spans: &line.spans });
        return;
    }
    let mut row_start = 0usize;
    let mut col = 0usize;
    for (idx, ch) in slice.char_indices() {
        let cw = ch.width().unwrap_or(0);
        if cw == 0 {
            continue;
        }
        if col > 0 && col + cw > w {
            out.push(WrappedRow {
                line_id,
                byte_start: row_start,
                byte_end: idx,
                text: &slice[row_start..idx],
                spans: &line.spans,
            });
            row_start = idx;
            col = 0;
        }
        col += cw;
    }
    out.push(WrappedRow {
        line_id,
        byte_start: row_start,
        byte_end: end,
        text: &slice[row_start..end],
        spans: &line.spans,
    });
}

/// Compute `(wrapped_row_offset, col)` for a byte offset inside `line`.
pub fn logical_cursor_pos(line: &LineRecord, byte_offset: u32, w_play: u16) -> (usize, u16) {
    let w = usize::from(w_play.max(1));
    let target = (byte_offset as usize).min(line.text.len());
    let mut row = 0usize;
    let mut col = 0usize;
    for (idx, ch) in line.text.char_indices() {
        if idx >= target {
            break;
        }
        let cw = ch.width().unwrap_or(0);
        if cw == 0 {
            continue;
        }
        if col > 0 && col + cw > w {
            row += 1;
            col = 0;
        }
        col += cw;
        if col >= w {
            row += 1;
            col = 0;
        }
    }
    (row, col.min(w.saturating_sub(1)) as u16)
}

/// Compose `(LOGICAL_ARENA, SPATIAL_ARENA)` into a `(h_play, w_play)` `Screen`.
#[allow(clippy::too_many_arguments)]
pub fn compose_viewport(
    logical: &dyn LogicalView,
    logical_head: u64,
    tail_bytes: u32,
    spatial: &SpatialState,
    glyphs: &mut GlyphTable,
    w_play: u16,
    h_play: u16,
    scroll_up: usize,
    x_pan: u16,
) -> ComposedView {
    let mut out = Screen::new(h_play, w_play);
    if spatial.alt_screen() {
        blit_spatial_from(&mut out, &spatial.grid, 0, 0, h_play, x_pan);
        let (cr, cc, cf) = match spatial.cursor {
            CursorState::Spatial { row, col, flags } => (
                row.min(h_play.saturating_sub(1)),
                col.saturating_sub(x_pan).min(w_play.saturating_sub(1)),
                flags,
            ),
            CursorState::Logical { flags, .. } => (0, 0, flags),
        };
        return ComposedView {
            screen: out,
            cursor_row: cr,
            cursor_col: cc,
            cursor_flags: cf,
            y_spatial: 0,
            visible_spatial: h_play.min(spatial.h_spatial),
            r_wrapped: 0,
        };
    }

    let pinned = spatial.pinned_bottom();
    let h_play_u = usize::from(h_play);
    let sp_h_u = usize::from(spatial.h_spatial);
    let h_logical = usize::from(h_play.saturating_sub(spatial.h_spatial));
    // A hard line ending leaves the cursor on an unwritten row. This
    // consumes viewport space without appending a synthetic PNLG line.
    let next = spatial.h_spatial == 0 && spatial.cursor.after_line(
        logical_head.checked_sub(1).and_then(|id| logical.line_at(id as usize)), tail_bytes);
    let h_logical = h_logical.saturating_sub(usize::from(next && scroll_up == 0));
    let scroll_up = scroll_up.saturating_sub(usize::from(next));
    let mut tail_line_wrap_count = 0usize;
    let mut tail_line_ref: Option<&LineRecord> = None;
    let mut need_rows = if pinned {
        h_logical + scroll_up
    } else {
        (h_play_u + scroll_up).saturating_sub(sp_h_u)
    };
    let mut collected = Vec::with_capacity(h_logical.min(128));
    let mut rows = Vec::new();
    let mut r_wrapped = 0usize;

    let mut id = logical_head as usize;
    while id > 0 {
        id -= 1;
        let Some(line) = logical.line_at(id) else {
            continue;
        };
        if line.truncated {
            continue;
        }
        // PNLG may already contain a future hard break and suffix.
        let clamp = if id + 1 == logical_head as usize {
            Some(tail_bytes as usize)
        } else {
            None
        };
        wrap_into(&mut rows, id as u64, line, w_play, clamp);
        if id + 1 == logical_head as usize {
            tail_line_wrap_count = rows.len();
            tail_line_ref = Some(line);
        }
        r_wrapped += rows.len();
        if collected.len() < need_rows {
            let take = rows.len().min(need_rows - collected.len());
            for r in rows.drain(..).rev().take(take) {
                collected.push(r);
            }
        } else if r_wrapped >= h_logical + scroll_up {
            need_rows = 0;
        }
        let enough = if pinned {
            need_rows == 0 && r_wrapped >= h_logical
        } else {
            collected.len() >= need_rows && r_wrapped + sp_h_u >= h_play_u + scroll_up
        };
        if enough {
            break;
        }
    }

    let (skip, vis_end, y_spatial, sp_src_top, visible_spatial) = if pinned {
        let s = scroll_up.min(collected.len());
        let src_top = spatial.h_spatial.saturating_sub(h_play);
        let y_sp = h_logical as u16;
        let vis_sp = spatial.h_spatial.saturating_sub(src_top).min(h_play.saturating_sub(y_sp));
        (s, collected.len(), y_sp, src_top, vis_sp)
    } else {
        let total = r_wrapped + sp_h_u;
        let eff_scroll = scroll_up.min(total.saturating_sub(h_play_u));
        let v_end = total - eff_scroll;
        let v_start = if total <= h_play_u { 0 } else { v_end - h_play_u };
        let log_end = v_end.min(r_wrapped);
        let log_start = v_start.min(r_wrapped);
        let log_count = log_end.saturating_sub(log_start);
        let s = r_wrapped.saturating_sub(log_end).min(collected.len());
        let end = (s + log_count).min(collected.len());
        let y_sp = (end - s) as u16;
        let src_top = v_start.saturating_sub(r_wrapped) as u16;
        let vis_sp = v_end.saturating_sub(v_start.max(r_wrapped)) as u16;
        (s, end, y_sp, src_top, vis_sp)
    };
    let vis = &collected[skip..vis_end];
    for (r_idx, wr) in vis.iter().rev().enumerate() {
        render_wrapped_row(&mut out, r_idx as u16, wr, glyphs);
    }

    if visible_spatial > 0 && y_spatial < h_play {
        blit_spatial_from(&mut out, &spatial.grid, sp_src_top, y_spatial, visible_spatial, x_pan);
    }

    let (cr, cc, cf) = match spatial.cursor {
        CursorState::Spatial { row, col, flags } => {
            let in_view = row >= sp_src_top && row < sp_src_top.saturating_add(visible_spatial);
            let rel = row.saturating_sub(sp_src_top);
            (
                y_spatial.saturating_add(rel).min(h_play.saturating_sub(1)),
                col.saturating_sub(x_pan).min(w_play.saturating_sub(1)),
                if in_view { flags } else { 0 },
            )
        }
        CursorState::Logical { byte_offset, flags } => {
            if next {
                ((vis.len() as u16).min(h_play.saturating_sub(1)), 0, flags)
            } else if let Some(tl) = tail_line_ref {
                let (lr, lc) = logical_cursor_pos(tl, byte_offset, w_play);
                let rel_row = (vis.len() + skip + lr).saturating_sub(tail_line_wrap_count);
                let r = rel_row.min(usize::from(h_play.saturating_sub(1))) as u16;
                (r, lc.min(w_play.saturating_sub(1)), flags)
            } else {
                (0, 0, flags)
            }
        }
    };

    ComposedView {
        screen: out,
        cursor_row: cr,
        cursor_col: cc,
        cursor_flags: cf,
        y_spatial,
        visible_spatial,
        r_wrapped,
    }
}

/// A zero-width mark extends the previous grapheme without advancing the pen.
pub(super) fn combine(grid: &mut Screen,row:u16,end:u16,ch:char,glyphs:&mut GlyphTable) -> bool {
    let Some(mut col) = end.checked_sub(1) else { return false };
    if col>0 && grid.get_cell(row,col)[3] & attr::WIDE_TRAIL !=0 { col-=1; }
    let mut cell=grid.get_cell(row,col);
    if cell[0]==0 { return false; }
    let mut text=glyphs.resolve(cell[0]).to_owned();
    text.push(ch);
    cell[0]=glyphs.intern(&text);
    grid.set_cell(row,col,cell);
    true
}

pub(crate) fn render_wrapped_row(out: &mut Screen, row: u16, wr: &WrappedRow<'_>, glyphs: &mut GlyphTable) {
    let w = out.cols;
    let mut col = 0u16;
    for (rel, ch) in wr.text.char_indices() {
        let cw = ch.width().unwrap_or(0) as u16;
        if cw == 0 {
            combine(out,row,col,ch,glyphs);
            continue;
        }
        if col + cw > w {
            break;
        }
        let abs = (wr.byte_start + rel) as u32;
        let sp = wr.spans.iter().find(|s| abs >= s.offset && abs < s.offset + s.byte_len);
        let (fg, bg, attrs, ul, link) = match sp {
            Some(s) => (s.fg, s.bg, u32::from(s.attrs), s.ul_color, s.link_id),
            None => (0, 0, 0, 0, 0),
        };
        let gid = if ch == ' ' && bg == 0 && attrs == 0 && link == 0 {
            0
        } else {
            let mut buf = [0u8; 4];
            glyphs.intern(ch.encode_utf8(&mut buf))
        };
        if cw == 2 {
            out.set_cell(row, col, [gid, fg, bg, attrs | attr::WIDE_LEAD, ul, link]);
            if col + 1 < w {
                out.set_cell(row, col + 1, [0, fg, bg, attrs | attr::WIDE_TRAIL, ul, link]);
            }
        } else {
            out.set_cell(row, col, [gid, fg, bg, attrs, ul, link]);
        }
        col += cw;
    }
}

fn blit_spatial_from(
    out: &mut Screen,
    src: &Screen,
    src_row_off: u16,
    y_dst: u16,
    max_rows: u16,
    x_pan: u16,
) {
    let copy_r = max_rows
        .min(src.rows.saturating_sub(src_row_off))
        .min(out.rows.saturating_sub(y_dst));
    let copy_c = out.cols.min(src.cols.saturating_sub(x_pan));
    if copy_c == 0 || copy_r == 0 {
        return;
    }
    for row in 0..copy_r {
        let i = out.idx(y_dst + row, 0);
        let j = src.idx(src_row_off + row, x_pan);
        let w = usize::from(copy_c);
        out.data[i..i + w].copy_from_slice(&src.data[j..j + w]);
    }
}

/// Capture `(line_id, byte_offset)` at visual row 0 when `scroll_up > 0` before resizing `w_play`.
pub fn capture_resize_anchor(
    logical: &dyn LogicalView,
    logical_head: u64,
    tail_bytes: u32,
    h_logical: u16,
    w_play: u16,
    scroll_up: usize,
) -> Option<(u64, usize)> {
    let target_from_end = usize::from(h_logical) + scroll_up;
    if target_from_end == 0 {
        return None;
    }
    let mut seen = 0usize;
    let mut id = logical_head as usize;
    while id > 0 {
        id -= 1;
        let Some(line) = logical.line_at(id) else { continue };
        if line.truncated { continue; }
        let clamp = if id + 1 == logical_head as usize { Some(tail_bytes as usize) } else { None };
        let rows = wrap_line(id as u64, line, w_play, clamp);
        if seen + rows.len() >= target_from_end {
            let idx = rows.len() - (target_from_end - seen);
            return Some((id as u64, rows[idx].byte_start));
        }
        seen += rows.len();
    }
    None
}

/// Recompute `scroll_up` after resizing `w_play` so `anchor` stays pinned at row 0.
pub fn resolve_scroll_for_anchor(
    logical: &dyn LogicalView,
    logical_head: u64,
    tail_bytes: u32,
    h_logical: u16,
    new_w_play: u16,
    anchor: (u64, usize),
) -> usize {
    let mut from_end = 0usize;
    let mut id = logical_head as usize;
    while id > 0 {
        id -= 1;
        let Some(line) = logical.line_at(id) else { continue };
        if line.truncated { continue; }
        let clamp = if id + 1 == logical_head as usize { Some(tail_bytes as usize) } else { None };
        let rows = wrap_line(id as u64, line, new_w_play, clamp);
        if id as u64 == anchor.0 {
            let hit = rows
                .iter()
                .rposition(|r| r.byte_start <= anchor.1)
                .unwrap_or(0);
            let rows_from_anchor_to_end = from_end + (rows.len() - hit);
            return rows_from_anchor_to_end.saturating_sub(usize::from(h_logical));
        }
        from_end += rows.len();
    }
    0
}

/// Join consecutive physical rows (`wraps[r] == true`) into one unwrapped `LineRecord`.
pub fn rows_to_line_record(
    screen: &Screen,
    glyphs: &GlyphTable,
    r_start: u16,
    r_end: u16,
    hard_newline: bool,
) -> LineRecord {
    let mut rec = LineRecord::plain("", hard_newline);
    for r in r_start..=r_end.min(screen.rows.saturating_sub(1)) {
        let mut last_used = 0u16;
        if r == r_end {
            for c in (0..screen.cols).rev() {
                let cell = screen.get_cell(r, c);
                if cell[L_GLYPH] != 0 || cell[L_BG] != 0 || cell[L_ATTR] != 0 || cell[L_LINK] != 0 {
                    last_used = c + 1;
                    break;
                }
            }
        } else {
            last_used = screen.cols;
        }
        for c in 0..last_used {
            let cell = screen.get_cell(r, c);
            if (cell[L_ATTR] & attr::WIDE_TRAIL) != 0 {
                continue;
            }
            let text = if cell[L_GLYPH] == 0 {
                " "
            } else {
                glyphs.resolve(cell[L_GLYPH])
            };
            let style = StyleSpan {
                offset: 0,
                byte_len: 0,
                fg: cell[L_FG],
                bg: cell[L_BG],
                attrs: (cell[L_ATTR] & 0x07ff) as u16,
                ul_color: cell[L_UL_COLOR],
                link_id: cell[L_LINK],
            };
            rec.push_styled(text, style);
        }
    }
    rec
}

/// Find the nearest three consecutive rows matching the previous console
/// tail. Verify the cells after hashing, including the wrap boundary.
pub fn detect_fnv_shift(prev: &Screen, curr: &Screen, bot: u16) -> Option<u16> {
    if prev.cols != curr.cols || bot < 3 || bot >= prev.rows || bot >= curr.rows { return None; }
    let hashes = [prev.row_hash64(bot), prev.row_hash64(bot - 1), prev.row_hash64(bot - 2)];
    for shift in 0..=bot - 2 {
        if (0..3).all(|i| {
            let old = bot - i;
            let new = old - shift;
            hashes[i as usize] == curr.row_hash64(new)
                && prev.wraps[old as usize] == curr.wraps[new as usize]
                && (0..prev.cols).all(|c| prev.get_cell(old, c) == curr.get_cell(new, c))
        }) {
            return (shift != 0).then_some(shift);
        }
    }
    None
}
