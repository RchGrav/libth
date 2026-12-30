//! An incremental search owns its archive reader and signals each new page.
//! The caller can wait on the socket with other event sources. Dropping the
//! search closes the command channel and stops the worker at a checkpoint.
pub(crate) mod scan;
pub(crate) mod pinot;
pub use scan::{Hit, Scope};
use crate::{Error, Result};
use std::{
    ffi::CString,
    fs::File,
    io::Read,
    os::fd::{AsFd, BorrowedFd},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        mpsc::{channel, Sender},
        Arc,
    },
};

pub(crate) mod row_bitmap;
mod host_rows;
mod candidates;
pub use crate::search_dedup::{self as dedup, dedup_profile, similar_dedup, SlidingDedup};
mod profile;
pub use profile::{excluded, profile, Profile};
pub(crate) mod landing;
pub use landing::Landing;
mod watch;
mod worker;
mod window;
mod outward;
use watch::Shared;
pub use watch::Watch;

/// An application can supply already checked files. A traversal opens a fresh
/// reader, so appending to a live recording does not invalidate earlier pages.
pub trait Source: Send {
    /// A directly accessible local recording can supply just the requested
    /// chunks. Hosts with their own access checks keep providing pinot().
    fn pinot_path(&self) -> Option<PathBuf> {
        None
    }

    fn pinot(&self, _at: u64) -> Result<Option<(u64, crate::pinot::archive::PinotArchive)>> {
        Ok(None)
    }
    fn archive(&self) -> Result<File> { Err(Error::NotFound) }

    /// Apply host redaction before a row enters the candidate cache or
    /// contributes to search counts and similarity profiles.
    fn searchable_text(&self, text: String) -> String {
        text
    }
}
impl Source for PathBuf {
    fn pinot_path(&self) -> Option<PathBuf> {
        Some(self.with_extension("pinot"))
    }

    fn pinot(&self, at: u64) -> Result<Option<(u64, crate::pinot::archive::PinotArchive)>> {
        let path = self.with_extension("pinot");
        if !path.exists() { return Ok(None); }
        crate::pinot::chunks::at_time(&path, at)
    }
    fn archive(&self) -> Result<File> {
        File::open(self).map_err(|_| Error::Io)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Action {
    #[default]
    Update,
    Move {
        backwards: bool,
        page: bool,
    },
    First,
    Last,
    Exclude(Option<Hit>),
    Undo,
    Clear,
    Line(u64),
    Select(Hit),
}

/// An explicit selection must identify a visible occurrence. Refining the
/// query can still move the selection to a neighbouring occurrence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum EditIssue {
    Missing = 1,
    NoTerms = 2,
    ExampleLimit = 3,
    NoExamples = 4,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    #[default]
    Nearest,
    First,
    Last,
    At(Hit),
}

#[derive(Clone, Debug)]
pub struct Example {
    pub hit: Hit,
    pub terms: Profile,
}

impl AsRef<[u32]> for Example {
    fn as_ref(&self) -> &[u32] {
        &self.terms
    }
}

/// Initial settings take effect before the first batch of results.
pub struct Query {
    pub text: String,
    pub height: usize,
    pub generation: u64,
    pub position: Position,
    pub examples: Vec<Example>,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            text: String::new(),
            height: 20,
            generation: 0,
            position: Position::Nearest,
            examples: vec![],
        }
    }
}

#[derive(Default, Clone, Copy)]
#[repr(C)]
pub struct Info {
    pub bounds: [u16; 4],
    pub count: usize,
    pub selected: usize,
    pub examples: usize,
    pub generation: u64,
    pub done: bool,
    pub failed: bool,
}
#[derive(Default)]
pub struct Page {
    pub retained: usize,
    pub prefix_chars: usize,
    pub scans: u64,
    pub info: Info,
    pub rows: Vec<(Hit, CString)>,
    pub all_hits: Vec<Hit>,
    pub frame_times: Vec<u64>,
    pub position: Position,
    pub examples: Vec<Example>,
    pub issue: Option<EditIssue>,
}
enum Request {
    Source(Scope),
    Edit(String, Action, usize, u64),
}
pub struct Search {
    tx: Sender<Request>,
    socket: UnixStream,
    shared: Shared,
    page: Arc<Page>,
}

impl AsFd for Search {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

impl Search {
    pub fn open(path: &Path, scope: Scope) -> std::io::Result<Self> {
        Self::from_source(path.to_owned(), scope)
    }

    pub fn from_source(source: impl Source + 'static, scope: Scope) -> std::io::Result<Self> {
        Self::start(source, scope, Query::default())
    }

    pub fn start(
        source: impl Source + 'static,
        scope: Scope,
        query: Query,
    ) -> std::io::Result<Self> {
        if query.examples.len() > 8
            || query
                .examples
                .iter()
                .any(|e| !(1..=64).contains(&e.terms.len()))
        {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let (socket, writer) = UnixStream::pair()?;
        socket.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        let (tx, rx) = channel();
        let shared = Shared::default();
        let mut worker = worker::Worker::new(scope, rx, writer, shared.clone());
        worker.initialize(query);
        std::thread::Builder::new()
            .name("th-search".into())
            .spawn(move || worker.run(&source))?;
        Ok(Self {
            tx,
            socket,
            shared,
            page: Arc::default(),
        })
    }

    pub fn watch(&self) -> Watch {
        Watch(self.shared.clone())
    }

    pub fn source(&self, scope: Scope) -> Result<()> {
        self.tx.send(Request::Source(scope)).map_err(|_| Error::Io)
    }

    pub fn edit(
        &self,
        query: String,
        action: Action,
        height: usize,
        generation: u64,
    ) -> Result<()> {
        self.tx
            .send(Request::Edit(query, action, height, generation))
            .map_err(|_| Error::Io)
    }

    /// A new page replaces any unread page. The socket stays readable until
    /// the consumer takes it. Pages remain valid until the next mutable call.
    pub fn page(&mut self) -> &Page {
        let _ = self.socket.read(&mut [0; 64]);
        if let Some(page) = self.shared.take() {
            self.page = page;
        }
        &self.page
    }

    pub fn current(&self) -> &Page {
        &self.page
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.shared.close();
    }
}
