//! The zlib container (RFC 1950): a two-byte header, an optional preset
//! dictionary identifier, a raw DEFLATE stream and the Adler-32 of the
//! data.
//!
//! The header's window size (CINFO) is the ceiling of the decoder's
//! history: matches reaching farther back are rejected. A stream with a
//! preset dictionary (FDICT) decodes only with the dictionary whose
//! Adler-32 is the stream's identifier.
//!
//! ```
//! use titanium_press::deflate::InflateOptions;
//! use titanium_press::zlib;
//!
//! // "hello hello hello" as Python's `zlib.compress` writes it.
//! let stream = [
//!     0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x90,
//!     0x00, 0x3a, 0x2e, 0x06, 0x7d,
//! ];
//! let data = zlib::decompress(&stream, &InflateOptions::default()).unwrap();
//! assert_eq!(data, b"hello hello hello");
//! ```

mod decode;
mod encode;

#[cfg(feature = "std")]
pub use decode::decompress_parallel;
pub use decode::{Decoder, decompress, decompress_with_dictionary};
#[cfg(feature = "std")]
pub use encode::compress_parallel;
pub use encode::{Encoder, compress};
