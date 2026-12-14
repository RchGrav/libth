//! Page readers share immutable snapshots. Taking a socket notification does
//! not consume another reader's update. A slow reader sees the newest page.
use super::Page;
use crate::{Error, Result};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::task::Waker;
use std::time::Duration;

#[derive(Default)]
struct State {
    sequence: u64,
    page: Option<Arc<Page>>,
    pending: bool,
    closed: bool,
    listeners: Vec<Weak<Waker>>,
}

impl State {
    fn listeners(&mut self) -> Vec<Arc<Waker>> {
        let mut live = Vec::new();
        self.listeners.retain(|weak| match weak.upgrade() {
            Some(w) => {
                live.push(w);
                true
            }
            None => false,
        });
        live
    }
}

#[derive(Default)]
pub(super) struct Mailbox {
    state: Mutex<State>,
    changed: Condvar,
}

pub(super) type Shared = Arc<Mailbox>;

impl Mailbox {
    pub(super) fn publish(&self, page: Page) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        state.sequence += 1;
        state.page = Some(Arc::new(page));
        let signal = !std::mem::replace(&mut state.pending, true);
        let listeners = state.listeners();
        drop(state);
        self.notify(listeners);
        signal
    }

    pub(super) fn take(&self) -> Option<Arc<Page>> {
        let mut state = self.state.lock().unwrap();
        state.pending = false;
        state.page.clone()
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        state.closed = true;
        let listeners = state.listeners();
        drop(state);
        self.notify(listeners);
    }

    fn notify(&self, listeners: Vec<Arc<Waker>>) {
        self.changed.notify_all();
        for w in listeners {
            w.wake_by_ref();
        }
    }
}

#[derive(Clone)]
pub struct Watch(pub(super) Shared);

impl Watch {
    /// Register before reading. Publication and close wake every registered
    /// reader. Drop the last strong reference to stop listening. The worker
    /// invokes wakers outside the mailbox lock, so they can request a page.
    pub fn listen(&self, listener: &Arc<Waker>) {
        let mut state = self.0.state.lock().unwrap();
        if state.closed {
            return;
        }
        state.listeners.retain(|w| w.strong_count() > 0);
        let listener = Arc::downgrade(listener);
        if !state.listeners.iter().any(|w| w.ptr_eq(&listener)) {
            state.listeners.push(listener);
        }
    }

    /// Read the most recent page with a sequence number local to this search.
    pub fn latest(&self) -> Option<(u64, Arc<Page>)> {
        let state = self.0.state.lock().unwrap();
        state
            .page
            .as_ref()
            .filter(|_| !state.closed)
            .map(|p| (state.sequence, p.clone()))
    }

    /// Wait for a newer snapshot. Zero requests the first available page.
    /// A timeout returns None. Dropping the search wakes all waiting readers.
    pub fn wait(&self, after: u64, timeout: Duration) -> Result<Option<(u64, Arc<Page>)>> {
        let state = self.0.state.lock().unwrap();
        if after > state.sequence {
            return Err(Error::InvalidArg);
        }
        let state = if timeout.is_zero() {
            state
        } else {
            self.0
                .changed
                .wait_timeout_while(state, timeout, |s| !s.closed && s.sequence == after)
                .unwrap()
                .0
        };
        if state.closed {
            return Err(Error::Io);
        }
        Ok(state
            .page
            .as_ref()
            .filter(|_| state.sequence > after)
            .map(|p| (state.sequence, p.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        task::Wake,
    };

    struct Reader(Watch, AtomicUsize);

    impl Wake for Reader {
        fn wake(self: Arc<Self>) {
            let _ = self.0.latest();
            self.1.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn registration_does_not_own_readers_or_hold_the_mailbox_during_a_wake() {
        let shared = Shared::default();
        let watch = Watch(shared.clone());
        let reader = Arc::new(Reader(watch.clone(), AtomicUsize::new(0)));
        let w = Arc::new(Waker::from(reader.clone()));
        watch.listen(&w);
        watch.listen(&w);
        assert!(shared.publish(Page::default()));
        assert!(!shared.publish(Page::default()));
        assert_eq!(reader.1.load(Ordering::Relaxed), 2);
        assert_eq!(watch.wait(0, Duration::ZERO).unwrap().unwrap().0, 2);
        drop(w);
        shared.publish(Page::default());
        assert_eq!(reader.1.load(Ordering::Relaxed), 2);
        let next = Arc::new(Waker::from(reader.clone()));
        watch.listen(&next);
        shared.close();
        shared.close();
        assert_eq!(reader.1.load(Ordering::Relaxed), 3);
        assert!(watch.wait(0, Duration::ZERO).is_err());
    }
}
