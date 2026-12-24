//! Brotli (RFC 7932).
//!
//! [`Decoder`] is streaming and without I/O. It takes input and output slices
//! of any size, and the result does not depend on how the data is split.
//! [`decompress`] takes a whole stream at once, which is faster, because a
//! buffer that holds everything is its own history.
//!
//! ```
//! use titanium_press::brotli::{DecodeOptions, Decoder, decompress};
//! use titanium_press::deflate::Status;
//!
//! let stream = [0x0b, 0x02, 0x80, b'h', b'e', b'l', b'l', b'o', 0x03];
//! let data = decompress(&stream, &DecodeOptions::default()).unwrap();
//! assert_eq!(data, b"hello");
//!
//! let mut decoder = Decoder::new();
//! let mut out = [0u8; 64];
//! let progress = decoder.decompress(&stream, &mut out).unwrap();
//! assert_eq!(progress.status, Status::Done);
//! assert_eq!(&out[..progress.produced], b"hello");
//! ```
//!
//! # Memory and untrusted input
//!
//! A stream chooses the size of its window, from 1 KiB to 16 MiB. The
//! streaming decoder holds it, but never more than twice the output so far:
//! it grows in powers of two. The decoding tables take what the prefix codes
//! of the stream need: usually some 100 KiB, at most a few MiB.
//!
//! Malformed input is an error, never a panic. A few bytes of Brotli can
//! stand for megabytes of output; [`DecodeOptions::max_output`] bounds the
//! decoded size. A stream does not say that it is Brotli and has no checksum:
//! other data may decode to something, and damage may go unnoticed.
//!
//! Streams with a window of more than 24 bits, an extension of the format,
//! are not supported ([`FormatError::InvalidWindowBits`]).

// Not everything here is used yet: the rest of the format follows.
#![allow(dead_code)]

mod codes;
mod context;
mod decode;
mod dictionary;
mod encode;
mod error;

pub use decode::{DecodeOptions, Decoder, decompress};
pub use error::FormatError;

/// The distances of the static dictionary start behind this many bytes of
/// the window: a window of `bits` bits holds `(1 << bits) - 16` bytes.
const WINDOW_GAP: usize = 16;

/// The bytes that a distance may reach back with a window of `bits` bits.
const fn window_size(bits: u32) -> usize {
    (1 << bits) - WINDOW_GAP
}
