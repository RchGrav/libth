//! C access to the same occurrence and playback position as the Rust API.
use super::*;

#[no_mangle]
pub unsafe extern "C" fn th_search_time(
    _r: *mut th_reader,
    _p: *mut th_play,
    h: Hit,
    first: u64,
    last: u64,
) -> u64 {
    h.at.max(first).min(last)
}

#[no_mangle]
pub unsafe extern "C" fn th_search_frame(
    h: Hit,
    _r: *mut th_reader,
    p: *mut th_play,
    out: *mut th_state,
    _w: u32,
    _height: u32,
) -> c_int {
    code((|| {
        let state = &mut unique(out)?.state;
        let n = &mut unique(p)?.0;
        n.player.scroll_up = 0;
        if h.op > 0 {
            n.seek_step(h.at, h.op)?;
        } else {
            n.seek(h.at, false)?;
        }
        let d = (_height > 0 && _w > 0).then_some((_height, _w));
        if h.line > 0
            && (h.line as usize) <= n.player.logical_head as usize
            && !n.player.spatial.alt_screen()
        {
            let (vh, vw) = n.geometry(d)?;
            let limit = n.index(vh, vw)?;
            if let Some(&off) = n.offsets.get((h.line as usize) - 1) {
                if limit > off {
                    n.player.scroll_up = limit
                        .saturating_sub(off.saturating_sub(usize::from(vh) / 2))
                        .min(limit);
                }
            }
        }
        n.fill(state, d)
    })())
}

// A raw output block is timestamped before its rows are painted. Preserve
// the exact move for a matching row, including pre-scroll occurrences.
#[no_mangle]
pub unsafe extern "C" fn th_search_log_line(
    file: *const c_char,
    mut scope: Scope,
    text: *const c_char,
    hit: &mut Hit,
) -> bool {
    use crate::search::scan::{scan_source, Sink};
    use crate::{Result, BEAT_NS};

    struct Nearest<'a> {
        text: &'a str,
        center: u64,
        best: Option<Hit>,
    }
    impl Sink for Nearest<'_> {
        fn bounds(&mut self, _: [u16; 4]) {}
        fn checkpoint(&mut self) -> Result<()> {
            Ok(())
        }
        fn add(&mut self, h: Hit, line: String) {
            if self.text == line.trim_end()
                && self
                    .best
                    .is_none_or(|old| h.at.abs_diff(self.center) < old.at.abs_diff(self.center))
            {
                self.best = Some(h);
            }
        }
    }
    let (Ok(file), Ok(text)) = (path(file), CStr::from_ptr(text).to_str()) else {
        return false;
    };
    let text = text.trim_end();
    if text.is_empty() || scope.center < scope.start || scope.center > scope.end {
        return false;
    }
    // Search the output beat and either neighbour to account for a
    // terminal update crossing the boundary between reads.
    scope.start = scope.start.max(scope.center.saturating_sub(BEAT_NS));
    scope.end = scope.end.min(scope.center.saturating_add(BEAT_NS));
    let mut result = Nearest {
        text,
        center: scope.center,
        best: None,
    };
    if scan_source(&file.to_owned(), scope, &mut result).is_err() {
        return false;
    }
    let Some(found) = result.best else {
        return false;
    };
    *hit = found;
    true
}

#[cfg(test)]
#[test]
fn log_selection_resolves_the_exact_displacement_in_one_batch() {
    use crate::pinot::{chunks::ChunkWriter, recorder::PinotRecorder, vt::PinotVt, Codec};
    use crate::BEAT_NS as B;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let file = std::env::temp_dir().join(format!("libth-log-{}.runs", std::process::id()));
    let dir = file.with_extension("pinot");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let mut writer = ChunkWriter::new(&dir, B).unwrap();
    let mut rec = PinotRecorder::new(4, 20, Codec::Stored);
    let mut vt = PinotVt::new(4, 20);
    vt.feed(&mut rec, b"alpha\r\ntarget\r\n");
    let f = rec.commit_beat(3).unwrap();
    writer.append(&rec, &f).unwrap();
    drop(writer);
    let path = CString::new(file.as_os_str().as_bytes()).unwrap();
    let mut scope = Scope {
        start: B,
        end: 6 * B,
        center: 4 * B,
        row: -1,
        col: -1,
    };
    let mut found = Hit::default();
    let select =
        |s, t: &CStr, h: &mut Hit| unsafe { th_search_log_line(path.as_ptr(), s, t.as_ptr(), h) };
    assert!(select(scope, c"target", &mut found));
    assert!(!select(scope, c"missing", &mut found));
    scope.center = B;
    assert!(!select(scope, c"target", &mut found));
    std::fs::remove_dir_all(&dir).unwrap();
}
