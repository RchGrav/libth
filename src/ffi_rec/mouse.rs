use super::{c_int, code, th_play, unique};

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
pub unsafe extern "C" fn th_play_mouse(
    p: *mut th_play,
    time_ns: u64,
    out: *mut th_play_mouse_sample,
) -> c_int {
    code((|| {
        let (p, out) = (unique(p)?, unique(out)?);
        *out = p.0.mouse(time_ns);
        Ok(())
    })())
}
