//! Pools for asynchronous code (feature `tokio`).
//!
//! A [`ContextPool`] lends streaming encoders and decoders whose memory is
//! used again. They work on their own and in the adapters of
//! [`io`](crate::io).

mod contexts;

use core::num::NonZeroUsize;
use std::thread;

pub use contexts::{ContextDecoder, ContextEncoder, ContextPool};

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

/// The number of processors, or 1 if the system does not tell.
fn processors() -> NonZeroUsize {
    thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
}
