//! The pool of queries: which one goes next.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use core::cell::RefCell;
use core::fmt;
use core::mem::{self, ManuallyDrop};
use core::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread_local;
use std::time::{Duration, Instant};

use ::tokio::runtime::{Handle, Id};
use ::tokio::sync::oneshot;

use super::{PoolError, processors};

/// Which of the waiting queries goes first.
///
/// Queries of the same priority go in the order in which they came.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PriorityOrder {
    /// The one with the largest number: 10 goes before 1, and 1 before -5.
    #[default]
    Descending,
    /// The one with the smallest number: -5 goes before 1, and 1 before 10.
    Ascending,
}

impl PriorityOrder {
    /// A number that is the smaller, the earlier the priority goes.
    const fn rank(self, priority: i64) -> i64 {
        match self {
            // Unlike a negation, this has no overflow.
            Self::Descending => !priority,
            Self::Ascending => priority,
        }
    }
}

/// The options of a [`QueryPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QueryOptions {
    /// The most queries that run at the same time (default: the number of
    /// processors).
    pub max_running: NonZeroUsize,
    /// The most queries that wait. One that comes when there are as many is
    /// refused with [`PoolError::Full`], whatever its priority. `None`, the
    /// default, is unlimited.
    pub max_waiting: Option<usize>,
    /// Which priority goes first (default: the largest number).
    pub order: PriorityOrder,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            max_running: processors(),
            max_waiting: None,
            order: PriorityOrder::default(),
        }
    }
}

/// Decides which queries run, by their priority.
///
/// A query is any piece of work that asks for a [`QueryPermit`] and keeps it
/// as long as it works. When all permits are in use, queries wait, and each
/// permit that is given back goes to the waiting query that is first by
/// [`QueryOptions::order`]. A query that has its permit is never
/// interrupted. Long work can give its permit back from time to time, so
/// that queries that go before it get their turn:
///
/// ```
/// use std::num::NonZeroUsize;
/// use titanium_press::deflate::Level;
/// use titanium_press::pool::{ContextPool, Encoding, QueryOptions, QueryPool};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let queries = QueryPool::new(QueryOptions {
///     max_running: NonZeroUsize::new(2).unwrap(),
///     ..QueryOptions::default()
/// });
/// let contexts = ContextPool::default();
///
/// let mut stream = Vec::new();
/// let mut encoder = contexts.encoder(Encoding::Zlib(Level::DEFAULT));
/// for piece in [&b"hello, "[..], b"world"] {
///     // A stream in the background: anything above -10 goes first.
///     let permit = queries.acquire(-10).await?;
///     encoder.write(piece, &mut stream);
///     drop(permit);
/// }
/// encoder.finish(&mut stream);
/// # assert_eq!(stream, titanium_press::zlib::compress(b"hello, world", Level::DEFAULT));
/// # Ok::<(), titanium_press::pool::PoolError>(())
/// # }).unwrap();
/// ```
///
/// The order is strict: while queries keep coming that go before it, a query
/// waits for ever. Where that must not happen, let the numbers depend on
/// the time as well, for example a deadline with
/// [`PriorityOrder::Ascending`].
///
/// Cloning gives another handle to the same pool.
#[derive(Clone)]
pub struct QueryPool {
    shared: Arc<Shared>,
}

struct Shared {
    options: QueryOptions,
    state: Mutex<State>,
}

/// The rank of a query and the number of queries that came before it.
type Key = (i64, u64);

/// The work of a query that the pool runs itself. After a panic, its thread
/// hands the permit on instead of taking the next query.
pub(super) type Job = Box<dyn FnOnce() + Send>;

/// A query, and what to do when its turn comes.
pub(super) enum Entry {
    /// Send it the permit.
    Acquire(oneshot::Sender<QueryPermit>),
    /// Run it on a thread of the runtime for blocking work.
    Run(Handle, Job),
}

/// A thread takes no other query from the queue after this time, but hands
/// its permit on. Until then, it saves the hand-over, which can take longer
/// than a short query. After that, it gives the runtime a chance to use the
/// thread for something else, or to shut down.
const STINT: Duration = Duration::from_millis(10);

/// Queries wait only while all permits are in use.
struct State {
    waiting: BTreeMap<Key, Entry>,
    /// The permits in use.
    running: usize,
    /// The number of queries that have come.
    came: u64,
}

/// Queries to start, each with its permit.
type Later = VecDeque<(Entry, QueryPermit)>;

thread_local! {
    /// While this thread starts a query: the queries that it has to start
    /// after that one. Without a destructor, it can still be used when a
    /// permit is dropped at the end of the thread. The queue never stays, so
    /// nothing leaks.
    static STARTING: RefCell<ManuallyDrop<Option<Later>>> =
        const { RefCell::new(ManuallyDrop::new(None)) };
}

/// Starts a query with its permit.
///
/// That can give the permit back right here, for instance if the runtime
/// has shut down, and so lead to this function again for the next query.
/// The inner call leaves that query to the outer one, or a long queue would
/// overflow the stack.
fn start(entry: Entry, permit: QueryPermit) {
    let mut next = Some((entry, permit));
    let outer = STARTING.try_with(|later| match &mut **later.borrow_mut() {
        Some(later) => {
            later.extend(next.take());
            false
        }
        none => {
            *none = Some(VecDeque::new());
            true
        }
    });
    while let Some((entry, permit)) = next {
        // A panic comes from tokio, if the system has no thread for it, or
        // from the waker of a query. It has been reported, the query
        // concerned gets no result, and the others must go on.
        let result = catch_unwind(AssertUnwindSafe(|| match entry {
            // If the query has left, this drops the permit.
            Entry::Acquire(grant) => drop(grant.send(permit)),
            // If the runtime has shut down, this drops the job and the permit.
            Entry::Run(runtime, job) => {
                let id = runtime.id();
                runtime.spawn_blocking(move || permit.run(id, job));
            }
        }));
        if let Err(panic) = result {
            // Its drop could panic in turn.
            mem::forget(panic);
        }
        let later = STARTING.try_with(|later| later.borrow_mut().as_mut()?.pop_front());
        next = later.ok().flatten();
    }
    if outer == Ok(true) {
        let _ = STARTING.try_with(|later| later.borrow_mut().take());
    }
}

impl Shared {
    /// Nothing that comes from a caller runs with the lock, not even the
    /// drop of an input.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for QueryPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.shared.lock();
        let (running, waiting) = (state.running, state.waiting.len());
        drop(state);
        f.debug_struct("QueryPool")
            .field("options", &self.shared.options)
            .field("running", &running)
            .field("waiting", &waiting)
            .finish()
    }
}

impl Default for QueryPool {
    fn default() -> Self {
        Self::new(QueryOptions::default())
    }
}

impl QueryPool {
    /// A pool with `options`.
    #[must_use]
    pub fn new(options: QueryOptions) -> Self {
        Self {
            shared: Arc::new(Shared {
                options,
                state: Mutex::new(State {
                    waiting: BTreeMap::new(),
                    running: 0,
                    came: 0,
                }),
            }),
        }
    }

    /// The options of the pool.
    #[must_use]
    pub fn options(&self) -> QueryOptions {
        self.shared.options
    }

    /// The number of queries that have a permit.
    #[must_use]
    pub fn running(&self) -> usize {
        self.shared.lock().running
    }

    /// The number of queries that wait for a permit.
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.shared.lock().waiting.len()
    }

    /// Waits for a permit to run a query with this `priority`.
    ///
    /// The query comes to the pool when the future is first polled, and
    /// leaves it when the future is dropped. A permit goes to its query at
    /// once, so a future that is polled no longer, but not dropped either,
    /// may hold one back from all others.
    ///
    /// Hold the permit only for work that keeps a processor busy, not while
    /// waiting for input. Work that takes long should not run in an
    /// asynchronous task itself: see tokio's `spawn_blocking`, which the
    /// permit can be moved into.
    ///
    /// # Errors
    ///
    /// [`PoolError::Full`] if there are already
    /// [`QueryOptions::max_waiting`] queries waiting.
    pub async fn acquire(&self, priority: i64) -> Result<QueryPermit, PoolError> {
        let (grant, granted) = oneshot::channel();
        let _place = self.enter(priority, Entry::Acquire(grant))?;
        granted.await.map_err(|_| PoolError::NotRun)
    }

    /// Starts `query`, now or when its turn comes. It is dropped instead if
    /// the returned place is dropped before.
    pub(super) fn enter(&self, priority: i64, query: Entry) -> Result<Place, PoolError> {
        let options = &self.shared.options;
        let mut state = self.shared.lock();
        // Also a query that starts at once needs a key of its own: its place
        // must not take another query out.
        let key = (options.order.rank(priority), state.came);
        state.came += 1;
        if state.running < options.max_running.get() {
            state.running += 1;
            drop(state);
            let shared = Arc::clone(&self.shared);
            start(query, QueryPermit { shared });
        } else {
            let waiting = state.waiting.len();
            if options.max_waiting.is_some_and(|max| waiting >= max) {
                drop(state);
                return Err(PoolError::Full);
            }
            state.waiting.insert(key, query);
        }
        Ok(Place {
            shared: Arc::clone(&self.shared),
            key,
        })
    }
}

/// The place of a query in the queue. Dropping it takes the query out, if
/// it still waits.
pub(super) struct Place {
    shared: Arc<Shared>,
    key: Key,
}

impl Drop for Place {
    fn drop(&mut self) {
        let query = self.shared.lock().waiting.remove(&self.key);
        // After the lock: it may own the input of the query.
        drop(query);
    }
}

/// The right to run one query of a [`QueryPool`], until it is dropped.
#[must_use = "the query may run only as long as the permit is held"]
pub struct QueryPermit {
    shared: Arc<Shared>,
}

impl QueryPermit {
    /// Runs `job`, and then those that are next in the queue, on this
    /// thread of the runtime `id`, which may block. Queries of other
    /// runtimes stay on their own, which may have shut down.
    fn run(self, id: Id, job: Job) {
        let began = Instant::now();
        job();
        while began.elapsed() < STINT {
            let mut state = self.shared.lock();
            let job = match state.waiting.first_entry() {
                Some(first) if matches!(first.get(), Entry::Run(runtime, _) if runtime.id() == id) => {
                    first.remove()
                }
                _ => break,
            };
            drop(state);
            if let Entry::Run(_, job) = job {
                job();
            }
        }
    }
}

impl fmt::Debug for QueryPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueryPermit").finish_non_exhaustive()
    }
}

impl Drop for QueryPermit {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        let Some((_, query)) = state.waiting.pop_first() else {
            state.running -= 1;
            return;
        };
        drop(state);
        // The permit goes on to that query.
        let shared = Arc::clone(&self.shared);
        start(query, Self { shared });
    }
}

#[cfg(test)]
mod tests {
    use alloc::task::Wake;
    use alloc::vec::Vec;
    use core::future::Future;
    use core::task::{Context, Poll, Waker};
    use std::thread;

    use super::*;

    /// A pool with its only permit.
    fn in_use() -> (QueryPool, QueryPermit) {
        let queries = QueryPool::new(QueryOptions {
            max_running: NonZeroUsize::MIN,
            ..QueryOptions::default()
        });
        let shared = Arc::clone(&queries.shared);
        shared.lock().running = 1;
        (queries, QueryPermit { shared })
    }

    /// Queries that no longer wait, but are still in the queue.
    fn dead_queries(queries: &QueryPool, count: usize) -> Vec<Place> {
        let enter = |_| queries.enter(0, Entry::Acquire(oneshot::channel().0)).ok();
        let places: Vec<_> = (0..count).filter_map(enter).collect();
        assert_eq!(queries.waiting(), count);
        places
    }

    #[test]
    fn a_permit_passes_queries_that_no_longer_wait() {
        let (queries, permit) = in_use();
        // Enough to overflow the stack, if each one started the next.
        let _places = dead_queries(&queries, 100_000);
        drop(permit);
        assert_eq!((queries.running(), queries.waiting()), (0, 0));
    }

    #[test]
    fn a_permit_can_be_dropped_at_the_end_of_its_thread() {
        thread_local! {
            static LAST: RefCell<Option<QueryPermit>> = const { RefCell::new(None) };
        }
        let (queries, permit) = in_use();
        let _places = dead_queries(&queries, 100_000);
        let result = thread::spawn(move || {
            // Its destructor runs after those of what is used later.
            LAST.with(|last| *last.borrow_mut() = None);
            let (others, other) = in_use();
            let _places = dead_queries(&others, 1);
            drop(other);
            LAST.with(|last| *last.borrow_mut() = Some(permit));
        });
        assert!(result.join().is_ok());
        assert_eq!((queries.running(), queries.waiting()), (0, 0));
    }

    #[test]
    fn a_waker_that_panics_holds_nobody_up() {
        /// The payload of a panic that panics again when it is dropped.
        struct Payload;
        impl Drop for Payload {
            fn drop(&mut self) {
                panic!("in the payload");
            }
        }
        struct Panics;
        impl Wake for Panics {
            fn wake(self: Arc<Self>) {
                std::panic::panic_any(Payload);
            }
        }
        let (queries, permit) = in_use();
        let mut first = Box::pin(queries.acquire(1));
        let mut second = Box::pin(queries.acquire(0));
        let waker = Waker::from(Arc::new(Panics));
        let poll = first.as_mut().poll(&mut Context::from_waker(&waker));
        assert!(poll.is_pending());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(permit);
        assert_eq!((queries.running(), queries.waiting()), (1, 1));
        drop(first);
        assert!(matches!(second.as_mut().poll(&mut cx), Poll::Ready(Ok(_))));
        assert_eq!((queries.running(), queries.waiting()), (0, 0));
    }
}
