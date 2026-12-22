//! C interface for HTML recording export (`include/th_rec.h`).

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_int, CStr};

use crate::ffi::{code, shared, unique};
use crate::ffi_reader::th_reader;
use crate::ffi_rec::{path, th_play};
use crate::rec::html::{Export, HtmlOptions, Theme};
use crate::{Error, Result};

/// A progress report: `ctx` as given, and how much is done, 0 to 99
/// percent, each call higher than the last.
pub type th_progress_fn = Option<unsafe extern "C" fn(ctx: *mut std::ffi::c_void, percent: u32)>;

/// `th_html_export_opts`: extended options for `th_play_export_html_opts_fd`.
#[repr(C)]
pub struct th_html_export_opts {
    pub initial_speed: f64,
    pub initial_font: u16,
    pub cols: u16,
    pub controls: u32,
    pub crt: bool,
    pub autoplay: bool,
    pub loop_playback: bool,
    pub agent_harness: bool,
    pub mouse_reporting: bool,
    pub crt_profile: *const c_char,
    pub crt_params_json: *const c_char,
    pub control_visibility: *const c_char,
    pub presentation_json: *const c_char,
    pub aspect_ratio: *const c_char,
    pub no_filter: bool,
}

unsafe fn opt_cstr(ptr: *const c_char) -> Result<Option<String>> {
    if ptr.is_null() {
        return Ok(None);
    }
    let s = CStr::from_ptr(ptr).to_str().map_err(|_| Error::InvalidArg)?;
    Ok((!s.is_empty()).then(|| s.to_string()))
}

#[allow(clippy::too_many_arguments)]
unsafe fn export_opts(
    p: &mut th_play, archive: *mut th_reader, out: &mut dyn std::io::Write, title: *const c_char,
    theme: *const u8, from_ns: u64, to_ns: u64, level: c_int, crt: bool, cols: u16,
    opts: &HtmlOptions, progress: Option<&dyn Fn(u32)>, chapter: (usize, usize, &str),
) -> Result<()> {
    let title = if title.is_null() { "" } else { CStr::from_ptr(title).to_str().map_err(|_| Error::InvalidArg)? };
    let mut colors = Theme::default();
    if !theme.is_null() {
        let rgb = |i: usize| [0, 1, 2].map(|k| *theme.add(i * 3 + k));
        colors = Theme { foreground: rgb(0), background: rgb(1), palette: std::array::from_fn(|i| rgb(2 + i)) };
    }
    let p = match p {
        th_play::Stored(v)=>v,
        #[cfg(not(feature="player"))]
        th_play::Pinot(_)=>return Err(Error::Unsupported),
        #[cfg(feature="player")]
        th_play::Pinot(n)=>{
            if chapter.1 != 1 || !n.whole_run(from_ns, to_ns) {return Err(Error::InvalidArg)}
            let page = crate::pinot::export::export_options(&n.player.archive,title,&colors,crt,opts)?;
            return out.write_all(page.as_bytes()).map_err(|_|Error::Io);
        }
    };
    let what = Export {
        title,
        theme: &colors,
        range_ns: (from_ns != 0 || to_ns != 0).then_some((from_ns, to_ns)),
        level: (level >= 0).then_some(level),
        page: true,
        crt,
        cols: (cols > 0).then_some(cols),
        progress,
    };
    p.recording.export_chapter(&what, opts, archive.as_mut().map(|a| a.r.committed_through_ns()), chapter, out)
}

/// As `th_play_export_html`, to an open file. The file stays open.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn th_play_export_html_fd(
    p: *mut th_play, archive: *mut th_reader, fd: c_int, title: *const c_char, theme: *const u8,
    from_ns: u64, to_ns: u64, level: c_int, crt: bool, cols: u16,
    progress: th_progress_fn, ctx: *mut std::ffi::c_void,
) -> c_int {
    use std::os::fd::FromRawFd;
    code((|| {
        let p = unique(p)?;
        if fd < 0 {
            return Err(Error::InvalidArg);
        }
        let file = std::mem::ManuallyDrop::new(std::fs::File::from_raw_fd(fd));
        let mut out = std::io::BufWriter::new(&*file);
        let report = |percent: u32| {
            if let Some(f) = progress {
                f(ctx, percent)
            }
        };
        export_opts(
            p, archive, &mut out, title, theme, from_ns, to_ns, level, crt, cols,
            &HtmlOptions::default(), progress.is_some().then_some(&report as &dyn Fn(u32)), (0, 1, ""),
        )?;
        std::io::Write::flush(&mut out).map_err(|_| Error::Io)
    })())
}

/// Extended HTML export to an open file descriptor with playback, control
/// visibility, and terminal behavior metadata options.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn th_play_export_html_opts_fd(
    p: *mut th_play, archive: *mut th_reader, fd: c_int, title: *const c_char, theme: *const u8,
    from_ns: u64, to_ns: u64, level: c_int, opts: *const th_html_export_opts,
    progress: th_progress_fn, ctx: *mut std::ffi::c_void,
) -> c_int {
    th_play_export_html_views_fd(p, archive, fd, title, theme, from_ns, to_ns, level, opts, 0, progress, ctx)
}

/// Return a view mask or zero for an invalid list.
#[no_mangle]
pub unsafe extern "C" fn th_html_views(list: *const c_char) -> u32 {
    opt_cstr(list).ok().flatten().as_deref().and_then(crate::rec::html::parse_views).unwrap_or(0)
}

/// As th_play_export_html_opts_fd, with a selection of display views.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn th_play_export_html_views_fd(
    p: *mut th_play, archive: *mut th_reader, fd: c_int, title: *const c_char, theme: *const u8,
    from_ns: u64, to_ns: u64, level: c_int, opts: *const th_html_export_opts, views: u32,
    progress: th_progress_fn, ctx: *mut std::ffi::c_void,
) -> c_int {
    th_play_export_chapter_fd(p, archive, fd, title, theme, from_ns, to_ns, level, opts, views, progress, ctx, 0, 1, std::ptr::null())
}

/// Borrow the handles during this chapter only. The caller owns the file.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn th_play_export_chapter_fd(
    p: *mut th_play, archive: *mut th_reader, fd: c_int, title: *const c_char, theme: *const u8,
    from_ns: u64, to_ns: u64, level: c_int, opts: *const th_html_export_opts, views: u32,
    progress: th_progress_fn, ctx: *mut std::ffi::c_void, index: usize, count: usize, name: *const c_char,
) -> c_int {
    use std::os::fd::FromRawFd;
    code((|| {
        let p = unique(p)?;
        let opts = shared(opts)?;
        if fd < 0 {
            return Err(Error::InvalidArg);
        }
        let file = std::mem::ManuallyDrop::new(std::fs::File::from_raw_fd(fd));
        let mut out = std::io::BufWriter::new(&*file);
        let report = |percent: u32| {
            if let Some(f) = progress {
                f(ctx, percent)
            }
        };
        let html_opts = HtmlOptions {
            views,
            initial_speed: opts.initial_speed,
            initial_font: Some(opts.initial_font),
            controls: opts.controls,
            autoplay: opts.autoplay,
            loop_playback: opts.loop_playback,
            agent_harness: opts.agent_harness,
            mouse_reporting: opts.mouse_reporting,
            crt_profile: opt_cstr(opts.crt_profile)?,
            crt_params_json: opt_cstr(opts.crt_params_json)?,
            control_visibility: opt_cstr(opts.control_visibility)?,
            presentation_json: opt_cstr(opts.presentation_json)?,
            aspect_ratio: opt_cstr(opts.aspect_ratio)?,
            embed_filter: !opts.no_filter,
        };
        export_opts(
            p, archive, &mut out, title, theme, from_ns, to_ns, level, opts.crt, opts.cols,
            &html_opts, progress.is_some().then_some(&report as &dyn Fn(u32)), (index, count, opt_cstr(name)?.as_deref().unwrap_or("")),
        )?;
        std::io::Write::flush(&mut out).map_err(|_| Error::Io)
    })())
}

/// Writes the recording as one HTML page at `page`.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn th_play_export_html(
    p: *mut th_play, archive: *mut th_reader, page: *const c_char, title: *const c_char,
    theme: *const u8, from_ns: u64, to_ns: u64, level: c_int, crt: bool, cols: u16,
) -> c_int {
    code((|| {
        let p = unique(p)?;
        let mut out = std::io::BufWriter::new(std::fs::File::create(path(page)?).map_err(|_| Error::Io)?);
        export_opts(p, archive, &mut out, title, theme, from_ns, to_ns, level, crt, cols, &HtmlOptions::default(), None, (0, 1, ""))?;
        std::io::Write::flush(&mut out).map_err(|_| Error::Io)
    })())
}

/// Export a portable THBIN006 bundle. Stream chunks to bound memory use.
#[no_mangle]
pub unsafe extern "C" fn th_play_archive_fd(p: *mut th_play, reader: *const th_reader, fd: c_int) -> c_int {
    use crate::io::Storage;
    use crate::rec::{bundle, chunk, file};
    use std::{io::Write, os::fd::FromRawFd};
    code((|| {
        if fd < 0 { return Err(Error::InvalidArg); }
        let mut out = std::mem::ManuallyDrop::new(std::fs::File::from_raw_fd(fd));
        let rec = match unique(p)? {
            th_play::Stored(v)=>&mut v.recording,
            th_play::Pinot(n)=>return out.write_all(&n.player.archive.encode()?).map_err(|_|Error::Io),
        };
        let r = &shared(reader)?.r;
        let mut crc = 0;
        let mut emit = |b: &[u8]| -> Result<()> {
            out.write_all(b).map_err(|_| Error::Io)?;
            crc = crate::crc::extend(crc, b);
            Ok(())
        };
        emit(file::FILE_MAGIC)?;
        emit(&rec.origin_ns().to_le_bytes())?;
        let mut entries = Vec::new();
        let mut offset = file::HEADER;
        for start_ns in rec.starts() {
            let data = rec.record(start_ns)?;
            let map = chunk::LeadIn::parse(&data)?.map;
            entries.push(file::Entry { start_ns, offset, map });
            emit(&data)?;
            offset += data.len() as u64;
        }
        let index = file::index_bytes(&entries, rec.end_ns()?);
        emit(&index)?;
        let mut at = 0;
        let mut buf = [0; 65536];
        while at < r.end {
            let n = (r.end - at).min(buf.len() as u64) as usize;
            r.io.read_at(at, &mut buf[..n])?;
            emit(&buf[..n])?;
            at += n as u64;
        }
        let opts = bundle::BundleOptions::default().encode();
        emit(&opts)?;
        emit(&(offset + index.len() as u64).to_le_bytes())?;
        emit(&r.end.to_le_bytes())?;
        emit(&(opts.len() as u32).to_le_bytes())?;
        out.write_all(&crc.to_le_bytes()).and_then(|_| out.write_all(bundle::BUNDLE_MAGIC)).map_err(|_| Error::Io)
    })())
}
