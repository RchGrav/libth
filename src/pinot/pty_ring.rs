//! Section 8.6 bounded `64 KiB` non-blocking PTY master `POLLOUT` input ring.

/// Default hard capacity of the non-blocking PTY master input ring (64 KiB).
pub const PTY_INPUT_RING_CAP: usize = 64 * 1024;
/// Warn clients with `DN_EVENT(InputBackpressure)` above 75% occupancy.
pub const BACKPRESSURE_WARN_THRESHOLD: usize = (PTY_INPUT_RING_CAP * 3) / 4;

/// Fixed-capacity ring buffer preventing viewer input from blocking the event loop.
pub struct PtyInputRing {
    buf: Vec<u8>,
    head: usize,
    len: usize,
    cap: usize,
    warned: bool,
}

impl Default for PtyInputRing {
    fn default() -> Self {
        Self::new(PTY_INPUT_RING_CAP)
    }
}

impl PtyInputRing {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: vec![0u8; cap],
            head: 0,
            len: 0,
            cap,
            warned: false,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.cap.saturating_sub(self.len)
    }

    #[inline]
    pub fn needs_pollout(&self) -> bool {
        self.len > 0
    }

    /// Push as many bytes as fit without blocking.
    /// Returns `(bytes_accepted, emit_backpressure_warning)`.
    pub fn push(&mut self, data: &[u8]) -> (usize, Option<u16>) {
        let take = data.len().min(self.remaining());
        let tail = (self.head + self.len) % self.cap;
        let first = take.min(self.cap - tail);
        self.buf[tail..tail + first].copy_from_slice(&data[..first]);
        let rem = take - first;
        if rem > 0 {
            self.buf[..rem].copy_from_slice(&data[first..take]);
        }
        self.len += take;
        let warn = if take < data.len() || self.len >= BACKPRESSURE_WARN_THRESHOLD {
            if !self.warned {
                self.warned = true;
                Some(self.len.min(u16::MAX as usize) as u16)
            } else {
                None
            }
        } else {
            None
        };
        (take, warn)
    }

    /// Contiguous front slice ready for a single non-blocking `write(2)` call.
    pub fn front_slice(&self) -> &[u8] {
        let avail = self.len.min(self.cap - self.head);
        &self.buf[self.head..self.head + avail]
    }

    /// Consume `n` bytes after `write(2)` succeeds.
    pub fn consume(&mut self, n: usize) {
        let take = n.min(self.len);
        self.head = (self.head + take) % self.cap;
        self.len -= take;
        if self.len < BACKPRESSURE_WARN_THRESHOLD / 2 {
            self.warned = false;
        }
    }

    /// Flush into a caller-supplied non-blocking writer closure (returns bytes written).
    pub fn flush_with<F>(&mut self, mut writer: F) -> usize
    where
        F: FnMut(&[u8]) -> isize,
    {
        let mut total = 0usize;
        while self.len > 0 {
            let chunk = self.front_slice();
            let chunk_len = chunk.len();
            let n = writer(chunk);
            if n <= 0 {
                break;
            }
            let wrote = (n as usize).min(chunk_len);
            self.consume(wrote);
            total += wrote;
            if wrote < chunk_len {
                break;
            }
        }
        total
    }
}
