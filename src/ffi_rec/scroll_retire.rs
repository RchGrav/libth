//! One join monitor per group of overlapping scroll workers. Workers hand
//! over their own handles only after releasing all I/O. A stalled worker
//! cannot delay reclamation of another worker's stream or descriptors.
use std::cell::RefCell;
use std::sync::{mpsc, Arc, Weak};
use std::thread::{self, JoinHandle};

type Sender = mpsc::SyncSender<JoinHandle<()>>;

#[derive(Default)]
struct Monitor {
    sender: Weak<Sender>,
    join: Option<JoinHandle<()>>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

thread_local! {
    static MONITOR: RefCell<Monitor> = RefCell::default();
}

pub(in crate::ffi_rec) fn acquire() -> Option<Arc<Sender>> {
    MONITOR.with_borrow_mut(|monitor| {
        if let Some(tx) = monitor.sender.upgrade() {
            return Some(tx);
        }
        // One slot suffices. Only exiting workers can encounter backpressure.
        // The last sender disappearing also shuts down the monitor.
        let (tx, rx) = mpsc::sync_channel::<JoinHandle<()>>(1);
        let join = thread::Builder::new()
            .name("pinot-join".into())
            .spawn(move || {
                for worker in rx {
                    let _ = worker.join();
                }
            })
            .ok()?;
        if let Some(previous) = monitor.join.replace(join) {
            // First message in a fresh queue. Even final thread cleanup
            // from an earlier group stays off the caller's thread.
            tx.try_send(previous)
                .expect("new monitor has an empty queue");
        }
        let tx = Arc::new(tx);
        monitor.sender = Arc::downgrade(&tx);
        Some(tx)
    })
}

/// Shutdown barrier, after freeing every handle created by this thread.
#[no_mangle]
pub extern "C" fn th_scroll_drain() {
    drop(MONITOR.take());
}
