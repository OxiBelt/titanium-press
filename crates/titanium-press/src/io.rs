//! I/O adapters: [`DecodeReader`] reads decoded data from a compressed
//! source, [`EncodeWriter`] compresses what is written to it. Both work
//! with every format of [`crate::stream`].
//!
//! They implement the `std::io` traits and, with the `tokio` feature,
//! [those of tokio](#tokio). This module needs the `std` feature, which is
//! on by default.
//!
//! ```
//! use std::io::{Read, Write};
//!
//! use titanium_press::deflate::Level;
//! use titanium_press::gzip;
//! use titanium_press::io::{DecodeReader, EncodeWriter};
//!
//! # fn main() -> std::io::Result<()> {
//! let mut writer = EncodeWriter::new(Vec::new(), gzip::Encoder::new(Level::DEFAULT));
//! writer.write_all(b"hello, world")?;
//! let stream = writer.finish()?;
//!
//! let mut reader = DecodeReader::new(&stream[..], gzip::Decoder::new());
//! let mut data = String::new();
//! reader.read_to_string(&mut data)?;
//! assert_eq!(data, "hello, world");
//! # Ok(())
//! # }
//! ```
//!
//! # Errors
//!
//! A stream that cannot be decoded is an [`io::Error`] of the kind
//! [`InvalidData`](io::ErrorKind::InvalidData), or
//! [`UnexpectedEof`](io::ErrorKind::UnexpectedEof) if it is truncated,
//! that holds the [`DecodeError`]:
//!
//! ```
//! use std::io::Read;
//!
//! use titanium_press::deflate::{DecodeError, InflateOptions, Level};
//! use titanium_press::gzip;
//! use titanium_press::io::DecodeReader;
//!
//! let stream = gzip::compress(&[0; 1_000_000], Level::DEFAULT);
//! let options = InflateOptions {
//!     max_output: Some(64 * 1024), // bytes
//!     ..InflateOptions::default()
//! };
//! let mut reader = DecodeReader::new(&stream[..], gzip::Decoder::with_options(options));
//! let error = reader.read_to_end(&mut Vec::new()).unwrap_err();
//! let cause = error.get_ref().and_then(|e| e.downcast_ref::<DecodeError>());
//! assert_eq!(cause, Some(&DecodeError::OutputLimit));
//! ```
//!
//! Errors of the underlying reader or writer are returned as they are and
//! lose nothing: after [`WouldBlock`](io::ErrorKind::WouldBlock) or
//! [`Interrupted`](io::ErrorKind::Interrupted), the same call can be made
//! again.
//!
//! # tokio
//!
//! With the `tokio` feature, which is off by default, the same types also
//! work in asynchronous code: [`DecodeReader`] implements tokio's
//! `AsyncRead` over an `AsyncBufRead` source, and [`EncodeWriter`] its
//! `AsyncWrite` over an `AsyncWrite` sink, both of which have to be
//! `Unpin`. `shutdown` ends the stream and shuts the sink down;
//! [`finish`](EncodeWriter::finish) is for `std::io` sinks only.
//!
#![cfg_attr(feature = "tokio", doc = "```")]
#![cfg_attr(not(feature = "tokio"), doc = "```ignore")]
//! use titanium_press::deflate::Level;
//! use titanium_press::gzip;
//! use titanium_press::io::{DecodeReader, EncodeWriter};
//! use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
//!
//! # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
//! // A pipe in memory, in place of a socket.
//! let (client, server) = tokio::io::duplex(1024);
//!
//! let mut writer = EncodeWriter::new(client, gzip::Encoder::new(Level::DEFAULT));
//! writer.write_all(b"hello, world").await?;
//! writer.shutdown().await?;
//!
//! let mut reader = DecodeReader::new(BufReader::new(server), gzip::Decoder::new());
//! let mut data = String::new();
//! reader.read_to_string(&mut data).await?;
//! assert_eq!(data, "hello, world");
//! # Ok::<(), std::io::Error>(())
//! # })?;
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! Decoding and encoding run inside the calls and do not yield within one.
//! A write takes at most 32 KiB, and a read fills at most one buffer.
//! `read`, `write`, `flush` and `shutdown` are cancel safe: dropping one of
//! them while it is pending loses nothing. `tokio::io::copy` flushes its
//! writer whenever its reader has nothing ready, which costs compression
//! when the data arrives in small pieces.

mod read;
#[cfg(feature = "tokio")]
mod tokio;
mod write;

use std::io;

pub use read::DecodeReader;
pub use write::EncodeWriter;

use crate::deflate::DecodeError;

impl From<DecodeError> for io::Error {
    /// An error of the kind [`io::ErrorKind::UnexpectedEof`] for
    /// [`DecodeError::Truncated`], otherwise [`io::ErrorKind::InvalidData`],
    /// that holds `error`.
    fn from(error: DecodeError) -> Self {
        let kind = match error {
            DecodeError::Truncated => io::ErrorKind::UnexpectedEof,
            _ => io::ErrorKind::InvalidData,
        };
        Self::new(kind, error)
    }
}
