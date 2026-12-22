use super::{c_int, code, th_play, th_rec, unique};

#[repr(C)]
#[derive(Default)]
pub struct th_play_mouse_sample {
    pub x: f64,
    pub y: f64,
    pub since_discrete_sec: f64,
    pub col: u16,
    pub row: u16,
    pub valid: u8,
    pub held: u8,
    pub mods: u8,
    pub last_ctrl: u8,
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_mouse(
    r: *mut th_rec,
    now_ns: u64,
    ctrl: u8,
    col: u16,
    row: u16,
) -> c_int {
    code((|| {
        unique(r)?
            .0
            .recorder()
            .mouse(now_ns, ctrl, col, row)
            .map(|_| ())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_flush_mouse(r: *mut th_rec, now_ns: u64) -> c_int {
    code((|| {
        let fr = &mut unique(r)?.0;
        if fr.recorder().has_staged_mouse() && fr.recorder().publish_mouse(now_ns)? {
            fr.flush()?;
        }
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_play_mouse(
    p: *mut th_play,
    time_ns: u64,
    out: *mut th_play_mouse_sample,
) -> c_int {
    code((|| {
        let (p, out) = (unique(p)?, unique(out)?);
        let p=match p {th_play::Pinot(n)=>{*out=n.mouse(time_ns);return Ok(())},th_play::Stored(v)=>v};
        let s = p.playhead.mouse_at(&mut p.recording, time_ns)?;
        *out = th_play_mouse_sample {
            x: s.x,
            y: s.y,
            since_discrete_sec: s.since_discrete_sec,
            col: s.col,
            row: s.row,
            valid: u8::from(s.valid),
            held: s.held,
            mods: s.mods,
            last_ctrl: s.last_ctrl,
        };
        Ok(())
    })())
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_mouse_deadline_ns(r: *mut th_rec) -> u64 {
    unique(r)
        .ok()
        .and_then(|r| r.0.recorder().mouse_deadline_ns())
        .unwrap_or(u64::MAX)
}

#[no_mangle]
pub unsafe extern "C" fn th_rec_mouse_end_ns(r: *mut th_rec, now_ns: u64) -> u64 {
    unique(r).map_or(now_ns, |r| r.0.recorder().mouse_end_ns(now_ns))
}
