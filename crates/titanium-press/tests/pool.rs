//! The pools of the `tokio` feature: order, limits and what happens when
//! queries go away.
#![cfg(feature = "tokio")]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use titanium_press::deflate::{self, InflateOptions, Level};
use titanium_press::pool::{
    ContextPool, Decoding, Encoding, PoolError, PriorityOrder, QueryOptions, QueryPool,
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

/// A format with its function for a whole input.
type Functions = (
    fn(Level) -> Encoding,
    Compress,
    fn(InflateOptions) -> Decoding,
);

const FORMATS: [Functions; 3] = [
    (Encoding::Deflate, deflate::deflate, Decoding::Deflate),
    (Encoding::Zlib, zlib::compress, Decoding::Zlib),
    (Encoding::Gzip, gzip::compress, Decoding::Gzip),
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

#[test]
fn contexts_work_in_the_io_adapters() {
    use titanium_press::io::{DecodeReader, EncodeWriter};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let data = sample(100_000);
    let contexts = ContextPool::default();
    runtime().block_on(async {
        for (encoding, compress, decoding) in FORMATS {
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
