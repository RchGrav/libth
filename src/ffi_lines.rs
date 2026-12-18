//! §17's calls for logical text: themes, hyperlinks, logical spans and
//! lines in the writer; line versions, glyphs and the reflowed viewport in
//! the reader. Kept apart from `ffi.rs` so each file reads whole.

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_int};

use crate::calls::Calls;
use crate::ffi::{bytes_of, code, shared, style_in, style_out, th_state, th_style, th_writer, unique};
use crate::ffi_reader::th_reader;
use crate::lines::THEME_LEN;
use crate::text::{GlyphRef, LineVersion};
use crate::Error;

#[repr(C)]
pub struct th_glyph {
    pub utf8: *const c_char,
    pub utf8_len: u16,
    pub display_width: u8,
    pub style: th_style,
}

#[repr(C)]
pub struct th_text_edit {
    pub start_glyph: u64,
    pub removed_glyphs: u64,
    pub inserted_glyphs: *const th_glyph,
    pub inserted_count: usize,
    pub theme_id: u32,
    pub cursor_glyph: u64,
}

#[repr(C)]
pub struct th_theme {
    pub fg_rgb: [u8; 3],
    pub bg_rgb: [u8; 3],
    pub cursor_rgb: [u8; 3],
    pub palette_rgb: [u8; 768],
}

#[repr(C)]
pub struct th_hyperlink {
    pub id_param: *const c_char,
    pub id_param_len: usize,
    pub uri: *const c_char,
    pub uri_len: usize,
}

#[repr(C)]
pub struct th_line_info {
    pub line_id: u64,
    pub version: u64,
    pub run_id: u64,
    pub span_id: u64,
    pub first_ns: u64,
    pub observed_ns: u64,
    pub glyph_count: u64,
    pub byte_length: u64,
    pub cursor_glyph: u64,
    pub source: c_int,
    pub ending: c_int,
}

fn when(at_ns: u64) -> Option<u64> {
    (at_ns != u64::MAX).then_some(at_ns) // TH_NO_TIME: the latest
}

#[no_mangle]
pub unsafe extern "C" fn th_register_theme(w: *mut th_writer, theme: *const th_theme, theme_id_out: *mut u32) -> c_int {
    code((|| {
        let (w, t) = (unique(w)?, shared(theme)?);
        let mut bytes = [0u8; THEME_LEN];
        bytes[0..3].copy_from_slice(&t.fg_rgb);
        bytes[3..6].copy_from_slice(&t.bg_rgb);
        bytes[6..9].copy_from_slice(&t.cursor_rgb);
        bytes[9..].copy_from_slice(&t.palette_rgb);
        *unique(theme_id_out)? = w.w.register_theme(&bytes)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_register_hyperlink(w: *mut th_writer, link: *const th_hyperlink, hyperlink_id_out: *mut u32) -> c_int {
    code((|| {
        let (w, l) = (unique(w)?, shared(link)?);
        *unique(hyperlink_id_out)? = w.w.register_hyperlink(bytes_of(l.id_param, l.id_param_len)?, bytes_of(l.uri, l.uri_len)?)?;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_begin_logical_span(w: *mut th_writer, time_ns: u64, span_id_out: *mut u64) -> c_int {
    code((|| {
        let id = unique(w)?.w.begin_logical_span(time_ns)?;
        if let Some(out) = span_id_out.as_mut() {
            *out = id;
        }
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_begin_line(w: *mut th_writer, time_ns: u64, source: c_int, line_id_out: *mut u64) -> c_int {
    code((|| {
        let source = u8::try_from(source).map_err(|_| Error::InvalidArg)?;
        let id = unique(w)?.w.begin_line(time_ns, source)?;
        *unique(line_id_out)? = id;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_edit_line(w: *mut th_writer, time_ns: u64, line_id: u64, edit: *const th_text_edit) -> c_int {
    code((|| {
        let (w, e) = (unique(w)?, shared(edit)?);
        let given = if e.inserted_count == 0 { &[][..] } else { std::slice::from_raw_parts(shared(e.inserted_glyphs)? as *const th_glyph, e.inserted_count) };
        let mut glyphs = Vec::with_capacity(given.len());
        for g in given {
            glyphs.push(GlyphRef { text: bytes_of(g.utf8, g.utf8_len as usize)?, width: g.display_width, style: style_in(&g.style) });
        }
        w.w.edit_line(time_ns, line_id, e.start_glyph, e.removed_glyphs, &glyphs, e.theme_id, e.cursor_glyph)
    })())
}

/// The line's newest version stays its own: see `Writer::keep_line`.
#[no_mangle]
pub unsafe extern "C" fn th_keep_line(w: *mut th_writer, line_id: u64) -> c_int {
    code(unique(w).and_then(|w| w.w.keep_line(line_id)))
}

#[no_mangle]
pub unsafe extern "C" fn th_end_line(w: *mut th_writer, time_ns: u64, line_id: u64, ending: c_int) -> c_int {
    code((|| {
        let ending = u8::try_from(ending).map_err(|_| Error::InvalidArg)?;
        unique(w)?.w.end_line(time_ns, line_id, ending)
    })())
}

/// Writes what is held without committing it: §17's `th_flush`.
#[no_mangle]
pub unsafe extern "C" fn th_flush(w: *mut th_writer) -> c_int {
    code((|| unique(w)?.w.archive()?.flush_lines())())
}

/// The first and last line id the archive holds. `TH_ERR_NOT_FOUND` when
/// it holds none. (Filled in: a scrollback needs to know where its lines
/// begin and end, and §17 has no call that says.)
#[no_mangle]
pub unsafe extern "C" fn th_reader_line_range(r: *const th_reader, first_out: *mut u64, last_out: *mut u64) -> c_int {
    code((|| {
        let (first, last) = shared(r)?.r.line_range()?.ok_or(Error::NotFound)?;
        *unique(first_out)? = first;
        *unique(last_out)? = last;
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_get_line_version(r: *mut th_reader, line_id: u64, at_time_ns: u64, info_out: *mut th_line_info) -> c_int {
    code((|| {
        let r = unique(r)?;
        let v: LineVersion = r.r.line_version(line_id, when(at_time_ns))?;
        let metas = r.r.line_metas(&v)?;
        *unique(info_out)? = th_line_info {
            line_id: v.line_id,
            version: v.version,
            run_id: v.run_id,
            span_id: v.span_id,
            first_ns: v.first_ns,
            observed_ns: v.observed_ns,
            glyph_count: metas.len() as u64,
            byte_length: metas.iter().map(|g| g.len as u64).sum(),
            cursor_glyph: v.cursor_glyph,
            source: v.source as c_int,
            ending: v.ending as c_int,
        };
        Ok(())
    })())
}

/// Glyphs of one version of a line. Their text is lent: it is good until
/// the next call on `r`.
#[no_mangle]
pub unsafe extern "C" fn th_read_line_glyphs(r: *mut th_reader, line_id: u64, version: u64, start_glyph: u64, max_glyphs: usize, glyphs_out: *mut th_glyph, count_out: *mut usize) -> c_int {
    code((|| {
        let r = unique(r)?;
        let count = unique(count_out)?;
        let v = r.r.line_version_number(line_id, version)?;
        let glyphs = r.r.line_glyphs(&v, start_glyph, max_glyphs)?;
        if !glyphs.is_empty() && glyphs_out.is_null() {
            return Err(Error::InvalidArg);
        }
        r.lent = glyphs.iter().flat_map(|g| g.text.iter().copied()).collect();
        let mut at = 0;
        for (i, g) in glyphs.iter().enumerate() {
            *glyphs_out.add(i) = th_glyph { utf8: r.lent.as_ptr().add(at).cast(), utf8_len: g.text.len() as u16, display_width: g.width, style: style_out(&g.style) };
            at += g.text.len();
        }
        *count = glyphs.len();
        Ok(())
    })())
}

/// The latest text of a logical line, borrowed until the next line read.
#[no_mangle]
pub unsafe extern "C" fn th_read_line_text(r: *mut th_reader, line_id: u64, text: *mut *const c_char, len: *mut usize) -> c_int {
    code((|| {
        let (r, text, len) = (unique(r)?, unique(text)?, unique(len)?);
        let line = r.r.line_version(line_id, None)?;
        r.lent = r.r.line_text(&line)?;
        *text = r.lent.as_ptr().cast();
        *len = r.lent.len();
        Ok(())
    })())
}

/// Where each visual row of a line starts at `width` columns, as the line
/// was at `at_time_ns`. `*count_out` is how many rows it has; at most
/// `max` starts are written. (Filled in: scrolling a reflowed scrollback a
/// row at a time needs the rows of the line above, and §17 has no call.)
#[no_mangle]
pub unsafe extern "C" fn th_line_rows(r: *mut th_reader, line_id: u64, at_time_ns: u64, width: u32, starts_out: *mut u64, max: usize, count_out: *mut usize) -> c_int {
    code((|| {
        let r = unique(r)?;
        let v = r.r.line_version(line_id, when(at_time_ns))?;
        let starts = r.r.line_rows(&v, width)?;
        for (i, s) in starts.iter().take(max).enumerate() {
            *unique(starts_out.add(i))? = *s;
        }
        *unique(count_out)? = starts.len();
        Ok(())
    })())
}

/// §8: lines laid out at `width` by `height` into `viewport_out`, which is
/// replaced. With `anchor_line_id` 0 the newest line ends at the bottom
/// row; otherwise the row holding `anchor_glyph` of that line is the top.
#[no_mangle]
pub unsafe extern "C" fn th_layout_viewport(r: *mut th_reader, anchor_line_id: u64, anchor_glyph: u64, width: u32, height: u32, at_time_ns: u64, viewport_out: *mut th_state) -> c_int {
    code((|| {
        let (r, out) = (unique(r)?, unique(viewport_out)?);
        out.state = r.r.layout_viewport(anchor_line_id, anchor_glyph, width, height, when(at_time_ns))?;
        Ok(())
    })())
}

/// The time a player shows at a playhead, on the beat schedule (A19).
#[no_mangle]
pub unsafe extern "C" fn th_reader_beat_time(r: *mut th_reader, playhead_ns: u64, time_out: *mut u64) -> c_int {
    code((|| {
        let r = unique(r)?;
        *unique(time_out)? = r.r.beat_time(playhead_ns)?;
        Ok(())
    })())
}

/// The lines a player shows at `time_ns`, a time `th_reader_beat_time`
/// gave, laid out as `th_layout_viewport` does with anchor line 0.
#[no_mangle]
pub unsafe extern "C" fn th_layout_played(r: *mut th_reader, width: u32, height: u32, time_ns: u64, spread: bool, viewport_out: *mut th_state) -> c_int {
    code((|| {
        let (r, out) = (unique(r)?, unique(viewport_out)?);
        out.state = r.r.layout_played(width, height, time_ns, spread)?;
        Ok(())
    })())
}

/// Layout and scrollbar at the same temporal cut.
#[no_mangle]
pub unsafe extern "C" fn th_layout_playback(r: *mut th_reader, width: u32, height: u32, time_ns: u64, spread: bool,
    out: *mut th_state, count: *mut u64, up: *mut u64) -> c_int {
    code((|| {
        let r = unique(r)?;
        let frame = r.r.line_frame(time_ns, spread)?;
        unique(out)?.state = r.viewport.layout(&mut r.r, width, height, frame)?;
        (*unique(count)?, *unique(up)?) = r.viewport.scrollbar();
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_lines_wheel(r: *mut th_reader, delta: i32, changed: *mut bool) -> c_int {
    code((|| {
        *unique(changed)? = unique(r)?.viewport.wheel(delta);
        Ok(())
    })())
}
