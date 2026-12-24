//! Zstandard (RFC 8878).
//!
//! [`decompress`] decodes a whole input and [`Decoder`] a stream in pieces
//! of any size. Both read any number of frames, one after the other, and
//! [`DecodeOptions`] limits what they accept. Frames that were compressed
//! with a [`Dictionary`] need it again.
//!
//! [`compress`] encodes a whole input into one frame, and [`Encoder`] input
//! that comes in pieces, at a [`Level`] from 1 to 12.
//!
//! With the `std` feature, `compress_parallel` and `decompress_parallel` do
//! the same as [`compress`] and [`decompress`] on several threads.

mod codes;
mod decode;
mod dictionary;
mod encode;
mod error;
mod frame;
mod prefetch;

#[cfg(feature = "std")]
pub use decode::decompress_parallel;
pub use decode::{DecodeOptions, Decoder, decompress, decompress_with_dictionary};
pub use dictionary::Dictionary;
#[cfg(feature = "std")]
pub use encode::compress_parallel;
pub use encode::{Encoder, EncoderBuilder, Level, compress};
pub use error::FormatError;
