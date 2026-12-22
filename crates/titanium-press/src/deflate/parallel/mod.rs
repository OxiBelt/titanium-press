//! One call on several threads (feature `std`).
//!
//! The threads live only as long as the call. The output is always that
//! of the serial function: the number of threads changes only the time.

mod decode;
mod encode;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;

pub(crate) use decode::inflate;
pub(crate) use encode::{compress, splits};

/// Runs `work` on `threads` threads at the same time, one of which is the
/// calling one. If the system does not give that many, the others do the
/// work: `work` has to take its jobs from a shared queue.
fn on_threads(threads: usize, work: impl Fn() + Sync) {
    thread::scope(|scope| {
        for _ in 1..threads {
            if thread::Builder::new().spawn_scoped(scope, &work).is_err() {
                break;
            }
        }
        work();
    });
}

/// Locks `mutex`. A thread that panics with the lock ends the call with a
/// panic as well, so what it leaves behind is never used.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
