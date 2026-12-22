//! Recording into a file.
//!
//! See `file.rs` for the files. The recording thread writes the open
//! chunk's new bytes to the tail and never waits for the compressor,
//! except when a second chunk closes before the first is compressed.
//!
//! In spool mode (`FileRecorder::spool`) nothing is compressed: a host
//! that sends the recording to another machine keeps each closed chunk in
//! a file of its own until that machine has it (`receive.rs`).

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

use super::chunk::LeadIn;
use super::file::{beside, index_bytes, io, live, load, Entry, Scan, Src, HEADER, TAIL_HEADER, TAIL_MAGIC};
use super::recorder::Recorder;
use crate::{Error, Result, BEAT_NS};

const FILE_MAGIC: &[u8; 8] = super::file::FILE_MAGIC;

/// A recording shows what was typed and printed: only its owner reads it.
pub(crate) fn private() -> OpenOptions {
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o
}

/// Records one terminal into a file.
pub struct FileRecorder {
    rec: Recorder,
    main: File,
    path: PathBuf,
    /// The tail file: the time of its chunk, and how much of the chunk it holds.
    tail: Option<(u64, File, usize)>,
    entries: Vec<Entry>,
    pos: u64,
    /// The compressor thread: records go in uncompressed and come back
    /// compressed, in order.
    jobs: Option<Sender<Vec<u8>>>,
    done: Receiver<Result<Vec<u8>>>,
    /// A chunk is with the compressor, and in `NAME.closing`.
    busy: bool,
    /// Spool mode: closed chunks go to files of their own, uncompressed.
    next_spool_index: Option<u64>,
}

impl FileRecorder {
    /// Starts a new recording. `level`: the Zstandard level for a closed
    /// chunk. A worker compresses each closed chunk.
    pub fn create(path: &Path, rows: u16, cols: u16, origin_ns: u64, level: i32) -> Result<FileRecorder> {
        if !super::frame::valid_size(rows, cols) { return Err(Error::InvalidArg); }
        let mut main = io(private().write(true).create(true).truncate(true).open(path))?;
        io(main.write_all(FILE_MAGIC))?;
        io(main.write_all(&origin_ns.to_le_bytes()))?;
        let _ = fs::remove_file(beside(path, ".tail"));
        let _ = fs::remove_file(beside(path, ".closing"));
        FileRecorder::start(main, path, Recorder::new(rows, cols, origin_ns), Vec::new(), HEADER, level)
    }

    /// Goes on in a recording that ended, cleanly or not: a program that
    /// was started again records into the file of its earlier run. The
    /// screen starts empty. Without a file, this is `create`.
    ///
    /// The new part starts at `now_ns`, or where the old part ends if that
    /// is later, and its chunks sit on a four-minute grid from there.
    pub fn append(path: &Path, rows: u16, cols: u16, now_ns: u64, level: i32) -> Result<FileRecorder> {
        if !super::frame::valid_size(rows, cols) { return Err(Error::InvalidArg); }
        if !path.exists() {
            return FileRecorder::create(path, rows, cols, now_ns, level);
        }
        recover(path, level)?;
        let mut src = Src::File(io(OpenOptions::new().read(true).write(true).open(path))?);
        let Scan { entries, end, end_ns, .. } = super::file_index::scan_for_append(&mut src)?;
        // A clean exit can precede the end of its 62.5 ms beat. Rounding
        // up would reject the first writes of a fast relaunch.
        let mut from = now_ns;
        if let Some(e) = entries.last().copied() {
            let through = match end_ns {
                Some(ns) => ns,
                None => e.start_ns.checked_add(u64::from(load(&mut src, &e)?.beats()?) * BEAT_NS)
                    .ok_or(Error::Corrupt)?,
            };
            from = from.max(through).max(e.start_ns.checked_add(1).ok_or(Error::Corrupt)?);
            if from > u64::MAX - BEAT_NS { return Err(Error::Corrupt); }
        }
        let Src::File(mut main) = src else { unreachable!("opened as a file") };
        // The list that ended the file goes: a new one is written at the end.
        io(main.set_len(end))?;
        io(main.seek(SeekFrom::Start(end)))?;
        FileRecorder::start(main, path, Recorder::new(rows, cols, from), entries, end, level)
    }

    fn start(main: File, path: &Path, rec: Recorder, entries: Vec<Entry>, pos: u64, level: i32) -> Result<FileRecorder> {
        let mut seed = if entries.is_empty() { Vec::new() } else {
            super::seed::first(&mut Src::File(io(File::open(path))?))?
        };
        let (jobs, work) = channel::<Vec<u8>>();
        let (out, done) = channel();
        io(std::thread::Builder::new().name("th-compress".into()).spawn(move || {
            for record in work {
                if out.send(super::seed::pack(&record, level, &mut seed)).is_err() {
                    break;
                }
            }
        }))?;
        Ok(FileRecorder { rec, main, path: path.to_owned(), tail: None, entries, pos, jobs: Some(jobs), done, busy: false, next_spool_index: None })
    }

    /// Starts a recording in spool mode, for a host that sends it to
    /// another machine, where `receive::Receiver` puts it together. `NAME`
    /// gets its header and nothing more. The open chunk is `NAME.tail`, as
    /// always. Each closed chunk is `NAME.chunk-<elapsed_ns:016x>-<index>`.
    /// The index starts at zero per recording, independent of start time.
    /// The file is uncompressed and whole once it has that name, and the
    /// host deletes it when the other machine has it. `finish` adds the
    /// last chunk and `NAME.end`, the end time (8 bytes, little endian).
    pub fn spool(path: &Path, rows: u16, cols: u16, origin_ns: u64) -> Result<FileRecorder> {
        if !super::frame::valid_size(rows, cols) { return Err(Error::InvalidArg); }
        let mut main = io(private().write(true).create(true).truncate(true).open(path))?;
        io(main.write_all(FILE_MAGIC))?;
        io(main.write_all(&origin_ns.to_le_bytes()))?;
        let _ = fs::remove_file(beside(path, ".tail"));
        let _ = fs::remove_file(beside(path, ".end"));
        let (_, done) = channel();
        Ok(FileRecorder {
            rec: Recorder::new(rows, cols, origin_ns),
            main,
            path: path.to_owned(),
            tail: None,
            entries: Vec::new(),
            pos: HEADER,
            jobs: None,
            done,
            busy: false,
            next_spool_index: Some(0),
        })
    }

    /// The clock origin of the current run, including any adjustment
    /// required by the last committed screen of the preceding run.
    pub fn run_start_ns(&self) -> u64 {
        self.rec.origin_ns
    }

    /// The recorder: report each change to it, then call `flush`.
    pub fn recorder(&mut self) -> &mut Recorder {
        &mut self.rec
    }

    /// Takes a compressed chunk from the compressor, if one is ready, or
    /// waits for it, and puts it in the file.
    fn collect(&mut self, wait: bool) -> Result<()> {
        if !self.busy {
            return Ok(());
        }
        let record = if wait {
            self.done.recv().map_err(|_| Error::Io)??
        } else {
            match self.done.try_recv() {
                Ok(r) => r?,
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(()),
                Err(_) => return Err(Error::Io),
            }
        };
        let l = LeadIn::parse(&record)?;
        io(self.main.write_all(&record))?;
        self.entries.push(Entry { start_ns: l.start_ns, offset: self.pos, map: l.map });
        self.pos += record.len() as u64;
        self.busy = false;
        let _ = fs::remove_file(beside(&self.path, ".closing"));
        Ok(())
    }

    /// Hands what was recorded to the file system: the new bytes of the
    /// open chunk to the tail, a chunk that closed to the compressor, and
    /// a chunk the compressor finished to the file. It does not force the
    /// disk; `sync` does.
    pub fn flush(&mut self) -> Result<()> {
        self.flush_tap(|_| Ok(()))
    }

    /// As `flush`, invoking `tap` on each newly closed uncompressed chunk record
    /// so a live `StreamHost` can broadcast `ChunkSealed` alongside disk archival.
    pub fn flush_tap(&mut self, mut tap: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        self.collect(false)?;
        for record in self.rec.take_chunks() {
            tap(&record)?;
            if let Some(index) = self.next_spool_index {
                let elapsed = LeadIn::parse(&record)?.start_ns
                    .checked_sub(self.rec.origin_ns()).ok_or(Error::Corrupt)?;
                let name = format!(".chunk-{elapsed:016x}-{index}");
                put_whole(&beside(&self.path, &name), &record)?;
                self.next_spool_index = Some(index + 1);
                if self.tail.take().is_some() {
                    let _ = fs::remove_file(beside(&self.path, ".tail"));
                }
                continue;
            }
            self.collect(true)?;
            // The whole chunk goes to disk before its tail is removed.
            io(private().write(true).create(true).truncate(true).open(beside(&self.path, ".closing")).and_then(|mut f| f.write_all(&record)))?;
            if self.tail.take().is_some() {
                let _ = fs::remove_file(beside(&self.path, ".tail"));
            }
            self.jobs.as_ref().expect("open until finish").send(record).map_err(|_| Error::Io)?;
            self.busy = true;
        }
        if let Some(t) = self.rec.tail() {
            if t.body.len() > super::chunk::MAX_RAW { return Err(Error::BudgetExceeded); }
            if self.tail.as_ref().map(|x| x.0) != Some(t.start_ns) {
                let mut f = io(private().write(true).create(true).truncate(true).open(beside(&self.path, ".tail")))?;
                let mut head = Vec::with_capacity(TAIL_HEADER);
                head.extend_from_slice(TAIL_MAGIC);
                head.extend_from_slice(&t.start_ns.to_le_bytes());
                head.extend_from_slice(&t.base.map_or(0, |b| b.0).to_le_bytes());
                head.push(t.base.map_or(0xff, |b| b.1));
                io(f.write_all(&head))?;
                self.tail = Some((t.start_ns, f, 0));
            }
            let (_, f, written) = self.tail.as_mut().expect("just set");
            io(f.write_all(&t.body[*written..]))?;
            *written = t.body.len();
        }
        Ok(())
    }

    /// Forces what was flushed onto the disk.
    pub fn sync(&mut self) -> Result<()> {
        io(self.main.sync_data())?;
        if let Some((_, f, _)) = &self.tail {
            io(f.sync_data())?;
        }
        Ok(())
    }

    /// Ends the recording at `now_ns`: closes the open chunk, waits for
    /// the compressor, and ends the file with the list of its chunks.
    pub fn finish(mut self, now_ns: u64) -> Result<()> {
        let now_ns = self.rec.mouse_end_ns(now_ns);
        self.rec.finish()?;
        self.flush()?;
        if self.next_spool_index.is_some() {
            return put_whole(&beside(&self.path, ".end"), &now_ns.to_le_bytes());
        }
        self.collect(true)?;
        self.jobs = None; // the compressor thread ends
        let last = self.entries.last().map_or(0, |e| e.start_ns);
        io(self.main.write_all(&index_bytes(&self.entries, now_ns.max(last))))?;
        io(self.main.sync_data())
    }
}

/// Writes a file that is whole whenever it has its name: written under
/// another, forced to disk, then renamed.
fn put_whole(path: &Path, bytes: &[u8]) -> Result<()> {
    let part = beside(path, ".part");
    io(private().write(true).create(true).truncate(true).open(&part).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_data()
    }))?;
    io(fs::rename(&part, path))
}

/// After a crash: puts the chunks the recorder left beside the file into
/// it, compressed, and ends the file as a clean finish would. A move cut
/// short at the very end is dropped. True when there was something to do.
pub fn recover(path: &Path, level: i32) -> Result<bool> {
    let (closing_path, tail_path) = (beside(path, ".closing"), beside(path, ".tail"));
    let (closing, tail) = (super::file::sidecar(&closing_path)?, super::file::sidecar(&tail_path)?);
    if closing.is_none() && tail.is_none() {
        return Ok(false);
    }
    let mut src = Src::File(io(OpenOptions::new().read(true).write(true).open(path))?);
    let Scan { mut entries, end, .. } = super::file_index::scan_for_append(&mut src)?;
    if let Some(record) = &closing {
        super::file_index::check_chunk(record)?;
        if record.len() >= super::chunk::LEAD_IN { LeadIn::parse(record)?; }
    }
    let chunks = live(&mut src, &entries, closing.as_deref(), tail.as_deref());
    let mut seed = if entries.is_empty() {
        Vec::new()
    } else {
        super::seed::first(&mut src)?
    };
    let Src::File(mut main) = src else { unreachable!("opened as a file") };
    io(main.set_len(end))?;
    io(main.seek(SeekFrom::Start(end)))?;
    let (mut pos, mut end_ns) = (end, entries.last().map_or(0, |e| e.start_ns));
    for c in &chunks {
        let record = super::seed::pack(&c.record()?, level, &mut seed)?;
        io(main.write_all(&record))?;
        entries.push(Entry { start_ns: c.start_ns, offset: pos, map: c.map() });
        pos += record.len() as u64;
        end_ns = c.start_ns + u64::from(c.beats()?) * BEAT_NS;
    }
    if chunks.is_empty() {
        // Nothing beside the file could be read: the file ends where its
        // last chunk's changes end.
        if let Some(e) = entries.last().copied() {
            let mut src = Src::File(main);
            end_ns = e.start_ns + u64::from(load(&mut src, &e)?.beats()?) * BEAT_NS;
            let Src::File(f) = src else { unreachable!("made as a file") };
            main = f;
            io(main.seek(SeekFrom::Start(end)))?;
        }
    }
    io(main.write_all(&index_bytes(&entries, end_ns)))?;
    io(main.sync_data())?;
    let _ = fs::remove_file(&closing_path);
    let _ = fs::remove_file(&tail_path);
    Ok(true)
}
