//! Repack a selected range with the archive writer. Each spatial portion
//! keeps its journals, cut at the ends of the range. The export places its
//! own checkpoints and compresses the journals between two of them as one
//! group, at a higher level than a live recording can afford.
use crate::beats::SealedBeat;
use crate::btree::{Tree, TREE_TEXT_TIMELINE};
use crate::gop::{GopRecord, SpanRecord, REPR_LOGICAL};
use crate::journal::journal_size;
use crate::io::{FileStorage, Storage};
use crate::reader::{Reader, SeekTier};
use crate::state::State;
use crate::text::{Entry, Glyph, LineVersion, ENDING_OPEN};
use crate::txn::EVENT_RESIZE;
use crate::writer::{Writer, WriterConfig};
use crate::{Error, Result, BEAT_NS, SECOND_NS};
use std::collections::BTreeMap;
use std::fs::File;

const VIEWPORT_COLS: u32 = 80;
const VIEWPORT_ROWS: u32 = 24;
/// zstd level of an export. Measured on a 64-minute recording: level 19
/// stores its journals in 1.16 MB against 1.50 MB at level 9, and takes
/// about 12 seconds longer.
const EXPORT_LEVEL: i32 = 19;
/// An export checkpoints once this long has passed since the last one, at
/// the end of the next portion with changes: portions are at most a second,
/// so checkpoints are at most 16 seconds of changes apart.
const CHECKPOINT_AFTER_NS: u64 = 15 * SECOND_NS;

impl<S: Storage> Reader<S> {
    /// Writes the moments `start..=end` as a standalone archive into `file`,
    /// which must be empty, readable and writable. `progress` hears how far
    /// the export has got.
    pub fn export(&mut self, file: File, start: u64, end: u64, progress: impl FnMut(u64)) -> Result<()> {
        export(self, file, start, end, progress)
    }
}

pub(crate) fn export<S: Storage>(
    source: &mut Reader<S>,
    file: File,
    start: u64,
    end: u64,
    mut progress: impl FnMut(u64),
) -> Result<()> {
    if end < start || end > source.committed_through_ns() {
        return Err(Error::InvalidArg);
    }
    let cfg = WriterConfig { zstd_level: EXPORT_LEVEL, grouped: true, ..WriterConfig::default() };
    let mut writer = Writer::open(FileStorage::new(file), cfg)?;
    let first = source.span_at_or_before(start)?;
    let run = source.run(first.run_id)?;
    writer.begin_run(start, run.transport, &[])?;
    let mut lines = LogicalClip::default();
    let mut span = first;
    loop {
        let from = span.start_ns.max(start);
        let to = span.end_ns.min(end);
        if from > to {
            return Err(Error::Corrupt);
        }
        if span.representation == REPR_LOGICAL {
            writer.begin_logical_span(from)?;
            lines.write(source, &mut writer, span, from, to, &mut progress)?;
            writer.end_span(to)?;
        } else {
            let phase = (from - span.start_ns) % BEAT_NS;
            if phase != 0 && to - from > BEAT_NS - phase {
                // Align the rest of the clip with the source beat boundaries.
                let next = from + BEAT_NS - phase;
                spatial(source, &mut writer, span, from, next, &mut progress)?;
                spatial(source, &mut writer, span, next, to, &mut progress)?;
            } else {
                spatial(source, &mut writer, span, from, to, &mut progress)?;
            }
        }
        progress(to);
        if span.end_ns > end {
            break;
        }
        match source.span(span.span_id + 1) {
            Ok(next) if next.run_id == run.run_id && next.start_ns <= end => span = next,
            Ok(_) | Err(Error::NotFound) => break,
            Err(err) => return Err(err),
        }
    }
    writer.through_ns = end;
    writer.commit()
}

fn spatial<S: Storage>(
    source: &mut Reader<S>,
    writer: &mut Writer<FileStorage>,
    span: SpanRecord,
    from: u64,
    to: u64,
    progress: &mut impl FnMut(u64),
) -> Result<()> {
    let tree = source.timeline();
    let first = tree
        .floor(&source.io, source.end, (from, u64::MAX))?
        .ok_or(Error::Corrupt)?;
    let mut groups = Vec::new();
    tree.scan(&source.io, source.end, first.key, &mut |entry| {
        if entry.aux != span.span_id || entry.key.0 > to {
            return false;
        }
        groups.push(*entry);
        true
    })?;
    let initial = if from == span.start_ns {
        source.capture(span.initial_state_offset, source.end)?
    } else {
        source.seek_tier_once(from, SeekTier::Journal)?.state
    };
    let mut track = Track { state: initial.clone(), checkpoint_ns: from };
    writer.begin_spatial_span(from, initial)?;
    for entry in groups {
        let (header, payload) = crate::record::read_record(&source.io, entry.target, source.end)?;
        if header.kind == crate::record::KIND_SPAN {
            continue;
        }
        if header.kind != crate::record::KIND_GOP {
            return Err(Error::Corrupt);
        }
        let gop = GopRecord::decode(&payload)?;
        if gop.span_id != span.span_id || gop.start_ns != entry.key.0 {
            return Err(Error::Corrupt);
        }
        write_group(source, writer, &mut track, gop, entry.target, from, to)?;
        progress(gop.end_ns.min(to));
    }
    writer.end_span(to)
}

/// The screen at the end of what the export has written, and when its last
/// checkpoint was.
struct Track {
    state: State,
    checkpoint_ns: u64,
}

fn write_group<S: Storage>(
    source: &mut Reader<S>,
    writer: &mut Writer<FileStorage>,
    track: &mut Track,
    gop: GopRecord,
    offset: u64,
    from: u64,
    to: u64,
) -> Result<()> {
    let mut beats = Vec::new();
    let mut group_start = from.max(gop.start_ns);
    let mut resized = false;
    let mut bytes = 0;
    for index in 0..gop.beat_count() {
        let start = gop.start_ns + u64::from(index) * BEAT_NS;
        let stop = (start + BEAT_NS).min(gop.end_ns);
        if stop <= from || start >= to {
            continue;
        }
        let cut_start = start.max(from);
        let cut_end = stop.min(to);
        let mut journal = source.journal(&gop, offset, index)?;
        if cut_start != start || cut_end != stop || cut_start == from {
            // A cut beat keeps the events inside the range; the first beat
            // only those after the moment the clip's first screen shows.
            let total = journal.len();
            let mut event = 0;
            journal.retain(|_| {
                let at = gop.event_time(index, event, total);
                event += 1;
                (cut_start != from || at > cut_start) && at <= cut_end
            });
        }
        for (_, transaction) in &journal {
            transaction.apply(&mut track.state).map_err(|_| Error::Corrupt)?;
            resized |= transaction.event_kind == EVENT_RESIZE;
        }
        let journal: Vec<_> = journal.into_iter().map(|(_, tx)| tx).collect();
        bytes += journal_size(&journal);
        beats.push(SealedBeat { patch: Vec::new(), journal });
        let gop_index = (group_start - from) / SECOND_NS;
        let next_second = cut_end - from == (gop_index + 1) * SECOND_NS;
        // Journals that outgrow their checkpoint end the portion at once.
        let full = writer.checkpoint_due(bytes);
        if next_second || cut_end == gop.end_ns || cut_end == to || full {
            // A resize checkpoints at once, as in a live recording.
            let changed = beats.iter().any(|beat: &SealedBeat| !beat.journal.is_empty());
            let due = resized || full || cut_end - track.checkpoint_ns >= CHECKPOINT_AFTER_NS;
            let anchor = (changed && due).then(|| track.state.clone());
            if anchor.is_some() {
                track.checkpoint_ns = cut_end;
            }
            writer.write_gop_part(gop_index, group_start, cut_end, std::mem::take(&mut beats), anchor.as_ref())?;
            group_start = cut_end;
            resized = false;
            bytes = 0;
        }
    }
    Ok(())
}

struct Line {
    dest: u64,
    glyphs: Vec<Glyph>,
}

#[derive(Default)]
struct LogicalClip {
    lines: BTreeMap<u64, Line>,
    links: BTreeMap<u32, u32>,
    theme: Option<u32>,
    seeded: bool,
}

impl LogicalClip {
    fn write<S: Storage>(
        &mut self,
        source: &mut Reader<S>,
        writer: &mut Writer<FileStorage>,
        span: SpanRecord,
        from: u64,
        to: u64,
        progress: &mut impl FnMut(u64),
    ) -> Result<()> {
        let seed = !self.seeded;
        if seed {
            self.seeded = true;
            // Keep the context visible when this clip first shows logical
            // output. Unrelated runs and older lines are outside the clip.
            let view = source.layout_viewport(0, 0, VIEWPORT_COLS, VIEWPORT_ROWS, Some(from))?;
            let mut seen = 0;
            for row in 0..VIEWPORT_ROWS {
                let id = view.row_meta(0, row)?.logical_line_id;
                if id == 0 || id == seen {
                    continue;
                }
                seen = id;
                let version = source.line_version(id, Some(from))?;
                if version.run_id == span.run_id {
                    self.update(source, writer, version, from)?;
                }
            }
        }
        let tree = Tree {
            kind: TREE_TEXT_TIMELINE,
            root: source.commit.text_timeline_root,
        };
        let mut entries = Vec::new();
        tree.scan(
            &source.io,
            source.end,
            (from, if seed { u64::MAX } else { 0 }),
            &mut |entry| {
                if entry.key.0 > to {
                    return false;
                }
                entries.push(*entry);
                true
            },
        )?;
        for (index, entry) in entries.into_iter().enumerate() {
            if index != 0 && index % 256 == 0 {
                writer.flush_lines()?;
            }
            let Entry::Version(version) = source.entry(entry.target, source.end)? else {
                return Err(Error::Corrupt);
            };
            if version.span_id != span.span_id || version.run_id != span.run_id {
                continue;
            }
            if version.observed_ns != entry.key.0 {
                return Err(Error::Corrupt);
            }
            self.update(source, writer, version, version.observed_ns)?;
            progress(version.observed_ns);
        }
        Ok(())
    }

    fn update<S: Storage>(
        &mut self,
        source: &mut Reader<S>,
        writer: &mut Writer<FileStorage>,
        version: LineVersion,
        at: u64,
    ) -> Result<()> {
        let theme = match self.theme {
            Some(theme) => theme,
            None => {
                let theme = writer.register_theme(&[0; crate::lines::THEME_LEN])?;
                self.theme = Some(theme);
                theme
            }
        };
        let mut glyphs = source.line_glyphs(&version, 0, usize::MAX)?;
        for glyph in &mut glyphs {
            let old = glyph.style.hyperlink_id;
            if old == 0 {
                continue;
            }
            glyph.style.hyperlink_id = if let Some(&id) = self.links.get(&old) {
                id
            } else {
                let e = source
                    .catalog_entry(crate::btree::OBJECT_HYPERLINK, u64::from(old))?
                    .ok_or(Error::Corrupt)?;
                let Entry::Hyperlink { id_param, uri, .. } = source.entry(e.target, source.end)?
                else {
                    return Err(Error::Corrupt);
                };
                let id = writer.register_hyperlink(&id_param, &uri)?;
                self.links.insert(old, id);
                id
            };
        }
        let line = match self.lines.entry(version.line_id) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(Line {
                dest: writer.begin_line(at, version.source)?,
                glyphs: Vec::new(),
            }),
        };
        let prefix = line
            .glyphs
            .iter()
            .zip(&glyphs)
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = line.glyphs[prefix..]
            .iter()
            .rev()
            .zip(glyphs[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let inserted: Vec<_> = glyphs[prefix..glyphs.len() - suffix]
            .iter()
            .map(Glyph::as_ref)
            .collect();
        writer.edit_line(
            at,
            line.dest,
            prefix as u64,
            (line.glyphs.len() - prefix - suffix) as u64,
            &inserted,
            theme,
            version.cursor_glyph,
        )?;
        if version.ending != ENDING_OPEN {
            writer.end_line(at, line.dest, version.ending)?;
            self.lines.remove(&version.line_id);
        } else {
            line.glyphs = glyphs;
        }
        Ok(())
    }
}
