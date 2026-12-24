//! One call on several threads (feature `std`).
//!
//! The threads live only as long as the call. The output is always that
//! of the serial function: the number of threads changes only the time.

mod decode;
mod encode;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use std::panic::resume_unwind;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;

pub(crate) use decode::{inflate, zeroed};
pub(crate) use encode::{Piece, compress, join_jobs, splits};

/// Runs `work` on `threads` threads at the same time, one of which is the
/// calling one. If the system does not give that many, the others do the
/// work: `work` has to take its jobs from a shared queue.
pub(crate) fn on_threads(threads: usize, work: impl Fn() + Sync) {
    thread::scope(|scope| {
        let start = |_| thread::Builder::new().spawn_scoped(scope, &work).ok();
        let others: Vec<_> = (1..threads).map_while(start).collect();
        work();
        // The scope itself waits only for `work`, not for what a thread
        // does after it, such as giving back its memory.
        for other in others {
            if let Err(panic) = other.join() {
                resume_unwind(panic);
            }
        }
    });
}

/// Locks `mutex`. A thread that panics with the lock ends the call with a
/// panic as well, so what it leaves behind is never used.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
