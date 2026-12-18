use super::*;

#[no_mangle]
pub unsafe extern "C" fn th_rec_ordered_begin(r: *mut th_rec) -> c_int {
    code(unique(r).map(|r| r.0.recorder().begin_ordered()))
}

/// The changes reported until `th_rec_change_end` are one change: see
/// `Recorder::begin_change`.
#[no_mangle]
pub unsafe extern "C" fn th_rec_change_begin(r: *mut th_rec) -> c_int {
    code(unique(r).map(|r| r.0.recorder().begin_change()))
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_change_end(r: *mut th_rec) -> c_int {
    code(unique(r).and_then(|r| r.0.recorder().try_end_change()))
}
