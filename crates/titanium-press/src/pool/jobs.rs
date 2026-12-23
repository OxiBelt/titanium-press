//! Whole inputs, encoded and decoded on the threads of tokio.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, ready};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::thread;

use ::tokio::runtime::Handle;
use ::tokio::sync::oneshot;

use super::queries::{Entry, Place};
use super::{ContextPool, Decoding, Encoding, PoolError, QueryOptions, QueryPool};
use crate::deflate::{DecodeError, Status};

/// The most input, and the most output of a decoder, between two looks at
/// whether the query has been dropped.
const STEP: usize = 256 << 10;
/// The least room that the output of a decoder gets.
const MIN_ROOM: usize = 1 << 10;

/// Encodes and decodes whole inputs in the background, those that matter
/// most first.
///
/// [`encode`](Pool::encode) and [`decode`](Pool::decode) put a query into a
/// [`QueryPool`] and return a [`Query`] to await. When its turn comes, it
/// runs on a thread for blocking work of the tokio runtime, with a context
/// of a [`ContextPool`]. Encoding and decoding queries share one order. The
/// results are those of the functions of the crate that take a whole input,
/// such as [`gzip::compress`](crate::gzip::compress) and
/// [`gzip::decompress`](crate::gzip::decompress).
///
/// Each query runs in the runtime that made it. The pool counts it as
/// running from its turn on, also while the runtime has no free thread for
/// it: leave the runtime at least as many threads for blocking work
/// (`max_blocking_threads`, by default 512) as the pool runs queries, besides
/// those that other work keeps busy.
///
/// Cloning gives another handle to the same pool.
#[derive(Clone, Debug, Default)]
pub struct Pool {
    queries: QueryPool,
    contexts: ContextPool,
}

impl Pool {
    /// A pool with `options`, which keeps as many contexts of each kind as
    /// it runs queries at the same time.
    #[must_use]
    pub fn new(options: QueryOptions) -> Self {
        Self::with_pools(
            QueryPool::new(options),
            ContextPool::new(options.max_running.get()),
        )
    }

    /// A pool on top of `queries` and `contexts`, which other work can use
    /// as well.
    #[must_use]
    pub const fn with_pools(queries: QueryPool, contexts: ContextPool) -> Self {
        Self { queries, contexts }
    }

    /// The queries of this pool. Work that has a permit from there counts
    /// among them.
    #[must_use]
    pub const fn queries(&self) -> &QueryPool {
        &self.queries
    }

    /// The contexts of this pool.
    #[must_use]
    pub const fn contexts(&self) -> &ContextPool {
        &self.contexts
    }

    /// Encodes `input` when it is the turn of `priority`.
    ///
    /// The query is in the pool when this returns, whether it is awaited or
    /// not. The input can be anything that owns bytes, such as a `Vec<u8>`,
    /// an `Arc<[u8]>` or a `&'static [u8]`.
    pub fn encode<T>(&self, encoding: Encoding, input: T, priority: i64) -> Query
    where
        T: AsRef<[u8]> + Send + 'static,
    {
        self.submit(input, priority, move |contexts, input, dropped| {
            encode(contexts, encoding, input, dropped).map(Ok)
        })
    }

    /// Decodes `input`, a whole stream, when it is the turn of `priority`.
    ///
    /// See [`encode`](Pool::encode). For input that is not trusted, set
    /// [`max_output`](crate::deflate::InflateOptions::max_output): the whole
    /// output is kept in memory.
    pub fn decode<T>(&self, decoding: Decoding, input: T, priority: i64) -> Query
    where
        T: AsRef<[u8]> + Send + 'static,
    {
        self.submit(input, priority, move |contexts, input, dropped| {
            decode(contexts, decoding, input, dropped)
        })
    }

    fn submit<T, F>(&self, input: T, priority: i64, run: F) -> Query
    where
        T: AsRef<[u8]> + Send + 'static,
        F: FnOnce(&ContextPool, &[u8], &dyn Fn() -> bool) -> Option<Done> + Send + 'static,
    {
        let Ok(runtime) = Handle::try_current() else {
            return Query::failed(PoolError::NoRuntime);
        };
        let (reply, result) = oneshot::channel::<thread::Result<Done>>();
        let contexts = self.contexts.clone();
        let job = Box::new(move || {
            if reply.is_closed() {
                return;
            }
            let done = catch_unwind(AssertUnwindSafe(|| {
                let done = run(&contexts, input.as_ref(), &|| reply.is_closed());
                drop(input);
                done
            }));
            // Nobody waits for the result of a query that was dropped.
            if let Some(done) = done.transpose() {
                let _ = reply.send(done);
            }
        });
        match self.queries.enter(priority, Entry::Run(runtime, job)) {
            Ok(place) => Query {
                state: State::Entered {
                    result,
                    _place: place,
                },
            },
            Err(error) => Query::failed(error),
        }
    }
}

type Done = Result<Vec<u8>, DecodeError>;

/// A query of a [`Pool`]: a future of the encoded or decoded bytes.
///
/// Dropping it cancels the query: one that waits leaves the pool at once,
/// and one that runs stops after at most 256 KiB more of input or output.
///
/// # Errors
///
/// [`PoolError::Decode`] if the input cannot be decoded; the other errors
/// say that the query did not run.
///
/// # Panics
///
/// If the query panics, which only the methods of its input should ever do,
/// awaiting it panics as well. Like many futures, it may also panic if it is
/// polled again after it has given its result.
#[must_use = "dropping a query cancels it"]
pub struct Query {
    state: State,
}

enum State {
    Entered {
        result: oneshot::Receiver<thread::Result<Done>>,
        /// Takes the query out of the queue when it is dropped.
        _place: Place,
    },
    Failed(PoolError),
}

impl Query {
    const fn failed(error: PoolError) -> Self {
        Self {
            state: State::Failed(error),
        }
    }
}

impl fmt::Debug for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query").finish_non_exhaustive()
    }
}

impl Future for Query {
    type Output = Result<Vec<u8>, PoolError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let result = match &mut self.get_mut().state {
            State::Entered { result, .. } => ready!(Pin::new(result).poll(cx)),
            State::Failed(error) => return Poll::Ready(Err(error.clone())),
        };
        Poll::Ready(match result {
            Ok(Ok(done)) => done.map_err(PoolError::Decode),
            Ok(Err(panic)) => resume_unwind(panic),
            Err(_) => Err(PoolError::NotRun),
        })
    }
}

/// Encodes `input`, or gives up if `dropped`.
fn encode(
    contexts: &ContextPool,
    encoding: Encoding,
    input: &[u8],
    dropped: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len() / 2 + 64);
    let mut encoder = contexts.encoder(encoding);
    for piece in input.chunks(STEP) {
        if dropped() {
            return None;
        }
        encoder.write(piece, &mut output);
    }
    encoder.finish(&mut output);
    Some(output)
}

/// Decodes `input`, or gives up if `dropped`.
fn decode(
    contexts: &ContextPool,
    decoding: Decoding,
    input: &[u8],
    dropped: &dyn Fn() -> bool,
) -> Option<Done> {
    let mut decoder = contexts.decoder(decoding);
    let mut output = Vec::new();
    let (mut ip, mut op) = (0, 0);
    loop {
        if dropped() {
            return None;
        }
        if op == output.len() {
            // Zeroed in steps that are still in the cache when the decoder
            // writes to them. Few streams are longer than the first one.
            let room = if op == 0 {
                input.len().saturating_mul(4)
            } else {
                op
            };
            output.resize(op + room.clamp(MIN_ROOM, STEP), 0);
        }
        let piece = &input[ip..input.len().min(ip + STEP)];
        let progress = match decoder.decompress(piece, &mut output[op..]) {
            Ok(progress) => progress,
            Err(error) => return Some(Err(error)),
        };
        ip += progress.consumed;
        op += progress.produced;
        let ended = ip == input.len();
        match progress.status {
            Status::NeedsOutput => {}
            Status::NeedsInput if ended => return Some(Err(DecodeError::Truncated)),
            Status::NeedsInput => {}
            // Another gzip member may follow.
            Status::Done if ended => break,
            Status::Done if decoder.accepts_input() => {}
            Status::Done => return Some(Err(DecodeError::TrailingData)),
        }
    }
    output.truncate(op);
    Some(Ok(output))
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use super::*;
    use crate::deflate::{InflateOptions, Level, deflate};

    #[test]
    fn a_dropped_query_stops() {
        let contexts = ContextPool::new(1);
        let input = vec![0; 20 * STEP];
        let stream = deflate(&input, Level::DEFAULT);
        let encoding = Encoding::Deflate(Level::DEFAULT);
        let decoding = Decoding::Deflate(InflateOptions::default());
        for looks in 0..20 {
            let seen = Cell::new(0);
            let dropped = || seen.replace(seen.get() + 1) == looks;
            assert!(encode(&contexts, encoding, &input, &dropped).is_none());
            assert_eq!(seen.replace(0), looks + 1);
            assert!(decode(&contexts, decoding, &stream, &dropped).is_none());
            assert_eq!(seen.get(), looks + 1);
        }
        assert!(encode(&contexts, encoding, &input, &|| false) == Some(stream));
    }

    #[test]
    fn a_decoder_without_output_looks_as_well() {
        // Empty stored blocks.
        let stream = [0, 0, 0, 0xff, 0xff].repeat(STEP);
        let decoding = Decoding::Deflate(InflateOptions::default());
        let seen = Cell::new(0);
        let dropped = || seen.replace(seen.get() + 1) == 3;
        let contexts = ContextPool::new(1);
        assert!(decode(&contexts, decoding, &stream, &dropped).is_none());
    }
}
