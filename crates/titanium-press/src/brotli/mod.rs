//! Brotli (RFC 7932).
//!
//! [`Encoder`] and [`Decoder`] are streaming and without I/O. The encoder
//! takes input in pieces of any size and appends to a vector; the decoder
//! takes input and output slices of any size. Neither result depends on how
//! the data is split. [`compress`] and [`decompress`] take a whole input at
//! once, which is faster, because a buffer that holds everything is its own
//! history.
//!
//! ```
//! use titanium_press::brotli::{
//!     DecodeOptions, Decoder, Level, compress, decompress,
//! };
//! use titanium_press::deflate::Status;
//!
//! let stream = compress(b"hello hello hello", Level::DEFAULT);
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
//! # Threads
//!
//! With the feature `std`, `compress_parallel` and `decompress_parallel` use
//! several threads for one call. The results are those of [`compress`] and
//! [`decompress`]. The encoder works on segments of 1 MiB at the same time.
//! The decoder can only start where the encoder made a new
//! [stripe](Encoder#stripes), so it is faster than one thread only for
//! streams of this encoder that have several of them.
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

mod codes;
mod context;
pub(crate) mod decode;
mod dictionary;
pub(crate) mod encode;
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
