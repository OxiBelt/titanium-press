//! The threads of a call end with it.

#![allow(clippy::unwrap_used)]

use alloc::boxed::Box;
use core::cell::RefCell;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;

#[test]
fn nothing_of_a_thread_outlives_the_call() {
    /// Takes a while to drop.
    struct Late;
    impl Drop for Late {
        fn drop(&mut self) {
            thread::sleep(Duration::from_millis(20));
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    static DROPPED: AtomicUsize = AtomicUsize::new(0);
    std::thread_local!(static LATE: RefCell<Option<Late>> = const { RefCell::new(None) });
    let caller = thread::current().id();
    for threads in 0..5_usize {
        DROPPED.store(0, Ordering::Relaxed);
        on_threads(threads, || {
            if thread::current().id() != caller {
                LATE.set(Some(Late));
            }
        });
        assert_eq!(DROPPED.load(Ordering::Relaxed), threads.saturating_sub(1));
    }
}

#[test]
fn a_panic_comes_out_as_it_is() {
    let caller = thread::current().id();
    for threads in 2..5_usize {
        let done = AtomicUsize::new(0);
        let work = || {
            if thread::current().id() != caller {
                resume_unwind(Box::new(threads));
            }
            done.fetch_add(1, Ordering::Relaxed);
        };
        let panic = catch_unwind(AssertUnwindSafe(|| on_threads(threads, work)));
        assert_eq!(panic.unwrap_err().downcast_ref(), Some(&threads));
        assert_eq!(done.load(Ordering::Relaxed), 1);
    }
}
