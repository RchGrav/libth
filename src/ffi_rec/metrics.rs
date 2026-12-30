//! Per-thread accounting at the chunk, index and rendered-page boundaries.
//! Count explicitly instrumented buffers, not allocations inside the allocator,
//! codec or third-party containers. No shared counters on the read path.
use std::cell::Cell;

#[repr(C)]
#[derive(Default, Debug, Copy, Clone)]
pub struct Stats {
    pub bytes_read: u64,
    pub bytes_decompressed: u64,
    pub chunks_decoded: u64,
    pub records_visited: u64,
    pub lines_indexed: u64,
    pub bytes_copied: u64,
    pub bytes_allocated: u64,
    pub allocations: u64,
    pub cpu_ns: u64,
    pub chunks_total: u64,
}

thread_local! {
    static COUNTERS: Cell<Stats> = Cell::default();
}

impl std::ops::Sub for Stats {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self {
            bytes_read: self.bytes_read - rhs.bytes_read,
            bytes_decompressed: self.bytes_decompressed - rhs.bytes_decompressed,
            chunks_decoded: self.chunks_decoded - rhs.chunks_decoded,
            records_visited: self.records_visited - rhs.records_visited,
            lines_indexed: self.lines_indexed - rhs.lines_indexed,
            bytes_copied: self.bytes_copied - rhs.bytes_copied,
            bytes_allocated: self.bytes_allocated - rhs.bytes_allocated,
            allocations: self.allocations - rhs.allocations,
            cpu_ns: self.cpu_ns.saturating_sub(rhs.cpu_ns),
            chunks_total: self.chunks_total,
        }
    }
}

pub fn snapshot() -> Stats {
    let mut s = COUNTERS.get();
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } == 0 {
        s.cpu_ns = ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
    }
    s
}

fn update(f: impl FnOnce(&mut Stats)) {
    let mut s = COUNTERS.get();
    f(&mut s);
    COUNTERS.set(s);
}

pub fn indexed(n: usize) {
    update(|s| s.lines_indexed += n as u64);
}
pub fn read(n: usize) {
    update(|s| s.bytes_read += n as u64);
}
pub fn decompressed(n: usize) {
    update(|s| s.bytes_decompressed += n as u64);
}
pub fn allocated(bytes: usize) {
    update(|s| {
        s.allocations += u64::from(bytes != 0);
        s.bytes_allocated += bytes as u64;
    });
}
pub fn copied(bytes: usize) {
    update(|s| s.bytes_copied += bytes as u64);
}
pub fn total(n: usize) {
    update(|s| s.chunks_total = n as u64);
}
pub fn decoded(records: usize) {
    update(|s| {
        s.chunks_decoded += 1;
        s.records_visited += records as u64;
    });
}
pub fn visited(n: usize) {
    update(|s| s.records_visited += n as u64);
}

pub fn merge(delta: Stats) {
    update(|s| {
        s.bytes_read += delta.bytes_read;
        s.bytes_decompressed += delta.bytes_decompressed;
        s.chunks_decoded += delta.chunks_decoded;
        s.records_visited += delta.records_visited;
        s.lines_indexed += delta.lines_indexed;
        s.bytes_copied += delta.bytes_copied;
        s.bytes_allocated += delta.bytes_allocated;
        s.allocations += delta.allocations;
        s.cpu_ns += delta.cpu_ns;
        if delta.chunks_total != 0 {
            s.chunks_total = delta.chunks_total;
        }
    });
}
