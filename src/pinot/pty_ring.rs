//! Section 8.6 bounded `64 KiB` non-blocking PTY master `POLLOUT` input ring
//! with bounded FIFO overflow queue (`PTY_INPUT_OVERFLOW_CAP`) so large `?2004h`
//! pastes never drop trailing body bytes or closing `\x1b[201~`.

/// Default hard capacity of the non-blocking PTY master input ring (64 KiB).
pub const PTY_INPUT_RING_CAP: usize = 64 * 1024;
/// Maximum overflow suffix bytes held above the 64 KiB ring while draining over `POLLOUT`.
pub const PTY_INPUT_OVERFLOW_CAP: usize = 16 * 1024 * 1024;
/// Warn clients with `DN_EVENT(InputBackpressure)` above 75% occupancy.
pub const BACKPRESSURE_WARN_THRESHOLD: usize = (PTY_INPUT_RING_CAP * 3) / 4;

/// Fixed-capacity ring buffer with bounded FIFO overflow preventing viewer input
/// from blocking the event loop or dropping paste suffixes.
pub struct PtyInputRing {
    buf: Vec<u8>,
    head: usize,
    len: usize,
    cap: usize,
    overflow: Vec<u8>,
    overflow_head: usize,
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
            overflow: Vec::new(),
            overflow_head: 0,
            warned: false,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn overflow_len(&self) -> usize {
        self.overflow.len().saturating_sub(self.overflow_head)
    }

    #[inline]
    pub fn total_pending(&self) -> usize {
        self.len.saturating_add(self.overflow_len())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.overflow_len() == 0
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.cap.saturating_sub(self.len)
    }

    #[inline]
    pub fn free_capacity(&self) -> usize {
        if self.overflow_len() == 0 {
            self.remaining().saturating_add(PTY_INPUT_OVERFLOW_CAP)
        } else {
            PTY_INPUT_OVERFLOW_CAP.saturating_sub(self.overflow_len())
        }
    }

    /// Atomically enqueue all bytes or none, so framed sequences like `?2004h`
    /// bracketed paste never lose their closing `\x1b[201~` at queue saturation.
    pub fn enqueue_all_or_none(&mut self, data: &[u8]) -> (bool, Option<u16>) {
        if data.is_empty() {
            return (true, None);
        }
        if data.len() > self.free_capacity() {
            self.warned = true;
            return (false, Some(self.total_pending().min(u16::MAX as usize) as u16));
        }
        let (_, warn) = self.enqueue(data);
        (true, warn)
    }

    #[inline]
    pub fn needs_pollout(&self) -> bool {
        !self.is_empty()
    }

    /// Push only into the fixed 64 KiB ring without allocating overflow.
    /// Returns `(bytes_accepted, emit_backpressure_warning)`.
    pub fn push(&mut self, data: &[u8]) -> (usize, Option<u16>) {
        let take = data.len().min(self.remaining());
        self.write_ring_bytes(&data[..take]);
        let warn = self.maybe_warn(take < data.len());
        (take, warn)
    }

    /// Enqueue all bytes in strict FIFO order: fills the 64 KiB ring first (zero
    /// allocation for normal writes) and retains any suffix in the bounded overflow
    /// queue to drain over subsequent `POLLOUT` notifications.
    pub fn enqueue(&mut self, data: &[u8]) -> (usize, Option<u16>) {
        if data.is_empty() {
            return (0, None);
        }
        let mut accepted = 0usize;
        if self.overflow_len() == 0 {
            let direct = data.len().min(self.remaining());
            self.write_ring_bytes(&data[..direct]);
            accepted = direct;
        }
        if accepted < data.len() {
            let rem_cap = PTY_INPUT_OVERFLOW_CAP.saturating_sub(self.overflow_len());
            let extra = (data.len() - accepted).min(rem_cap);
            if extra > 0 {
                self.overflow.extend_from_slice(&data[accepted..accepted + extra]);
                accepted += extra;
            }
        }
        let warn = self.maybe_warn(self.overflow_len() > 0 || accepted < data.len());
        (accepted, warn)
    }

    fn write_ring_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let tail = (self.head + self.len) % self.cap;
        let first = bytes.len().min(self.cap - tail);
        self.buf[tail..tail + first].copy_from_slice(&bytes[..first]);
        let rem = bytes.len() - first;
        if rem > 0 {
            self.buf[..rem].copy_from_slice(&bytes[first..]);
        }
        self.len += bytes.len();
    }

    fn maybe_warn(&mut self, force: bool) -> Option<u16> {
        let total = self.total_pending();
        if (force || total >= BACKPRESSURE_WARN_THRESHOLD) && !self.warned {
            self.warned = true;
            Some(total.min(u16::MAX as usize) as u16)
        } else {
            None
        }
    }

    fn refill_from_overflow(&mut self) {
        let avail = self.overflow_len();
        if avail == 0 {
            return;
        }
        let take = avail.min(self.remaining());
        if take > 0 {
            let start = self.overflow_head;
            let slice = &self.overflow[start..start + take];
            let tail = (self.head + self.len) % self.cap;
            let first = take.min(self.cap - tail);
            self.buf[tail..tail + first].copy_from_slice(&slice[..first]);
            let rem = take - first;
            if rem > 0 {
                self.buf[..rem].copy_from_slice(&slice[first..]);
            }
            self.len += take;
            self.overflow_head += take;
        }
        if self.overflow_head >= self.overflow.len() {
            self.overflow.clear();
            self.overflow_head = 0;
            if self.overflow.capacity() > PTY_INPUT_RING_CAP {
                self.overflow.shrink_to(0);
            }
        }
    }

    /// Contiguous front slice ready for a single non-blocking `write(2)` call.
    pub fn front_slice(&self) -> &[u8] {
        let avail = self.len.min(self.cap - self.head);
        &self.buf[self.head..self.head + avail]
    }

    /// Consume `n` bytes after `write(2)` succeeds and refill from overflow.
    pub fn consume(&mut self, n: usize) {
        let take = n.min(self.len);
        self.head = (self.head + take) % self.cap;
        self.len -= take;
        self.refill_from_overflow();
        if self.total_pending() < BACKPRESSURE_WARN_THRESHOLD / 2 {
            self.warned = false;
        }
    }

    /// Flush into a caller-supplied non-blocking writer closure (returns bytes written).
    pub fn flush_with<F>(&mut self, mut writer: F) -> usize
    where
        F: FnMut(&[u8]) -> isize,
    {
        let mut total = 0usize;
        while !self.is_empty() {
            if self.len == 0 {
                self.refill_from_overflow();
            }
            let chunk = self.front_slice();
            let chunk_len = chunk.len();
            if chunk_len == 0 {
                break;
            }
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
