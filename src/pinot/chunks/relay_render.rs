//! Live ANSI output renderer and tests for `chunks::relay`.

use super::*;

pub(super) fn render(p: &mut PinotPlayer, f: &BeatRecord, plain: bool) -> Vec<u8> {
    if plain
        && p.spatial.h_spatial == 0
        && f.ops
            .iter()
            .all(|op| matches!(op, BeatOp::LogicalAppend(_) | BeatOp::LogicalExtend { .. }))
    {
        let mut buf = vec![];
        for op in &f.ops {
            match op {
                BeatOp::LogicalAppend(lines) => {
                    for line in lines {
                        crate::pinot::render_ansi::append_text(&mut buf, &line.text, &line.spans);
                        if line.hard_newline {
                            buf.extend_from_slice(b"\r\n")
                        }
                    }
                }
                BeatOp::LogicalExtend {
                    utf8,
                    hard_newline,
                    spans,
                } => {
                    crate::pinot::render_ansi::append_text(&mut buf, utf8, spans);
                    if *hard_newline {
                        buf.extend_from_slice(b"\r\n")
                    }
                }
                _ => {}
            }
        }
        return buf;
    }
    let view = p.compose_native();
    crate::pinot::render_ansi::render_view_ansi(&view, &p.glyphs, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pinot::vt::PinotVt;
    #[test]
    fn relay_preserves_live_console_style_across_a_beat() {
        let mut vt = PinotVt::new(10, 80);
        let mut r = PinotRecorder::new(10, 80, Codec::Stored);
        let mut p = PinotPlayer::from_archive(PinotArchive::new(10, 80, Codec::Stored));
        for (i, (input, expected)) in [("\x1b[31mred", "red"), ("still\x1b[0m!\r\n", "still")]
            .into_iter()
            .enumerate()
        {
            vt.feed(&mut r, input.as_bytes());
            let f = r.commit_beat(i as u64).unwrap();
            let out = String::from_utf8(render(&mut p, &f, true)).unwrap();
            assert!(
                out.contains(&format!("\x1b[0;38;5;1m{expected}\x1b[0m")),
                "{out:?}"
            );
        }
    }
}
