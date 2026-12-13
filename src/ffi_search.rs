//! One worker per open investigation. The socket signals a replacement
//! page. Closing the command channel cancels the scan at a batch boundary.
#![allow(clippy::missing_safety_doc)]
use crate::{
    ffi::{code, th_state, unique},
    ffi_reader::th_reader,
    ffi_rec::{path, th_play, th_play_fill_state},
    played::Cut,
    rec::regions::search::{scan, Hit, Scope, Sink},
    Error, Result,
};
use std::{
    collections::BTreeSet,
    ffi::{c_char, c_int, CStr, CString},
    io::{Read, Write},
    os::fd::AsRawFd,
    os::unix::net::UnixStream,
    sync::{
        mpsc::{channel, Receiver, Sender, TryRecvError},
        Arc, Mutex,
    },
};

type Profile = Vec<u32>;
fn profile(s: &str) -> Profile {
    let mut p = Vec::new();
    for t in s.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| t.len() >= 2) {
        let h = t.bytes().fold(2166136261u32, |h, c| {
            (h ^ u32::from(c.to_ascii_lowercase())).wrapping_mul(16777619)
        });
        if !p.contains(&h) {
            p.push(h);
            if p.len() == 64 {
                break;
            }
        }
    }
    p
}
fn excluded(ex: &[Profile], s: &str) -> bool {
    if ex.is_empty() {
        return false;
    }
    let p = profile(s);
    ex.iter()
        .any(|e| !e.is_empty() && 40 * e.iter().filter(|t| p.contains(t)).count() >= 9 * (e.len() + p.len()))
}

#[derive(Default, Clone, Copy)]
#[repr(C)]
pub struct Info {
    bounds: [u16; 4],
    count: usize,
    selected: usize,
    examples: usize,
    generation: u64,
    done: bool,
    failed: bool,
}
#[derive(Default)]
struct Page {
    info: Info,
    rows: Vec<(Hit, CString)>,
}
type Shared = Arc<Mutex<Option<Page>>>;
enum Request {
    Source(Scope),
    Edit(String, i32, Option<Hit>, usize, u64),
}
pub struct Search {
    tx: Sender<Request>,
    socket: UnixStream,
    shared: Shared,
    page: Page,
}
struct Record {
    hit: Hit,
    text: String,
}
type Key = (Hit, usize);
struct Worker {
    rx: Receiver<Request>,
    socket: UnixStream,
    shared: Shared,
    scope: Scope,
    records: Vec<Record>,
    // Each record belongs to exactly one prefix bucket. The last bucket
    // contains the text candidates, including any hidden by exclusions.
    stages: Vec<Vec<usize>>,
    previous: Option<Scope>,
    visible: BTreeSet<Key>,
    query: String,
    examples: Vec<Profile>,
    target: Option<Hit>,
    edge: i32,
    height: usize,
    info: Info,
    steps: usize,
    restart: bool,
}

impl Worker {
    fn selected(&self) -> Option<Key> {
        if self.edge < 0 {
            return self.visible.first().copied();
        }
        if self.edge > 0 {
            return self.visible.last().copied();
        }
        let pivot = self.target.unwrap_or(Hit {
            at: self.scope.center,
            ..Hit::default()
        });
        let next = self.visible.range((pivot, 0)..).next().copied();
        let prev = self.visible.range(..(pivot, 0)).next_back().copied();
        if let (Some(a), Some(b)) = (prev, next) {
            if self.target.is_none() && pivot.at - a.0.at < b.0.at - pivot.at {
                return prev;
            }
        }
        next.or(prev)
    }
    fn publish(&mut self) {
        let mut page = Page {
            info: self.info,
            ..Page::default()
        };
        page.info.count = self.visible.len();
        page.info.examples = self.examples.len();
        if let Some(key) = self.selected() {
            self.target = Some(key.0);
            let height = self.height.max(1);
            let after = self.visible.range(key..).take(height).count();
            let above = (height / 2).max(height - after);
            let start = self.visible.range(..=key).rev().take(above + 1).last().unwrap();
            for &k in self.visible.range(start..).take(height) {
                if k == key {
                    page.info.selected = page.rows.len()
                }
                let r = &self.records[k.1];
                let text = r.text.replace('\0', " ");
                page.rows.push((r.hit, CString::new(text).unwrap()));
            }
        }
        let empty = self.shared.lock().unwrap().replace(page).is_none();
        if empty {
            let _ = self.socket.write(&[1]);
        }
    }
    fn edit(&mut self, request: Request) {
        let Request::Edit(q, action, hit, height, generation) = request else {
            if let Request::Source(s) = request {
                self.scope = s;
                self.restart = true;
            }
            return;
        };
        self.info.generation = generation;
        self.height = height;
        let mut rebuild = false;
        match action {
            -1 | 1 | -2 | 2 => {
                if let Some(key) = self.selected() {
                    self.edge = 0;
                    let n = if action.abs() == 2 { height.max(1) } else { 1 };
                    let k = if action < 0 {
                        self.visible.range(..key).rev().take(n).last()
                    } else {
                        self.visible
                            .range((std::ops::Bound::Excluded(key), std::ops::Bound::Unbounded))
                            .take(n)
                            .last()
                    };
                    self.target = Some(k.unwrap_or(&key).0);
                }
            }
            -3 | 3 => self.edge = action,
            4 => {
                let key = match hit {
                    Some(h) => self.visible.range((h, 0)..).next().filter(|k| k.0 == h).copied(),
                    None => self.selected(),
                };
                if let Some((h, i)) = key {
                    let p = profile(&self.records[i].text);
                    if !p.is_empty() && self.examples.len() < 8 {
                        self.examples.push(p);
                        self.target = Some(h);
                        self.edge = 0;
                        rebuild = true;
                    }
                }
            }
            5 => {
                self.examples.pop();
                rebuild = true;
            }
            6 => {
                self.examples.clear();
                rebuild = true;
            }
            7 => {
                if let Some(h) = hit {
                    self.target = self.visible.iter().find(|k| k.0.line == h.line).map(|k| k.0);
                    self.edge = 0;
                }
            }
            _ => {}
        }
        if q != self.query {
            let common = q
                .chars()
                .zip(self.query.chars())
                .take_while(|(a, b)| a == b)
                .map(|(c, _)| c.len_utf8())
                .sum::<usize>();
            let mut candidates = Vec::new();
            for bucket in self.stages.drain(common..) {
                candidates.extend(bucket)
            }
            self.stages.resize_with(q.len() + 1, Vec::new);
            for i in candidates {
                let n = depth(&self.records[i].text, &q, common);
                self.stages[n].push(i);
            }
            self.query = q;
            rebuild = true;
        }
        if rebuild {
            self.visible.clear();
            for &i in &self.stages[self.query.len()] {
                let r = &self.records[i];
                if !excluded(&self.examples, &r.text) {
                    self.visible.insert((r.hit, i));
                }
            }
        }
    }
    fn run(&mut self, path: &std::path::Path) {
        loop {
            self.restart = false;
            let mut scope = self.scope;
            let old = self
                .previous
                .take()
                .filter(|old| scope.row < 0 && old.start == scope.start && old.end < scope.end);
            if let Some(old) = old {
                // The final beat and the last logical line can still change.
                let last = self
                    .records
                    .iter()
                    .filter(|r| r.hit.logical)
                    .map(|r| r.hit.at)
                    .max()
                    .unwrap_or(old.end);
                scope.start = old.end.saturating_sub(crate::BEAT_NS).min(last).max(scope.start);
                self.records.retain(|r| r.hit.at < scope.start);
            } else {
                self.records.clear();
            }
            self.visible.clear();
            for bucket in &mut self.stages {
                bucket.clear();
            }
            for (i, r) in self.records.iter().enumerate() {
                let n = depth(&r.text, &self.query, 0);
                self.stages[n].push(i);
                if n == self.query.len() && !excluded(&self.examples, &r.text) {
                    self.visible.insert((r.hit, i));
                }
            }
            self.info.done = false;
            self.info.failed = false;
            self.info.bounds = [0, 0, u16::MAX, u16::MAX];
            self.steps = 0;
            let result = scan(path, scope, self);
            if result.is_ok() {
                self.previous = Some(self.scope);
            }
            if self.restart {
                continue;
            }
            self.info.failed = result.is_err();
            self.info.done = true;
            self.publish();
            loop {
                let Ok(req) = self.rx.recv() else { return };
                self.edit(req);
                while let Ok(req) = self.rx.try_recv() {
                    self.edit(req)
                }
                if self.restart {
                    break;
                }
                self.publish();
            }
        }
    }
}

// Prefix membership is monotone. One depth represents every retained
// prefix, including prefixes that match nearly the entire recording.
fn depth(text: &str, q: &str, mut n: usize) -> usize {
    for (i, c) in q.char_indices() {
        let end = i + c.len_utf8();
        if end <= n {
            continue;
        }
        if !text.contains(&q[..end]) {
            break;
        }
        n = end;
    }
    n
}
impl Sink for Worker {
    fn bounds(&mut self, b: [u16; 4]) {
        self.info.bounds = b
    }
    fn add(&mut self, hit: Hit, text: String) {
        if text.is_empty() {
            return;
        }
        let depth = depth(&text, &self.query, 0);
        if depth == self.query.len() && !excluded(&self.examples, &text) {
            self.visible.insert((hit, self.records.len()));
        }
        self.stages[depth].push(self.records.len());
        self.records.push(Record { hit, text });
    }
    fn checkpoint(&mut self) -> Result<()> {
        self.steps += 1;
        let mut changed = self.steps == 2 || self.steps.is_multiple_of(128);
        loop {
            match self.rx.try_recv() {
                Ok(req) => {
                    self.edit(req);
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(_) => return Err(Error::Io),
            }
        }
        if self.restart {
            return Err(Error::Io);
        }
        if changed {
            self.publish()
        }
        Ok(())
    }
}

#[no_mangle]
pub unsafe extern "C" fn th_search_open(file: *const c_char, scope: Scope) -> *mut Search {
    let Ok(file) = path(file).map(|p| p.to_owned()) else {
        return std::ptr::null_mut();
    };
    let Ok((socket, writer)) = UnixStream::pair() else {
        return std::ptr::null_mut();
    };
    if socket.set_nonblocking(true).is_err() || writer.set_nonblocking(true).is_err() {
        return std::ptr::null_mut();
    }
    let (tx, rx) = channel();
    let shared = Shared::default();
    let mut worker = Worker {
        rx,
        socket: writer,
        shared: shared.clone(),
        scope,
        records: Vec::new(),
        stages: vec![Vec::new()],
        previous: None,
        visible: BTreeSet::new(),
        query: String::new(),
        examples: Vec::new(),
        target: None,
        edge: 0,
        height: 20,
        info: Info::default(),
        steps: 0,
        restart: false,
    };
    if std::thread::Builder::new().spawn(move || worker.run(&file)).is_err() {
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(Search {
        tx,
        socket,
        shared,
        page: Page::default(),
    }))
}
#[no_mangle]
pub unsafe extern "C" fn th_search_fd(p: *const Search) -> c_int {
    p.as_ref().map_or(-1, |s| s.socket.as_raw_fd())
}
#[no_mangle]
pub unsafe extern "C" fn th_search_close(p: *mut Search) {
    if !p.is_null() {
        drop(Box::from_raw(p))
    }
}
#[no_mangle]
pub unsafe extern "C" fn th_search_source(p: &Search, s: Scope) {
    let _ = p.tx.send(Request::Source(s));
}
#[no_mangle]
pub unsafe extern "C" fn th_search_edit(
    p: &Search,
    q: *const c_char,
    action: i32,
    h: *const Hit,
    height: usize,
    generation: u64,
) {
    let _ = p.tx.send(Request::Edit(
        CStr::from_ptr(q).to_string_lossy().into_owned(),
        action,
        h.as_ref().copied(),
        height,
        generation,
    ));
}
#[no_mangle]
pub unsafe extern "C" fn th_search_page(p: &mut Search) -> Info {
    let _ = p.socket.read(&mut [0; 64]);
    if let Some(page) = p.shared.lock().unwrap().take() {
        p.page = page;
    }
    p.page.info
}
#[no_mangle]
pub unsafe extern "C" fn th_search_row(p: &Search, i: usize, hit: &mut Hit) -> *const c_char {
    let Some((h, s)) = p.page.rows.get(i) else {
        return std::ptr::null();
    };
    *hit = *h;
    s.as_ptr()
}
mod landing;

#[cfg(test)]
mod tests;
