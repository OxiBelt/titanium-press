//! Zstandard (RFC 8878).
//!
//! [`decompress`] decodes a whole input and [`Decoder`] a stream in pieces
//! of any size. Both read any number of frames, one after the other, and
//! [`DecodeOptions`] limits what they accept. Frames that were compressed
//! with a [`Dictionary`] need it again.
//!
//! [`compress`] encodes a whole input into one frame, and [`Encoder`] input
//! that comes in pieces, at a [`Level`] from 1 to 22 or below 0. With a
//! [`frame_size`](EncodeOptions::frame_size), [`compress_with`] and the
//! encoder start a new frame after so much input, for decoders that can use
//! several threads then.
//!
//! With the `std` feature, `compress_parallel`, `compress_parallel_with` and
//! `decompress_parallel` do the same as [`compress`], [`compress_with`] and
//! [`decompress`] on several threads.

mod codes;
pub(crate) mod decode;
mod dictionary;
mod encode;
pub(crate) use encode::DictionaryBlocks;
mod error;
mod frame;
mod prefetch;

pub(crate) use decode::backend as decode_backend;
#[cfg(feature = "std")]
pub use decode::decompress_parallel;
pub use decode::{DecodeOptions, Decoder, decompress, decompress_with_dictionary};
pub use dictionary::Dictionary;
pub(crate) use encode::backend as encode_backend;
pub use encode::{EncodeOptions, Encoder, EncoderBuilder, Level, compress, compress_with};
#[cfg(feature = "std")]
pub use encode::{compress_parallel, compress_parallel_with};
pub use error::FormatError;
