//! Only for the experiment: values from the environment, and how much time
//! the threads spend with what.

use alloc::string::String;
use core::cell::Cell;
use core::fmt::Write;
use core::hint::spin_loop;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use super::Work;

/// The value of a variable, if it is a number.
pub(super) fn env(name: &str, default: usize) -> usize {
    let value = std::env::var(name).ok();
    value.and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Write,
    Find,
    Fill,
    Hash,
    Decode,
    Draft,
    Link,
    Free,
    /// Asleep.
    Wait,
    /// Looking for work.
    Look,
    /// Until the lock was there, and how long it was held.
    Lock,
    Held,
    All,
}

const KINDS: usize = Kind::All as usize + 1;
const NAMES: [&str; KINDS] = [
    "write", "find", "fill", "hash", "decode", "draft", "link", "free", "wait", "look", "lock",
    "held", "all",
];

static TIMES: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static COUNTS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

std::thread_local! {
    static MINE: [Cell<(u64, u64)>; KINDS] = const { [const { Cell::new((0, 0)) }; KINDS] };
    /// The time of the steps and waits that are done, to take it off the
    /// step around them.
    static INNER: Cell<u64> = const { Cell::new(0) };
}

/// A step that is measured until this is dropped.
pub(super) struct Timer {
    kind: Kind,
    start: Instant,
    inner: u64,
}

impl Timer {
    pub(super) fn new(kind: Kind) -> Self {
        Self {
            kind,
            start: Instant::now(),
            inner: INNER.get(),
        }
    }

    pub(super) fn of(work: &Work<'_, '_>) -> Self {
        Self::new(match work {
            Work::Urgent(super::Urgent::Write(..)) => Kind::Write,
            Work::Urgent(super::Urgent::Find(_)) => Kind::Find,
            Work::Fill(_) => Kind::Fill,
            Work::Hash(_) => Kind::Hash,
            Work::Decode(..) => Kind::Decode,
            Work::Draft(..) => Kind::Draft,
            Work::Link(_) => Kind::Link,
            Work::Free(..) => Kind::Free,
        })
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let all = self.start.elapsed().as_nanos() as u64;
        let inner = INNER.get() - self.inner;
        MINE.with(|mine| {
            let mine = &mine[self.kind as usize];
            let (time, count) = mine.get();
            mine.set((time + all.saturating_sub(inner), count + 1));
        });
        if !matches!(self.kind, Kind::Held) {
            INNER.set(self.inner + all);
        }
    }
}

/// Adds the times of this thread to those of all.
pub(super) fn flush() {
    MINE.with(|mine| {
        for (index, mine) in mine.iter().enumerate() {
            let (time, count) = mine.replace((0, 0));
            TIMES[index].fetch_add(time, Ordering::Relaxed);
            COUNTS[index].fetch_add(count, Ordering::Relaxed);
        }
    });
}

/// Prints the times of all threads, in thread-ms, and the counts.
pub(super) fn print(threads: usize, wall: Duration, free: Duration) {
    let mut line = String::new();
    let wall = wall.as_secs_f64() * 1e3;
    let free = free.as_secs_f64() * 1e3;
    let _ = write!(line, "T{threads} wall {wall:.1}: free {free:.1}");
    for (index, name) in NAMES.iter().enumerate() {
        let time = TIMES[index].swap(0, Ordering::Relaxed) as f64 / 1e6;
        let count = COUNTS[index].swap(0, Ordering::Relaxed);
        let _ = write!(line, " {name} {time:.1} ({count})");
    }
    std::eprintln!("{line}");
}

/// The state, and whether a thread has it.
pub(super) struct Shared<T> {
    state: Mutex<T>,
    held: AtomicBool,
    /// How often a thread looks whether it can have it before it sleeps.
    spin: usize,
}

impl<T> Shared<T> {
    pub(super) fn new(state: T) -> Self {
        Self {
            state: Mutex::new(state),
            held: AtomicBool::new(false),
            spin: env("TP_SPIN", 1000),
        }
    }

    pub(super) fn into_inner(self) -> T {
        let state = self.state.into_inner();
        state.unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self) -> MutexGuard<'_, T> {
        for _ in 0..self.spin {
            if !self.held.load(Ordering::Relaxed) {
                match self.state.try_lock() {
                    Ok(guard) => return guard,
                    Err(TryLockError::Poisoned(error)) => return error.into_inner(),
                    Err(TryLockError::WouldBlock) => {}
                }
            }
            spin_loop();
        }
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The state while a thread has it.
pub(super) struct Held<'a, T> {
    guard: Option<MutexGuard<'a, T>>,
    held: &'a AtomicBool,
    _timer: Option<Timer>,
}

/// Waits for the state.
pub(super) fn lock<T>(state: &Shared<T>) -> Held<'_, T> {
    let timer = Timer::new(Kind::Lock);
    let guard = state.get();
    state.held.store(true, Ordering::Relaxed);
    drop(timer);
    Held {
        guard: Some(guard),
        held: &state.held,
        _timer: Some(Timer::new(Kind::Held)),
    }
}

impl<T> Drop for Held<'_, T> {
    fn drop(&mut self) {
        if self.guard.is_some() {
            self.held.store(false, Ordering::Relaxed);
        }
    }
}

impl<'a, T> Held<'a, T> {
    /// Sleeps until there is a call.
    pub(super) fn wait(mut self, wake: &Condvar) -> Self {
        let guard = self.guard.take();
        let held = self.held;
        held.store(false, Ordering::Relaxed);
        drop(self);
        let _timer = Timer::new(Kind::Wait);
        let guard = guard.map(|guard| wake.wait(guard).unwrap_or_else(PoisonError::into_inner));
        held.store(true, Ordering::Relaxed);
        Self {
            guard,
            held,
            _timer: Some(Timer::new(Kind::Held)),
        }
    }
}

impl<T> Deref for Held<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.guard.as_deref().unwrap()
    }
}

impl<T> DerefMut for Held<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.guard.as_deref_mut().unwrap()
    }
}
