//! Pools for asynchronous code (feature `tokio`).
//!
//! | Type | What it does |
//! |---|---|
//! | [`QueryPool`] | tells any work when it is its turn, by a priority number |
//! | [`ContextPool`] | lends streaming encoders and decoders whose memory is used again |
//!
//! The encoders and decoders work on their own and in the adapters of
//! [`io`](crate::io).

mod contexts;
mod queries;

use core::fmt;
use core::num::NonZeroUsize;
use std::thread;

pub use contexts::{ContextDecoder, ContextEncoder, ContextPool};
pub use queries::{PriorityOrder, QueryOptions, QueryPermit, QueryPool};

use crate::deflate::{InflateOptions, Level};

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
    /// As many queries as [`QueryOptions::max_waiting`] were waiting.
    Full,
    /// The query left the pool before its turn.
    NotRun,
}

impl fmt::Display for PoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("too many queries are waiting"),
            Self::NotRun => f.write_str("the query left the pool before its turn"),
        }
    }
}

impl core::error::Error for PoolError {}

/// The number of processors, or 1 if the system does not tell.
fn processors() -> NonZeroUsize {
    thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
}
