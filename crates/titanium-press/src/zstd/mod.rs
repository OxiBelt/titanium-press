//! Zstandard (RFC 8878).
//!
//! [`decompress`] decodes any number of frames, one after the other.
//! [`DecodeOptions`] limits what it accepts. Frames that were compressed
//! with a [`Dictionary`] need it again.

mod codes;
mod decode;
mod dictionary;
mod error;
mod frame;

pub use decode::{DecodeOptions, decompress, decompress_with_dictionary};
pub use dictionary::Dictionary;
pub use error::FormatError;
