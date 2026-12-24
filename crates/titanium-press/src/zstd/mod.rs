//! Zstandard (RFC 8878).
//!
//! [`decompress`] decodes a whole input and [`Decoder`] a stream in pieces
//! of any size. Both read any number of frames, one after the other, and
//! [`DecodeOptions`] limits what they accept. Frames that were compressed
//! with a [`Dictionary`] need it again.

mod codes;
mod decode;
mod dictionary;
#[allow(
    dead_code,
    unused_imports,
    reason = "the match finders and the frame come later"
)]
mod encode;
mod error;
mod frame;

pub use decode::{DecodeOptions, Decoder, decompress, decompress_with_dictionary};
pub use dictionary::Dictionary;
pub use error::FormatError;
