//! Pools for asynchronous code that decide which encoding and decoding
//! operations go first (feature `tokio`).
//!
//! An operation, here a *query*, has a priority, a number. When there are
//! more queries than may run at the same time, the one with the largest
//! number goes first, or the one with the smallest
//! ([`PriorityOrder`]).
//!
//! | Level | Type | What it does |
//! |---|---|---|
//! | high | [`Pool`] | encodes and decodes whole inputs in the background: give it the input, await the output |
//! | low | [`QueryPool`] | tells any work when it is its turn, for instance each piece of a long stream |
//! | low | [`ContextPool`] | lends streaming encoders and decoders whose memory is used again |
//!
//! [`Pool`] is made of the other two. They can also be shared: work with a
//! permit from [`Pool::queries`] and the queries of the [`Pool`] are in one
//! order.
//!
//! ```
//! use titanium_press::deflate::{InflateOptions, Level};
//! use titanium_press::pool::{Decoding, Encoding, Pool, PriorityOrder, QueryOptions};
//!
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
//! let pool = Pool::new(QueryOptions {
//!     order: PriorityOrder::Descending, // the default
//!     ..QueryOptions::default()
//! });
//!
//! // A backup can wait for the answer to a request.
//! let backup = pool.encode(Encoding::Gzip(Level::BEST), vec![0; 100_000], 1);
//! let answer = pool.encode(Encoding::Zlib(Level::FASTEST), "hello, world", 10);
//! let answer = answer.await?;
//! let backup = backup.await?;
//!
//! // Limit the output of streams that are not trusted.
//! let options = InflateOptions {
//!     max_output: Some(1 << 20), // bytes
//!     ..InflateOptions::default()
//! };
//! assert_eq!(pool.decode(Decoding::Zlib(options), answer, 10).await?, b"hello, world");
//! assert_eq!(pool.decode(Decoding::Gzip(options), backup, 1).await?, [0; 100_000]);
//! # Ok::<(), titanium_press::pool::PoolError>(())
//! # }).unwrap();
//! ```
//!
//! This module is apart from the adapters of [`io`](crate::io), which decode
//! and encode inside the calls of a reader or writer and know nothing of
//! each other. The two can be combined: the encoders and decoders of a
//! [`ContextPool`] work in these adapters.

mod contexts;
mod jobs;
mod queries;

use core::fmt;
use core::num::NonZeroUsize;
use std::thread;

pub use contexts::{ContextDecoder, ContextEncoder, ContextPool};
pub use jobs::{Pool, Query};
pub use queries::{PriorityOrder, QueryOptions, QueryPermit, QueryPool};

use crate::deflate::{DecodeError, InflateOptions, Level};

/// The format and the level to encode with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Encoding {
    /// Raw DEFLATE, as [`deflate::deflate`](crate::deflate::deflate).
    Deflate(Level),
    /// zlib, as [`zlib::compress`](crate::zlib::compress).
    Zlib(Level),
    /// gzip, as [`gzip::compress`](crate::gzip::compress).
    Gzip(Level),
}

impl Encoding {
    const fn level(self) -> Level {
        match self {
            Self::Deflate(level) | Self::Zlib(level) | Self::Gzip(level) => level,
        }
    }
}

/// The format to decode, with the options of its decoder.
///
/// The options do not limit the size of the output by default: set
/// [`InflateOptions::max_output`] for input that is not trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Decoding {
    /// Raw DEFLATE, as [`deflate::inflate`](crate::deflate::inflate).
    Deflate(InflateOptions),
    /// zlib, as [`zlib::decompress`](crate::zlib::decompress).
    Zlib(InflateOptions),
    /// gzip, as [`gzip::decompress`](crate::gzip::decompress): all members.
    Gzip(InflateOptions),
}

impl Decoding {
    const fn options(self) -> InflateOptions {
        match self {
            Self::Deflate(options) | Self::Zlib(options) | Self::Gzip(options) => options,
        }
    }
}

/// Why a query has no result.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PoolError {
    /// Invalid dictionary or window configuration.
    Dictionary(crate::dictionary::DictionaryError),
    /// The input cannot be decoded.
    Decode(DecodeError),
    /// As many queries as [`QueryOptions::max_waiting`] were waiting.
    Full,
    /// The query was not made in the context of a tokio runtime.
    NoRuntime,
    /// The tokio runtime did not run the query: it has shut down, or the
    /// system gave it no thread.
    NotRun,
}

impl fmt::Display for PoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dictionary(error) => error.fmt(f),
            Self::Decode(error) => error.fmt(f),
            Self::Full => f.write_str("too many queries are waiting"),
            Self::NoRuntime => f.write_str("no tokio runtime runs the caller of the pool"),
            Self::NotRun => f.write_str("the tokio runtime did not run the query"),
        }
    }
}

impl core::error::Error for PoolError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            // Its message is the one above.
            Self::Dictionary(error) => Some(error),
            Self::Decode(error) => error.source(),
            Self::Full | Self::NoRuntime | Self::NotRun => None,
        }
    }
}

impl From<DecodeError> for PoolError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

/// The number of processors, or 1 if the system does not tell.
fn processors() -> NonZeroUsize {
    thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
}
