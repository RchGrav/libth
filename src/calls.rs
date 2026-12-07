//! Recording a writer's calls instead of an archive (A22).
//!
//! A host that records a terminal on another machine runs its recorder
//! there against a `CallLog`. Each call to the writer becomes one frame in
//! the host's storage, and nothing else is written. The host sends the
//! frames to the machine that keeps the recording. There `Replay` makes the
//! same calls, in order and with the same times, on an archive's `Writer`.
//! The archive is then the one the recorder would have written, and it may
//! hold earlier runs already.
//!
//! A frame is its length (u32, little endian, not counting the length
//! itself), the call (one byte), and the call's fields. The log assigns the
//! ids a writer gives back. A frame that makes an id carries it, and
//! `Replay` maps it to the id the archive gave.

use std::collections::HashMap;

use crate::io::Storage;
use crate::lines::THEME_LEN;
use crate::state::State;
use crate::style::{Color, Style};
use crate::text::GlyphRef;
use crate::wire::{put_blob, put_i32, put_u32, put_u64, put_varint, Reader};
use crate::writer::Writer;
use crate::{Error, Result};

/// The calls a recorder makes to a writer. An archive's `Writer` takes
/// them, and so does a `CallLog`.
pub trait Calls {
    fn begin_run(&mut self, time_ns: u64, transport: u8, terminal_model: &[u8]) -> Result<u64>;
    fn end_run(&mut self, time_ns: u64, exit_kind: u8, exit_value: i32) -> Result<()>;
    fn begin_spatial_span(&mut self, time_ns: u64, initial: State) -> Result<u64>;
    fn begin_logical_span(&mut self, time_ns: u64) -> Result<u64>;
    fn end_span(&mut self, time_ns: u64) -> Result<()>;
    fn advance_time(&mut self, time_ns: u64) -> Result<()>;
    fn publish_idle_time(&mut self, time_ns: u64) -> Result<()>;
    fn commit(&mut self) -> Result<()>;
    fn register_theme(&mut self, theme: &[u8; THEME_LEN]) -> Result<u32>;
    fn register_hyperlink(&mut self, id_param: &[u8], uri: &[u8]) -> Result<u32>;
    fn begin_line(&mut self, time_ns: u64, source: u8) -> Result<u64>;
    #[allow(clippy::too_many_arguments)] // the writer's own call, as it is
    fn edit_line(&mut self, time_ns: u64, line_id: u64, start: u64, removed: u64, inserted: &[GlyphRef], theme_id: u32, cursor_glyph: u64) -> Result<()>;
    fn keep_line(&mut self, line_id: u64) -> Result<()>;
    fn end_line(&mut self, time_ns: u64, line_id: u64, ending: u8) -> Result<()>;
}

impl<S: Storage> Calls for Writer<S> {
    fn begin_run(&mut self, time_ns: u64, transport: u8, terminal_model: &[u8]) -> Result<u64> {
        Writer::begin_run(self, time_ns, transport, terminal_model)
    }
    fn end_run(&mut self, time_ns: u64, exit_kind: u8, exit_value: i32) -> Result<()> {
        Writer::end_run(self, time_ns, exit_kind, exit_value)
    }
    fn begin_spatial_span(&mut self, time_ns: u64, initial: State) -> Result<u64> {
        Writer::begin_spatial_span(self, time_ns, initial)
    }
    fn begin_logical_span(&mut self, time_ns: u64) -> Result<u64> {
        Writer::begin_logical_span(self, time_ns)
    }
    fn end_span(&mut self, time_ns: u64) -> Result<()> {
        Writer::end_span(self, time_ns)
    }
    fn advance_time(&mut self, time_ns: u64) -> Result<()> {
        Writer::advance_time(self, time_ns)
    }
    fn publish_idle_time(&mut self, time_ns: u64) -> Result<()> {
        Writer::publish_idle_time(self, time_ns)
    }
    fn commit(&mut self) -> Result<()> {
        Writer::commit(self)
    }
    fn register_theme(&mut self, theme: &[u8; THEME_LEN]) -> Result<u32> {
        Writer::register_theme(self, theme)
    }
    fn register_hyperlink(&mut self, id_param: &[u8], uri: &[u8]) -> Result<u32> {
        Writer::register_hyperlink(self, id_param, uri)
    }
    fn begin_line(&mut self, time_ns: u64, source: u8) -> Result<u64> {
        Writer::begin_line(self, time_ns, source)
    }
    fn edit_line(&mut self, time_ns: u64, line_id: u64, start: u64, removed: u64, inserted: &[GlyphRef], theme_id: u32, cursor_glyph: u64) -> Result<()> {
        Writer::edit_line(self, time_ns, line_id, start, removed, inserted, theme_id, cursor_glyph)
    }
    fn keep_line(&mut self, line_id: u64) -> Result<()> {
        Writer::keep_line(self, line_id)
    }
    fn end_line(&mut self, time_ns: u64, line_id: u64, ending: u8) -> Result<()> {
        Writer::end_line(self, time_ns, line_id, ending)
    }
}

const BEGIN_RUN: u8 = 1;
const END_RUN: u8 = 2;
const BEGIN_SPATIAL_SPAN: u8 = 3;
const BEGIN_LOGICAL_SPAN: u8 = 4;
const END_SPAN: u8 = 5;
const ADVANCE_TIME: u8 = 6;
const PUBLISH_IDLE_TIME: u8 = 7;
const COMMIT: u8 = 8;
const REGISTER_THEME: u8 = 9;
const REGISTER_HYPERLINK: u8 = 10;
const BEGIN_LINE: u8 = 11;
const EDIT_LINE: u8 = 12;
const KEEP_LINE: u8 = 13;
const END_LINE: u8 = 14;

/// A writer that writes its calls, one frame each, to `S`. Only `append`
/// of `S` is used.
pub struct CallLog<S: Storage> {
    out: S,
    next_run: u64,
    next_span: u64,
    next_line: u64,
    next_theme: u32,
    next_link: u32,
}

impl<S: Storage> CallLog<S> {
    pub fn new(out: S) -> CallLog<S> {
        CallLog { out, next_run: 1, next_span: 1, next_line: 1, next_theme: 1, next_link: 1 }
    }

    fn send(&mut self, call: u8, body: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        let mut f = vec![0, 0, 0, 0, call];
        body(&mut f);
        let len = u32::try_from(f.len() - 4).map_err(|_| Error::InvalidArg)?;
        f[..4].copy_from_slice(&len.to_le_bytes());
        self.out.append(&f).map(|_| ())
    }

    /// The storage, with every frame written so far.
    pub fn into_storage(self) -> S {
        self.out
    }

    fn timed(&mut self, call: u8, time_ns: u64) -> Result<()> {
        self.send(call, |f| put_u64(f, time_ns))
    }
}

fn next<T: Copy + std::ops::AddAssign + From<u8>>(n: &mut T) -> T {
    let id = *n;
    *n += T::from(1);
    id
}

fn put_color(f: &mut Vec<u8>, c: Color) {
    f.push(c.kind);
    put_u32(f, c.value);
}

fn put_style(f: &mut Vec<u8>, s: &Style) {
    put_u32(f, s.flags);
    f.push(s.underline);
    put_color(f, s.fg);
    put_color(f, s.bg);
    put_color(f, s.underline_color);
    put_u32(f, s.hyperlink_id);
}

/// Each glyph: a varint of its text's length, its width and whether a new
/// style follows (`len << 3 | width << 1 | new`), the text, then the style
/// when it differs from the glyph before. Plain text costs two bytes a glyph.
fn put_glyphs(f: &mut Vec<u8>, glyphs: &[GlyphRef]) {
    put_varint(f, glyphs.len() as u64);
    let mut last: Option<Style> = None;
    for g in glyphs {
        let new = last != Some(g.style);
        put_varint(f, (g.text.len() as u64) << 3 | u64::from(g.width & 3) << 1 | u64::from(new));
        f.extend_from_slice(g.text);
        if new {
            put_style(f, &g.style);
            last = Some(g.style);
        }
    }
}

impl<S: Storage> Calls for CallLog<S> {
    fn begin_run(&mut self, time_ns: u64, transport: u8, terminal_model: &[u8]) -> Result<u64> {
        self.send(BEGIN_RUN, |f| {
            put_u64(f, time_ns);
            f.push(transport);
            put_blob(f, terminal_model);
        })?;
        Ok(next(&mut self.next_run))
    }
    fn end_run(&mut self, time_ns: u64, exit_kind: u8, exit_value: i32) -> Result<()> {
        self.send(END_RUN, |f| {
            put_u64(f, time_ns);
            f.push(exit_kind);
            put_i32(f, exit_value);
        })
    }
    fn begin_spatial_span(&mut self, time_ns: u64, initial: State) -> Result<u64> {
        self.send(BEGIN_SPATIAL_SPAN, |f| {
            put_u64(f, time_ns);
            put_blob(f, &initial.encode_anchor());
        })?;
        Ok(next(&mut self.next_span))
    }
    fn begin_logical_span(&mut self, time_ns: u64) -> Result<u64> {
        self.timed(BEGIN_LOGICAL_SPAN, time_ns)?;
        Ok(next(&mut self.next_span))
    }
    fn end_span(&mut self, time_ns: u64) -> Result<()> {
        self.timed(END_SPAN, time_ns)
    }
    fn advance_time(&mut self, time_ns: u64) -> Result<()> {
        self.timed(ADVANCE_TIME, time_ns)
    }
    fn publish_idle_time(&mut self, time_ns: u64) -> Result<()> {
        self.timed(PUBLISH_IDLE_TIME, time_ns)
    }
    fn commit(&mut self) -> Result<()> {
        self.send(COMMIT, |_| {})?;
        self.out.flush()
    }
    fn register_theme(&mut self, theme: &[u8; THEME_LEN]) -> Result<u32> {
        let id = next(&mut self.next_theme);
        self.send(REGISTER_THEME, |f| {
            put_u32(f, id);
            f.extend_from_slice(theme);
        })?;
        Ok(id)
    }
    fn register_hyperlink(&mut self, id_param: &[u8], uri: &[u8]) -> Result<u32> {
        let id = next(&mut self.next_link);
        self.send(REGISTER_HYPERLINK, |f| {
            put_u32(f, id);
            put_blob(f, id_param);
            put_blob(f, uri);
        })?;
        Ok(id)
    }
    fn begin_line(&mut self, time_ns: u64, source: u8) -> Result<u64> {
        let id = next(&mut self.next_line);
        self.send(BEGIN_LINE, |f| {
            put_u64(f, time_ns);
            f.push(source);
            put_varint(f, id);
        })?;
        Ok(id)
    }
    fn edit_line(&mut self, time_ns: u64, line_id: u64, start: u64, removed: u64, inserted: &[GlyphRef], theme_id: u32, cursor_glyph: u64) -> Result<()> {
        self.send(EDIT_LINE, |f| {
            put_u64(f, time_ns);
            put_varint(f, line_id);
            put_varint(f, start);
            put_varint(f, removed);
            put_varint(f, u64::from(theme_id));
            put_varint(f, cursor_glyph);
            put_glyphs(f, inserted);
        })
    }
    fn keep_line(&mut self, line_id: u64) -> Result<()> {
        self.send(KEEP_LINE, |f| put_varint(f, line_id))
    }
    fn end_line(&mut self, time_ns: u64, line_id: u64, ending: u8) -> Result<()> {
        self.send(END_LINE, |f| {
            put_u64(f, time_ns);
            put_varint(f, line_id);
            f.push(ending);
        })
    }
}

/// Makes the calls of a `CallLog`'s frames on a writer.
#[derive(Default)]
pub struct Replay {
    lines: HashMap<u64, u64>,
    themes: HashMap<u32, u32>,
    links: HashMap<u32, u32>,
}

fn color(r: &mut Reader) -> Result<Color> {
    Ok(Color { kind: r.u8()?, value: r.u32()? })
}

fn style(r: &mut Reader) -> Result<Style> {
    Ok(Style { flags: r.u32()?, underline: r.u8()?, fg: color(r)?, bg: color(r)?, underline_color: color(r)?, hyperlink_id: r.u32()? })
}

fn small<T: TryFrom<u64>>(v: u64) -> Result<T> {
    T::try_from(v).map_err(|_| Error::Corrupt)
}

impl Replay {
    pub fn new() -> Replay {
        Replay::default()
    }

    /// Makes the calls of each whole frame at the start of `bytes` on `w`,
    /// and gives how many bytes those frames take. A frame cut short at the
    /// end is left for the next call, with the rest of its bytes.
    pub fn apply<C: Calls>(&mut self, w: &mut C, bytes: &[u8]) -> Result<usize> {
        let mut used = 0;
        while let Some(head) = bytes.get(used..used + 4) {
            let len = u32::from_le_bytes(head.try_into().expect("4 bytes")) as usize;
            let Some(frame) = bytes.get(used + 4..used + 4 + len) else { break };
            self.call(w, frame)?;
            used += 4 + len;
        }
        Ok(used)
    }

    fn line(&self, id: u64) -> Result<u64> {
        self.lines.get(&id).copied().ok_or(Error::Corrupt)
    }

    fn call<C: Calls>(&mut self, w: &mut C, frame: &[u8]) -> Result<()> {
        let mut r = Reader::new(frame);
        match r.u8()? {
            BEGIN_RUN => {
                let (t, transport) = (r.u64()?, r.u8()?);
                w.begin_run(t, transport, r.blob()?).map(|_| ())
            }
            END_RUN => w.end_run(r.u64()?, r.u8()?, r.i32()?),
            BEGIN_SPATIAL_SPAN => {
                let t = r.u64()?;
                w.begin_spatial_span(t, State::decode_anchor(r.blob()?)?).map(|_| ())
            }
            BEGIN_LOGICAL_SPAN => w.begin_logical_span(r.u64()?).map(|_| ()),
            END_SPAN => w.end_span(r.u64()?),
            ADVANCE_TIME => w.advance_time(r.u64()?),
            PUBLISH_IDLE_TIME => w.publish_idle_time(r.u64()?),
            COMMIT => w.commit(),
            REGISTER_THEME => {
                let id = r.u32()?;
                let theme: &[u8; THEME_LEN] = r.bytes(THEME_LEN)?.try_into().expect("THEME_LEN bytes");
                let mine = w.register_theme(theme)?;
                self.themes.insert(id, mine);
                Ok(())
            }
            REGISTER_HYPERLINK => {
                let id = r.u32()?;
                let (param, uri) = (r.blob()?, r.blob()?);
                let mine = w.register_hyperlink(param, uri)?;
                self.links.insert(id, mine);
                Ok(())
            }
            BEGIN_LINE => {
                let (t, source, id) = (r.u64()?, r.u8()?, r.varint()?);
                let mine = w.begin_line(t, source)?;
                self.lines.insert(id, mine);
                Ok(())
            }
            EDIT_LINE => {
                let (t, line) = (r.u64()?, self.line(r.varint()?)?);
                let (start, removed) = (r.varint()?, r.varint()?);
                let theme = small::<u32>(r.varint()?)?;
                let theme = if theme == 0 { 0 } else { *self.themes.get(&theme).ok_or(Error::Corrupt)? };
                let cursor = r.varint()?;
                let glyphs = self.glyphs(&mut r)?;
                w.edit_line(t, line, start, removed, &glyphs, theme, cursor)
            }
            KEEP_LINE => w.keep_line(self.line(r.varint()?)?),
            END_LINE => {
                let (t, id) = (r.u64()?, r.varint()?);
                let ending = r.u8()?;
                w.end_line(t, self.line(id)?, ending)?;
                self.lines.remove(&id);
                Ok(())
            }
            _ => Err(Error::Corrupt),
        }
    }

    fn glyphs<'a>(&self, r: &mut Reader<'a>) -> Result<Vec<GlyphRef<'a>>> {
        let n = small::<usize>(r.varint()?)?;
        let mut out = Vec::with_capacity(n.min(r.remaining()));
        let mut style_now: Option<Style> = None;
        for _ in 0..n {
            let head = r.varint()?;
            let text = r.bytes(small(head >> 3)?)?;
            if head & 1 == 1 {
                let mut s = style(r)?;
                if s.hyperlink_id != 0 {
                    s.hyperlink_id = *self.links.get(&s.hyperlink_id).ok_or(Error::Corrupt)?;
                }
                style_now = Some(s);
            }
            out.push(GlyphRef { text, width: (head >> 1 & 3) as u8, style: style_now.ok_or(Error::Corrupt)? });
        }
        Ok(out)
    }
}
