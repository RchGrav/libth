//! C interface for HTML recording export (`include/th_rec.h`).

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_int, CStr};

use crate::ffi::{code, shared, unique};
use crate::ffi_reader::th_reader;
use crate::ffi_rec::{path, th_play};
use crate::html::HtmlOptions;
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
    let _ = (archive, level, progress);
    #[cfg(not(feature = "player"))]
    {
        let _ = (p, out, title, theme, from_ns, to_ns, crt, cols, opts, chapter);
        Err(Error::Unsupported)
    }
    #[cfg(feature = "player")]
    {
        use crate::html::Theme;
        let mut colors = Theme::default();
        if !theme.is_null() {
            let rgb = |i: usize| [0, 1, 2].map(|k| *theme.add(i * 3 + k));
            colors = Theme { foreground: rgb(0), background: rgb(1), palette: std::array::from_fn(|i| rgb(2 + i)) };
        }
        let _ = cols;
        if chapter.1 == 0 || chapter.0 >= chapter.1 {
            return Err(Error::InvalidArg);
        }
        p.0.complete_archive()?;
        let range_s = if from_ns == 0 && to_ns == 0 {
            None
        } else {
            let dur_s = p.0.player.archive.total_beats as f64 / f64::from(crate::pinot::BEAT_HZ);
            let a = (from_ns.saturating_sub(p.0.origin) as f64 / 1e9).clamp(0.0, dur_s);
            let b = if to_ns == 0 {
                dur_s
            } else {
                (to_ns.saturating_sub(p.0.origin) as f64 / 1e9).clamp(a, dur_s)
            };
            Some((a, b))
        };
        if let Some(report) = progress {
            report(10);
        }
        let page = crate::pinot::export::export_chapter(
            &p.0.player.archive,
            title,
            &colors,
            crt,
            opts,
            range_s,
            chapter,
        )?;
        if let Some(report) = progress {
            report(75);
        }
        out.write_all(page.as_bytes()).map_err(|_| Error::Io)?;
        if let Some(report) = progress {
            report(99);
        }
        Ok(())
    }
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
    opt_cstr(list).ok().flatten().as_deref().and_then(crate::html::parse_views).unwrap_or(0)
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

/// Export a portable Pinot archive (`PINOT002` v8, Zstd-compressed).
#[no_mangle]
pub unsafe extern "C" fn th_play_archive_fd(p: *mut th_play, _reader: *const th_reader, fd: c_int) -> c_int {
    use std::{io::Write, os::fd::FromRawFd};
    code((|| {
        if fd < 0 {
            return Err(Error::InvalidArg);
        }
        let mut out = std::mem::ManuallyDrop::new(std::fs::File::from_raw_fd(fd));
        let native = &mut unique(p)?.0;
        native.complete_archive()?;
        let mut arch = native.player.archive.clone();
        if arch.codec == crate::pinot::Codec::Stored {
            arch.codec = crate::pinot::Codec::Zstd;
        }
        out.write_all(&arch.encode()?).map_err(|_| Error::Io)
    })())
}
