//! Brotli (RFC 7932).
//!
//! [`Decoder`] is a streaming decoder without I/O: it takes input and
//! output slices of any size and gives the same result however they are
//! split. [`decompress`] decodes a whole stream at once into a growing
//! buffer, which is faster because the buffer is its own history.
//!
//! ```
//! use titanium_press::brotli::{DecodeOptions, Decoder, decompress};
//! use titanium_press::deflate::Status;
//!
//! // "hello hello hello", compressed.
//! let stream = [
//!     0x1b, 0x10, 0x00, 0x00, 0x24, 0x40, 0x6a, 0x10, 0x64, 0xea, 0xf0,
//!     0x9c, 0x1e,
//! ];
//! let data = decompress(&stream, &DecodeOptions::default()).unwrap();
//! assert_eq!(data, b"hello hello hello");
//!
//! let mut decoder = Decoder::new();
//! let mut out = [0u8; 64];
//! let progress = decoder.decompress(&stream, &mut out).unwrap();
//! assert_eq!(progress.status, Status::Done);
//! assert_eq!(&out[..progress.produced], b"hello hello hello");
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

// Until every part is in place.
#![allow(dead_code)]

mod codes;
mod context;
mod decode;
mod dictionary;
mod encode;
mod error;
mod marker;

#[cfg(feature = "std")]
pub use decode::decompress_parallel;
pub use decode::{DecodeOptions, Decoder, decompress};
#[cfg(feature = "std")]
pub use encode::compress_parallel;
pub use encode::{Encoder, Level, compress};
pub use error::FormatError;

/// The distances of the static dictionary start behind this many bytes of
/// the window: a window of `bits` bits holds `(1 << bits) - 16` bytes.
const WINDOW_GAP: usize = 16;

/// The bytes that a distance may reach back with a window of `bits` bits.
const fn window_size(bits: u32) -> usize {
    (1 << bits) - WINDOW_GAP
}
