//! The gzip container (RFC 1952): members made of a header, a raw DEFLATE
//! stream and a trailer with the CRC-32 and size of the data.
//!
//! The decoders read concatenated members as one stream by default, each
//! member with its own history, and verify every header CRC (FHCRC),
//! CRC-32 and size. Header fields are bounded by [`GzipOptions`].
//!
//! ```
//! use titanium_press::deflate::InflateOptions;
//! use titanium_press::gzip;
//!
//! // "hello hello hello" as Python's `gzip` module writes it, named
//! // `hello.txt`.
//! let stream = [
//!     0x1f, 0x8b, 0x08, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0x68,
//!     0x65, 0x6c, 0x6c, 0x6f, 0x2e, 0x74, 0x78, 0x74, 0x00, 0xcb, 0x48,
//!     0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x90, 0x00, 0x80, 0x88, 0xf9,
//!     0xe5, 0x11, 0x00, 0x00, 0x00,
//! ];
//! let data = gzip::decompress(&stream, &InflateOptions::default()).unwrap();
//! assert_eq!(data, b"hello hello hello");
//!
//! let mut decoder = gzip::Decoder::new();
//! let mut out = [0u8; 64];
//! decoder.decompress(&stream, &mut out).unwrap();
//! let name = decoder.header().and_then(|h| h.name.as_deref());
//! assert_eq!(name, Some(&b"hello.txt"[..]));
//! ```

mod decode;
mod encode;
mod header;

use alloc::vec::Vec;

#[cfg(feature = "std")]
pub use decode::decompress_parallel;
pub use decode::{Decoder, GzipOptions, decompress, decompress_with};
#[cfg(feature = "std")]
pub use encode::compress_parallel;
pub use encode::{Encoder, EncoderBuilder, HeaderFieldError, compress};

/// The fields of a gzip member header.
///
/// The decoders keep the header of the first member. Text fields are the
/// raw bytes of the stream (ISO 8859-1 by RFC 1952), without their
/// terminating zero.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Header {
    /// Modification time in seconds since the Unix epoch, 0 if unknown.
    pub mtime: u32,
    /// The operating system code (OS), 255 if unknown.
    pub os: u8,
    /// The extra field (FEXTRA), without its length.
    pub extra: Option<Vec<u8>>,
    /// The original file name (FNAME).
    pub name: Option<Vec<u8>>,
    /// The comment (FCOMMENT).
    pub comment: Option<Vec<u8>>,
    /// The data is probably text (FTEXT).
    pub text: bool,
    /// The extra flags byte (XFL): 2 for maximum compression, 4 for the
    /// fastest.
    pub xfl: u8,
    /// The header carries a header CRC (FHCRC), which was verified.
    pub header_crc: bool,
}
