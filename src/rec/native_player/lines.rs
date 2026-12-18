//! Select the recorded representation before seeking either player.
use crate::{
    gop::REPR_LOGICAL, io::Storage, played::LineViewport, reader::Reader,
    search::{landing, Hit}, state::State, Error, Result,
};

pub(super) enum Frame {
    Lines(State),
    Screen(u64),
    Unmapped,
}

pub(super) trait Archive: Send + Sync {
    fn end(&self) -> u64;
    fn frame(&mut self, time: u64, spread: bool, size: (u32, u32)) -> Result<Frame>;
    fn jump(&mut self, hit: Hit, size: (u32, u32)) -> Result<(u64, State)>;
    fn wheel(&mut self, rows: i32) -> Option<bool>;
}

pub(super) struct Lines<S: Storage> {
    reader: Reader<S>,
    view: LineViewport,
    active: bool,
}

impl<S: Storage + Send + Sync + 'static> Lines<S> {
    pub(super) fn open(storage: S) -> Result<Box<dyn Archive>> {
        Ok(Box::new(Self {
            reader: Reader::open(storage)?,
            view: LineViewport::default(),
            active: false,
        }))
    }
}

impl<S: Storage + Send + Sync> Archive for Lines<S> {
    fn end(&self) -> u64 {
        self.reader.committed_through_ns()
    }

    fn frame(&mut self, time: u64, spread: bool, (cols, rows): (u32, u32)) -> Result<Frame> {
        self.active = false;
        let span = match self.reader.span_at_or_before(time) {
            Ok(span) => span,
            Err(Error::NotFound) => return Ok(Frame::Unmapped),
            Err(e) => return Err(e),
        };
        let at = self.reader.beat_time(time)?;
        if span.representation != REPR_LOGICAL {
            return Ok(Frame::Screen(at));
        }
        let frame = self.reader.line_frame(at, spread)?;
        self.active = true;
        Ok(Frame::Lines(self.view.layout(&mut self.reader, cols, rows, frame)?))
    }

    fn jump(&mut self, hit: Hit, (cols, rows): (u32, u32)) -> Result<(u64, State)> {
        self.view = LineViewport::default();
        self.active = true;
        let at = landing::position(&mut self.reader, None, hit)?;
        Ok((at, landing::logical_frame(hit, &mut self.reader, cols, rows)?))
    }

    fn wheel(&mut self, rows: i32) -> Option<bool> {
        self.active.then(|| self.view.wheel(rows))
    }
}
