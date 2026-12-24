//! The pools of the `tokio` feature: results, order, limits and what
//! happens when queries, inputs or runtimes go away.
#![cfg(feature = "tokio")]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use titanium_press::deflate::{self, DecodeError, InflateOptions, Level};
use titanium_press::pool::{
    ContextPool, Decoding, Encoding, Pool, PoolError, PriorityOrder, Query, QueryOptions, QueryPool,
};
use titanium_press::{gzip, zlib};
use tokio::runtime::{Builder, Runtime};

fn runtime() -> Runtime {
    Builder::new_current_thread().build().unwrap()
}

fn options(max_running: usize) -> QueryOptions {
    QueryOptions {
        max_running: NonZeroUsize::new(max_running).unwrap(),
        ..QueryOptions::default()
    }
}

fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
    pin!(future).poll(&mut Context::from_waker(Waker::noop()))
}

/// Text, runs and noise.
fn sample(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    let text = b"the query with the largest number goes first; ";
    (0..len)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            match (i / 3000) % 4 {
                0 | 2 => text[(i ^ i >> 9) % text.len()],
                1 => b'z',
                _ => state as u8,
            }
        })
        .collect()
}

type Compress = fn(&[u8], Level) -> Vec<u8>;
type Decompress = fn(&[u8], &InflateOptions) -> Result<Vec<u8>, DecodeError>;

/// A format with its functions for a whole input.
type Functions = (
    fn(Level) -> Encoding,
    Compress,
    fn(InflateOptions) -> Decoding,
    Decompress,
);

const FORMATS: [Functions; 3] = [
    (
        Encoding::Deflate,
        deflate::deflate,
        Decoding::Deflate,
        deflate::inflate,
    ),
    (
        Encoding::Zlib,
        zlib::compress,
        Decoding::Zlib,
        zlib::decompress,
    ),
    (
        Encoding::Gzip,
        gzip::compress,
        Decoding::Gzip,
        gzip::decompress,
    ),
];

/// The numbers of queries that run and that wait.
fn counts(queries: &QueryPool) -> (usize, usize) {
    (queries.running(), queries.waiting())
}

#[test]
fn permits_go_by_priority_and_then_by_arrival() {
    let priorities = [3, -1, i64::MIN, 3, 0, i64::MAX, 7, -1, 3];
    for order in [PriorityOrder::Ascending, PriorityOrder::Descending] {
        let queries = QueryPool::new(QueryOptions {
            order,
            ..options(2)
        });
        let mut waiting: Vec<_> = (priorities.iter())
            .map(|&priority| (priority, Box::pin(queries.acquire(priority))))
            .collect();
        // The first two get their permits at once.
        let mut permits = Vec::new();
        for (i, (_, acquire)) in waiting.iter_mut().enumerate() {
            match poll_once(acquire.as_mut()) {
                Poll::Ready(permit) => permits.push(permit.unwrap()),
                Poll::Pending => assert!(i >= 2),
            }
        }
        waiting.drain(..2);
        assert_eq!(counts(&queries), (2, priorities.len() - 2));
        let mut expected: Vec<_> = waiting.iter().map(|(priority, _)| *priority).collect();
        // Stable, and so by arrival among equals.
        expected.sort_by(|a, b| match order {
            PriorityOrder::Ascending => a.cmp(b),
            PriorityOrder::Descending => b.cmp(a),
        });
        for priority in expected {
            let first = waiting.iter().position(|(p, _)| *p == priority).unwrap();
            // Only one gets the permit that is given back.
            drop(permits.remove(0));
            let ready: Vec<_> = (waiting.iter_mut().enumerate())
                .filter_map(|(i, (_, acquire))| match poll_once(acquire.as_mut()) {
                    Poll::Ready(permit) => Some((i, permit.unwrap())),
                    Poll::Pending => None,
                })
                .collect();
            assert_eq!(ready.len(), 1);
            for (i, permit) in ready {
                assert_eq!(i, first, "{order:?} {priority}");
                permits.push(permit);
                drop(waiting.remove(i));
            }
        }
        assert_eq!(counts(&queries), (2, 0));
        drop(permits);
        assert_eq!(counts(&queries), (0, 0));
    }
    assert_eq!(PriorityOrder::default(), PriorityOrder::Descending);
}

#[test]
fn a_query_that_stops_waiting_leaves_the_queue() {
    let queries = QueryPool::new(options(1));
    let Poll::Ready(Ok(permit)) = poll_once(queries.acquire(0)) else {
        panic!("the pool is not in use");
    };
    let mut first = Box::pin(queries.acquire(2));
    let mut second = Box::pin(queries.acquire(1));
    let mut third = Box::pin(queries.acquire(0));
    for acquire in [&mut first, &mut second, &mut third] {
        assert!(poll_once(acquire.as_mut()).is_pending());
    }
    drop(first);
    assert_eq!(counts(&queries), (1, 2));
    drop(permit);
    assert_eq!(counts(&queries), (1, 1));
    // The second one has the permit now, but never takes it.
    assert!(poll_once(third.as_mut()).is_pending());
    drop(second);
    assert!(poll_once(third.as_mut()).is_ready());
    assert_eq!(counts(&queries), (0, 0));
}

#[test]
fn a_full_queue_gives_no_permits() {
    let queries = QueryPool::new(QueryOptions {
        max_waiting: Some(1),
        ..options(1)
    });
    let permit = poll_once(queries.acquire(0));
    assert!(matches!(permit, Poll::Ready(Ok(_))));
    let mut waits = Box::pin(queries.acquire(0));
    assert!(poll_once(waits.as_mut()).is_pending());
    let refused = |priority| match poll_once(queries.acquire(priority)) {
        Poll::Ready(result) => result.err(),
        Poll::Pending => None,
    };
    // Whatever the priority.
    assert_eq!(refused(100), Some(PoolError::Full));
    drop(waits);
    assert_eq!(refused(100), None);
    drop(permit);

    // Without room to wait, a query runs at once or not at all.
    let queries = QueryPool::new(QueryOptions {
        max_waiting: Some(0),
        ..options(1)
    });
    let permit = poll_once(queries.acquire(0));
    assert!(matches!(poll_once(queries.acquire(0)), Poll::Ready(Err(_))));
    drop(permit);
    assert!(matches!(poll_once(queries.acquire(0)), Poll::Ready(Ok(_))));
}

#[test]
fn a_permit_wakes_its_query() {
    let queries = QueryPool::new(options(1));
    runtime().block_on(async {
        let mut tasks = Vec::new();
        for i in 0..50 {
            let queries = queries.clone();
            tasks.push(tokio::spawn(async move {
                let permit = queries.acquire(i % 7).await.unwrap();
                tokio::task::yield_now().await;
                assert_eq!(queries.running(), 1);
                drop(permit);
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
    });
    assert_eq!(counts(&queries), (0, 0));
}

/// An input that tells when it is used, in the order of the queries.
struct Logged(i64, Arc<Mutex<Vec<i64>>>);

impl AsRef<[u8]> for Logged {
    fn as_ref(&self) -> &[u8] {
        self.1.lock().unwrap().push(self.0);
        b"input"
    }
}

#[test]
fn results_are_those_of_the_functions_for_whole_inputs() {
    let data = sample(700_000);
    runtime().block_on(async {
        let pool = Pool::new(options(2));
        for (encoding, compress, decoding, _) in FORMATS {
            let mut queries = Vec::new();
            for len in [0, 1, 100, 9000, 1 << 18, (2 << 18) + 1, data.len()] {
                for level in (0..=9).filter_map(Level::new) {
                    let input = data[..len].to_vec();
                    queries.push((len, level, pool.encode(encoding(level), input, 0)));
                }
            }
            for (len, level, query) in queries {
                let stream = query.await.unwrap();
                assert!(
                    stream == compress(&data[..len], level),
                    "{encoding:?} {len} {level:?}"
                );
                let output = pool.decode(decoding(InflateOptions::default()), stream, 0);
                assert!(output.await.as_deref() == Ok(&data[..len]));
            }
        }
    });
}

#[test]
fn errors_are_those_of_the_functions_for_whole_inputs() {
    let data = sample(600_000);
    runtime().block_on(async {
        let pool = Pool::new(options(1));
        for (_, compress, decoding, decompress) in FORMATS {
            let stream = compress(&data, Level::DEFAULT);
            let mut streams = vec![
                (stream.clone(), None),
                ([&stream[..], b"rest"].concat(), None),
                ([&stream[..], &stream].concat(), None),
                (Vec::new(), None),
            ];
            for len in [1, 2, 11, stream.len() / 2, stream.len() - 1] {
                streams.push((stream[..len].to_vec(), None));
            }
            for at in [0, 1, 40, stream.len() / 2, stream.len() - 1] {
                let mut stream = stream.clone();
                stream[at] ^= 0x55;
                streams.push((stream, None));
            }
            let len = data.len() as u64;
            for limit in [0, 1, 256 << 10, len - 1, len, len + 1] {
                streams.push((stream.clone(), Some(limit)));
            }
            for (stream, max_output) in streams {
                let options = InflateOptions {
                    max_output,
                    ..InflateOptions::default()
                };
                let expected = decompress(&stream, &options).map_err(PoolError::Decode);
                let result = pool.decode(decoding(options), stream, 0).await;
                assert!(result == expected, "{decoding:?} {max_output:?}");
            }
        }
    });
}

/// The order in which queries of these priorities run after one another.
fn run_in_order(order: PriorityOrder, priorities: &[i64]) -> Vec<i64> {
    let log = Arc::default();
    runtime().block_on(async {
        let pool = Pool::new(QueryOptions {
            order,
            ..options(1)
        });
        let permit = pool.queries().acquire(0).await.unwrap();
        let queries: Vec<_> = (priorities.iter().enumerate())
            .map(|(i, &priority)| {
                let input = Logged(priority, Arc::clone(&log));
                if i % 2 == 0 {
                    pool.encode(Encoding::Gzip(Level::DEFAULT), input, priority)
                } else {
                    let decoding = Decoding::Deflate(InflateOptions::default());
                    pool.decode(decoding, input, priority)
                }
            })
            .collect();
        assert_eq!(pool.queries().waiting(), priorities.len());
        assert!(log.lock().unwrap().is_empty());
        drop(permit);
        for query in queries {
            // The input of the decoding queries is no stream.
            let _ = query.await;
        }
    });
    Arc::into_inner(log).unwrap().into_inner().unwrap()
}

#[test]
fn the_largest_or_the_smallest_number_goes_first() {
    let priorities = [3, -1, i64::MIN, 0, i64::MAX, 7, -9];
    let mut sorted = priorities;
    sorted.sort_unstable();
    let order = run_in_order(PriorityOrder::Ascending, &priorities);
    assert_eq!(order, sorted);
    sorted.reverse();
    let order = run_in_order(PriorityOrder::Descending, &priorities);
    assert_eq!(order, sorted);
}

#[test]
fn equal_priorities_go_in_the_order_they_came() {
    for order in [PriorityOrder::Ascending, PriorityOrder::Descending] {
        runtime().block_on(async {
            let pool = Pool::new(QueryOptions {
                order,
                ..options(1)
            });
            let log = Arc::default();
            let permit = pool.queries().acquire(0).await.unwrap();
            let encode =
                |i| pool.encode(Encoding::Zlib(Level::NONE), Logged(i, Arc::clone(&log)), 5);
            let queries: Vec<_> = (0..20).map(encode).collect();
            drop(permit);
            for query in queries {
                query.await.unwrap();
            }
            assert!(log.lock().unwrap().iter().copied().eq(0..20));
        });
    }
}

#[test]
fn permits_and_queries_share_one_order() {
    runtime().block_on(async {
        let pool = Pool::new(options(1));
        let log = Arc::default();
        let permit = pool.queries().acquire(0).await.unwrap();
        let encode = |priority| {
            let input = Logged(priority, Arc::clone(&log));
            pool.encode(Encoding::Zlib(Level::NONE), input, priority)
        };
        let (low, high) = (encode(1), encode(3));
        let mut middle = pin!(pool.queries().acquire(2));
        assert!(poll_once(middle.as_mut()).is_pending());
        drop(permit);
        high.await.unwrap();
        let permit = middle.await.unwrap();
        assert_eq!(*log.lock().unwrap(), [3]);
        drop(permit);
        low.await.unwrap();
        assert_eq!(*log.lock().unwrap(), [3, 1]);
    });
}

/// An input that counts how many of its kind are in use at the same time. It
/// waits until that has been true for as many as its second field says, but
/// gives up after some seconds.
struct Counted(Arc<(AtomicUsize, AtomicUsize)>, usize);

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        let (now, most) = &*self.0;
        most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        for _ in 0..5000 {
            thread::sleep(Duration::from_millis(1));
            if most.load(Ordering::SeqCst) >= self.1 {
                break;
            }
        }
        b"input"
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[test]
fn no_more_queries_run_than_allowed() {
    for max in [1, 3] {
        let counts = Arc::<(AtomicUsize, AtomicUsize)>::default();
        runtime().block_on(async {
            let pool = Pool::new(options(max));
            let encode = |i: i64| {
                let input = Counted(Arc::clone(&counts), max.min(2));
                pool.encode(Encoding::Gzip(Level::DEFAULT), input, i % 3)
            };
            let queries: Vec<_> = (0..60_i64).map(encode).collect();
            assert!(pool.queries().running() <= max);
            for query in queries {
                query.await.unwrap();
            }
        });
        assert_eq!(counts.0.load(Ordering::SeqCst), 0);
        let most = counts.1.load(Ordering::SeqCst);
        assert!(most <= max, "{most} {max}");
        // Several do run at the same time, if they may.
        assert!(max == 1 || most > 1);
    }
}

#[test]
fn a_full_queue_refuses_queries() {
    runtime().block_on(async {
        let pool = Pool::new(QueryOptions {
            max_waiting: Some(2),
            ..options(1)
        });
        let encode = |priority| pool.encode(Encoding::Gzip(Level::DEFAULT), "input", priority);
        let permit = pool.queries().acquire(0).await.unwrap();
        let first = encode(0);
        let second = encode(0);
        // Whatever the priority.
        let mut refused = encode(100);
        assert_eq!(poll_once(&mut refused), Poll::Ready(Err(PoolError::Full)));
        assert_eq!(refused.await, Err(PoolError::Full));
        // A query that leaves makes room.
        drop(first);
        let third = encode(100);
        drop(permit);
        assert!(second.await.is_ok() && third.await.is_ok());
    });
}

#[test]
fn a_dropped_query_leaves_the_queue_with_its_input() {
    runtime().block_on(async {
        let pool = Pool::new(options(1));
        let _permit = pool.queries().acquire(0).await.unwrap();
        let input: Arc<[u8]> = Arc::from(&b"input"[..]);
        let query = pool.encode(Encoding::Gzip(Level::BEST), Arc::clone(&input), 0);
        assert_eq!(pool.queries().waiting(), 1);
        assert_eq!(Arc::strong_count(&input), 2);
        drop(query);
        assert_eq!(pool.queries().waiting(), 0);
        assert_eq!(Arc::strong_count(&input), 1);
    });
}

#[test]
fn a_query_that_ran_at_once_takes_no_other_out() {
    runtime().block_on(async {
        let pool = Pool::new(options(1));
        // The first query never waits, the second has the same priority.
        let first = pool.queries().acquire(0).await.unwrap();
        drop(first);
        let (enter, entered) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let gate = Gate(enter, Mutex::new(wait));
        let first = pool.encode(Encoding::Gzip(Level::DEFAULT), gate, 0);
        let second = pool.encode(Encoding::Gzip(Level::DEFAULT), "input", 0);
        // A query that is dropped before its thread begins does not run.
        entered.recv().unwrap();
        drop(first);
        assert_eq!(pool.queries().waiting(), 1);
        release.send(()).unwrap();
        assert!(second.await.is_ok());
    });
}

/// An input that says when it is used, and then waits to be released.
struct Gate(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>);

impl AsRef<[u8]> for Gate {
    fn as_ref(&self) -> &[u8] {
        self.0.send(()).unwrap();
        self.1.lock().unwrap().recv().unwrap();
        b"input"
    }
}

#[test]
fn a_query_needs_a_runtime() {
    let pool = Pool::new(options(1));
    let query = pool.encode(Encoding::Gzip(Level::DEFAULT), "input", 0);
    assert_eq!(poll_once(query), Poll::Ready(Err(PoolError::NoRuntime)));
    // A permit does not.
    assert!(poll_once(pool.queries().acquire(0)).is_ready());
}

#[test]
fn queries_end_with_their_runtime() {
    let pool = Pool::new(options(1));
    let runtime = runtime();
    let permit = runtime.block_on(pool.queries().acquire(0)).unwrap();
    // Enough to overflow the stack, if each one started the next.
    let queries: Vec<Query> = runtime.block_on(async {
        let encode = |i| pool.encode(Encoding::Gzip(Level::DEFAULT), "input", i);
        (0..100_000).map(encode).collect()
    });
    let mut acquire = Box::pin(pool.queries().acquire(-1));
    assert!(poll_once(acquire.as_mut()).is_pending());
    drop(runtime);
    assert_eq!(pool.queries().waiting(), queries.len() + 1);
    drop(permit);
    for query in queries {
        assert_eq!(poll_once(query), Poll::Ready(Err(PoolError::NotRun)));
    }
    assert!(poll_once(acquire.as_mut()).is_ready());

    // The pool is of use in another runtime.
    let query = async { pool.encode(Encoding::Gzip(Level::BEST), "input", 0).await };
    let stream = self::runtime().block_on(query).unwrap();
    assert_eq!(stream, gzip::compress(b"input", Level::BEST));
}

/// An input that notes the name of the thread that uses it, for `ms`
/// milliseconds.
struct Named {
    log: Arc<Mutex<Vec<String>>>,
    ms: u64,
}

impl AsRef<[u8]> for Named {
    fn as_ref(&self) -> &[u8] {
        let name = thread::current().name().unwrap_or_default().to_owned();
        self.log.lock().unwrap().push(name);
        thread::sleep(Duration::from_millis(self.ms));
        b"input"
    }
}

#[test]
fn a_query_runs_in_the_runtime_that_made_it() {
    let named = |name: &str| Builder::new_current_thread().thread_name(name).build();
    let (first, second, third) = (
        named("first").unwrap(),
        named("second").unwrap(),
        named("third").unwrap(),
    );
    let pool = Pool::new(options(1));
    let log = Arc::default();
    let encode = |runtime: &Runtime| {
        let _context = runtime.enter();
        let input = Named {
            log: Arc::clone(&log),
            ms: 0,
        };
        pool.encode(Encoding::Gzip(Level::DEFAULT), input, 0)
    };
    let permit = first.block_on(pool.queries().acquire(0)).unwrap();
    let queries = [&first, &second, &third, &first].map(encode);
    // A runtime that is gone runs nothing, and others do not do it instead.
    drop(third);
    drop(permit);
    let results = queries.map(|query| first.block_on(query).map(|_| ()));
    assert_eq!(results, [Ok(()), Ok(()), Err(PoolError::NotRun), Ok(())]);
    assert_eq!(*log.lock().unwrap(), ["first", "second", "first"]);
}

#[test]
fn a_long_queue_leaves_the_thread_to_other_work() {
    let runtime = Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let log = Arc::<Mutex<Vec<String>>>::default();
    runtime.block_on(async {
        let pool = Pool::new(options(1));
        let permit = pool.queries().acquire(0).await.unwrap();
        let encode = |_| {
            let input = Named {
                log: Arc::clone(&log),
                ms: 15,
            };
            pool.encode(Encoding::Gzip(Level::DEFAULT), input, 0)
        };
        let queries: Vec<_> = (0..3).map(encode).collect();
        let (release, wait) = mpsc::channel();
        let gate = tokio::task::spawn_blocking(move || wait.recv());
        // The only thread waits: the first query comes after it, and then
        // the other work, before the first query can end.
        drop(permit);
        let other = Arc::clone(&log);
        let other = tokio::task::spawn_blocking(move || {
            other.lock().unwrap().push("other".to_owned());
        });
        release.send(()).unwrap();
        gate.await.unwrap().unwrap();
        other.await.unwrap();
        for query in queries {
            query.await.unwrap();
        }
    });
    let log = log.lock().unwrap();
    assert_eq!(
        log.iter().position(|name| name == "other"),
        Some(1),
        "{log:?}"
    );
}

struct Panics(AtomicBool);

impl AsRef<[u8]> for Panics {
    fn as_ref(&self) -> &[u8] {
        assert!(!self.0.load(Ordering::SeqCst), "no input");
        b"input"
    }
}

#[test]
fn a_panic_of_the_input_reaches_the_caller_only() {
    let runtime = runtime();
    let pool = Pool::new(options(1));
    let input = Panics(AtomicBool::new(true));
    let query = async { pool.encode(Encoding::Gzip(Level::BEST), input, 0).await };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(query)));
    let panic = result.unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"no input"));

    let input = Panics(AtomicBool::new(false));
    let query = async { pool.encode(Encoding::Gzip(Level::BEST), input, 0).await };
    assert!(runtime.block_on(query).is_ok());
}

#[test]
fn queries_come_and_go_on_many_tasks() {
    let data = Arc::<[u8]>::from(sample(20_000));
    let pool = Pool::with_pools(QueryPool::new(options(3)), ContextPool::new(2));
    let expected = Arc::new(gzip::compress(&data, Level::DEFAULT));
    // A runtime for each thread, one pool for all of them.
    thread::scope(|scope| {
        for thread in 0..4 {
            let (pool, data, expected) = (pool.clone(), Arc::clone(&data), Arc::clone(&expected));
            scope.spawn(move || {
                runtime().block_on(async {
                    let mut tasks = Vec::new();
                    for i in 0..100_i64 {
                        let (pool, data) = (pool.clone(), Arc::clone(&data));
                        let expected = Arc::clone(&expected);
                        tasks.push(tokio::spawn(async move {
                            let mut query = pool.encode(
                                Encoding::Gzip(Level::DEFAULT),
                                Arc::clone(&data),
                                i % 5,
                            );
                            if (i + thread) % 3 == 0 {
                                let _ = poll_once(&mut query);
                                tokio::task::yield_now().await;
                                return;
                            }
                            let stream = query.await.unwrap();
                            assert!(stream == *expected);
                            let permit = pool.queries().acquire(i % 7).await.unwrap();
                            tokio::task::yield_now().await;
                            drop(permit);
                            let decoding = Decoding::Gzip(InflateOptions::default());
                            let output = pool.decode(decoding, stream, -i).await.unwrap();
                            assert!(output == *data);
                        }));
                    }
                    for task in tasks {
                        task.await.unwrap();
                    }
                });
            });
        }
    });
    // Dropping the runtimes has waited for their threads.
    assert_eq!(counts(pool.queries()), (0, 0));
}

#[test]
fn everything_can_move_between_threads() {
    fn check<T: Send + Sync + Unpin + 'static>() {}
    fn send<T: Send>(value: T) -> T {
        value
    }
    check::<Pool>();
    check::<Query>();
    check::<titanium_press::pool::QueryPermit>();
    check::<titanium_press::pool::ContextEncoder>();
    check::<titanium_press::pool::ContextDecoder>();
    check::<PoolError>();
    let queries = QueryPool::default();
    drop(send(queries.acquire(0)));
}

#[test]
fn errors_say_what_happened() {
    use std::error::Error;
    let error = PoolError::from(DecodeError::Truncated);
    assert_eq!(error.to_string(), DecodeError::Truncated.to_string());
    for error in [PoolError::Full, PoolError::NoRuntime, PoolError::NotRun] {
        assert!(!error.to_string().is_empty() && error.source().is_none());
    }
}

#[test]
fn contexts_work_in_the_io_adapters() {
    use titanium_press::io::{DecodeReader, EncodeWriter};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let data = sample(100_000);
    let contexts = ContextPool::default();
    runtime().block_on(async {
        for (encoding, compress, decoding, _) in FORMATS {
            let encoder = contexts.encoder(encoding(Level::DEFAULT));
            let mut writer = EncodeWriter::new(Vec::new(), encoder);
            writer.write_all(&data).await.unwrap();
            writer.shutdown().await.unwrap();
            let stream = writer.get_ref();
            assert!(*stream == compress(&data, Level::DEFAULT));

            let decoder = contexts.decoder(decoding(InflateOptions::default()));
            let mut reader = DecodeReader::new(&stream[..], decoder);
            let mut output = Vec::new();
            reader.read_to_end(&mut output).await.unwrap();
            assert!(output == data);
        }
    });
}
