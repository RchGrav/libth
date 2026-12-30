//! Map an absolute search interval to the launch and chunk range it touches.
//! A search worker retains the decoded chunk cache between query refinements.
use super::Source;
use crate::pinot::{
    archive::PinotArchive,
    chunks::{self, linked::ChunkList},
};
use crate::{Error, Result};
use std::{path::PathBuf, sync::atomic::AtomicBool};

pub(super) enum Request {
    Interval(u64),
    // A history search covers every row in the document at the selected beat.
    History,
    Landing { line: u64, rows: u32 },
}

pub(super) struct Window {
    pub origin: u64,
    pub archive: PinotArchive,
    pub line_base: u64,
}

#[derive(Default)]
pub(super) struct Catalog(Option<(PathBuf, ChunkList)>);

impl Catalog {
    pub fn list_for(
        &mut self,
        source: &dyn Source,
        at: u64,
    ) -> Result<Option<&ChunkList>> {
        let Some(root) = source.pinot_path().filter(|root| root.is_dir()) else {
            return Ok(None);
        };
        let Some(path) = chunks::path_at_time(&root, at)? else {
            return Ok(None);
        };
        if self
            .0
            .as_ref()
            .is_some_and(|(dir, old)| *dir == path && !old.tail_changed(&path).unwrap_or(true))
        {
            return Ok(self.0.as_ref().map(|(_, list)| list));
        }
        let list = ChunkList::open_session(&path).map_err(|_| Error::Io)?;
        if let Some((dir, old)) = &self.0 {
            if *dir == path {
                list.inherit_cache(old);
            }
        }
        let (_, list) = self.0.insert((path, list));
        Ok(Some(list))
    }

    pub fn read(
        &mut self,
        source: &dyn Source,
        at: u64,
        request: Request,
    ) -> Result<Option<Window>> {
        let Some(list) = self.list_for(source, at)? else {
            return Ok(source.pinot(at)?.map(|(origin, archive)| Window {
                origin,
                archive,
                line_base: 0,
            }));
        };
        let mut end = list.at_time(at);
        let (count, floor) = match request {
            Request::Interval(last) => {
                let first = end.saturating_sub(1);
                end = list.at_time(last).max(end);
                (end - first, u64::MAX)
            }
            Request::History => (end, u64::MAX),
            // Zero means a spatial frame without a logical row anchor.
            Request::Landing { line: 0, .. } => (1, u64::MAX),
            Request::Landing { line, rows } => (1, line.saturating_sub(1 + u64::from(rows) / 2)),
        };
        let (archive, origin, tail, _) =
            list.window_for_line(end, count, floor, &AtomicBool::new(false))?;
        Ok(Some(Window {
            origin,
            archive,
            line_base: tail.line_base(),
        }))
    }
}
