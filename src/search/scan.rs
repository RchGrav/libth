//! Shared search occurrence types and Pinot-only scanner.
use crate::search::Source;
use crate::{Error, Result};

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct Hit {
    pub at: u64,
    pub time: u64,
    pub op: u64,
    pub line: u64,
    pub logical: bool, // Reserved C ABI field.
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Scope {
    pub start: u64,
    pub end: u64,
    pub center: u64,
    pub row: i32,
    pub col: i32,
}

pub trait Sink {
    fn bounds(&mut self, rect: [u16; 4]);
    fn add(&mut self, hit: Hit, text: String);
    fn add_span(&mut self, hit: Hit, end_at: u64, alt: bool, text: String) {
        let _ = (end_at, alt);
        self.add(hit, text);
    }
    fn active_beat(&mut self, _at: u64, _alt: bool) {}
    fn checkpoint(&mut self) -> Result<()>;
}

pub(crate) fn scan_source(source: &dyn Source, s: Scope, sink: &mut impl Sink) -> Result<()> {
    scan_cached(&mut Default::default(), source, s, sink)
}

pub(super) fn scan_cached(
    catalog: &mut super::window::Catalog,
    source: &dyn Source,
    s: Scope,
    sink: &mut impl Sink,
) -> Result<()> {
    use super::window::Request;
    let (at, request) = if s.row >= 0 {
        (s.center, Request::History)
    } else {
        (s.start, Request::Interval(s.end))
    };
    let Some(window) = catalog.read(source, at, request)? else {
        return Err(Error::NotFound);
    };
    super::pinot::scan(window.origin, window.archive, window.line_base, s, sink)
}
