//! One worker per open investigation. The socket signals a replacement
//! page. Closing the command channel cancels the scan at a batch boundary.
#![allow(clippy::missing_safety_doc)]
use crate::{
    ffi::{code, th_state, unique},
    ffi_reader::th_reader,
    ffi_rec::{path, th_play},
    search::{Action, Hit, Info, Scope, Search},
};
use std::{
    ffi::{c_char, c_int, CStr},
    os::fd::{AsFd, AsRawFd},
};

#[no_mangle]
pub unsafe extern "C" fn th_search_open(file: *const c_char, scope: Scope) -> *mut Search {
    let Ok(file) = path(file).map(|p| p.to_owned()) else {
        return std::ptr::null_mut();
    };
    Search::open(&file, scope).map_or(std::ptr::null_mut(), |s| Box::into_raw(Box::new(s)))
}
#[no_mangle]
pub unsafe extern "C" fn th_search_fd(p: *const Search) -> c_int {
    p.as_ref().map_or(-1, |s| s.as_fd().as_raw_fd())
}
#[no_mangle]
pub unsafe extern "C" fn th_search_close(p: *mut Search) {
    if !p.is_null() {
        drop(Box::from_raw(p))
    }
}
#[no_mangle]
pub unsafe extern "C" fn th_search_source(p: &Search, s: Scope) {
    let _ = p.source(s);
}
#[no_mangle]
pub unsafe extern "C" fn th_search_edit(
    p: &Search,
    q: *const c_char,
    action: i32,
    h: *const Hit,
    height: usize,
    generation: u64,
) {
    let action = match action {
        -1 | 1 | -2 | 2 => Action::Move {
            backwards: action < 0,
            page: action.abs() == 2,
        },
        -3 => Action::First,
        3 => Action::Last,
        4 => Action::Exclude(h.as_ref().copied()),
        5 => Action::Undo,
        6 => Action::Clear,
        7 if !h.is_null() => Action::Line((*h).line),
        _ => Action::Update,
    };
    let _ = p.edit(
        CStr::from_ptr(q).to_string_lossy().into_owned(),
        action,
        height,
        generation,
    );
}
#[no_mangle]
pub unsafe extern "C" fn th_search_page(p: &mut Search) -> Info {
    p.page().info
}
#[no_mangle]
pub unsafe extern "C" fn th_search_issue(p: &Search) -> c_int {
    p.current().issue.map_or(0, |issue| issue as c_int)
}
#[no_mangle]
pub unsafe extern "C" fn th_search_row(p: &Search, i: usize, hit: &mut Hit) -> *const c_char {
    let Some((h, s)) = p.current().rows.get(i) else {
        return std::ptr::null();
    };
    *hit = *h;
    s.as_ptr()
}
#[no_mangle]
pub unsafe extern "C" fn th_search_frames(p: *const Search, out_times: *mut *const u64) -> usize {
    let Some(s) = p.as_ref() else {
        if !out_times.is_null() {
            *out_times = std::ptr::null();
        }
        return 0;
    };
    let frames = &s.current().frame_times;
    if !out_times.is_null() {
        *out_times = if frames.is_empty() {
            std::ptr::null()
        } else {
            frames.as_ptr()
        };
    }
    frames.len()
}
#[no_mangle]
pub unsafe extern "C" fn th_search_hits(p: *const Search, out_hits: *mut *const Hit) -> usize {
    let Some(s) = p.as_ref() else {
        if !out_hits.is_null() {
            *out_hits = std::ptr::null();
        }
        return 0;
    };
    let hits = &s.current().all_hits;
    if !out_hits.is_null() {
        *out_hits = if hits.is_empty() {
            std::ptr::null()
        } else {
            hits.as_ptr()
        };
    }
    hits.len()
}
mod landing;
