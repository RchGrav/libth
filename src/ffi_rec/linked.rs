//! Range server and playback adapter for Backmux's linked file channel.
use super::*;
use crate::pinot::chunks::linked::ChunkList;

#[no_mangle]
pub unsafe extern "C" fn th_chunks_open(file: *const c_char, size: *mut u64, generation: *mut u64) -> *mut ChunkList {
    let Ok(dir) = path(file) else {
        return std::ptr::null_mut();
    };
    let (Ok(size), Ok(generation)) = (unique(size), unique(generation)) else {
        return std::ptr::null_mut();
    };
    let Ok(chunks) = ChunkList::open(dir) else {
        return std::ptr::null_mut();
    };
    *size = chunks.size;
    *generation = chunks.generation;
    Box::into_raw(Box::new(chunks))
}
#[no_mangle]
pub unsafe extern "C" fn th_chunks_read(handle: *const ChunkList, at: u64, buf: *mut u8, len: usize) -> bool {
    if buf.is_null() {
        return false;
    }
    shared(handle).is_ok_and(|list| list.read(at, std::slice::from_raw_parts_mut(buf, len)).is_ok())
}
#[no_mangle]
pub unsafe extern "C" fn th_chunks_close(handle: *mut ChunkList) {
    if !handle.is_null() {
        drop(Box::from_raw(handle))
    }
}
#[no_mangle]
pub unsafe extern "C" fn th_play_open_chunks(io: *const th_play_io, size: u64, out: *mut *mut th_play) -> c_int {
    code((|| {
        let io = shared(io)?;
        let calls = Calls {
            ctx: io.ctx,
            size: io.size.ok_or(Error::InvalidArg)?,
            read_at: io.read_at.ok_or(Error::InvalidArg)?,
        };
        let p = native::Native::linked(calls, size)?;
        *unique(out)? = Box::into_raw(Box::new(th_play::Pinot(Box::new(p))));
        Ok(())
    })())
}
