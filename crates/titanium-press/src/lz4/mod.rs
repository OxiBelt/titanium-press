//! The LZ4 frame format, version 1.6 of its description.
//!
//! A frame is a header and blocks of up to 4 MiB of data, which store their
//! length. [`Encoder`] and [`Decoder`] are streaming codecs without I/O.
//! [`compress`] and [`decompress`] work on a whole input at once.
//!
//! The decoders read the frames of an input one after the other and pass
//! over skippable frames. They check every checksum and the content size.
//! Frames that need a dictionary are refused with
//! [`DecodeError::DictionaryRequired`](crate::deflate::DecodeError), and
//! legacy frames, from before the frame format, with
//! [`FormatError::NotLz4`].
//!
//! ```
//! use titanium_press::lz4::{DecodeOptions, Decoder, EncodeOptions};
//! use titanium_press::lz4::{compress, decompress};
//!
//! let stream = compress(b"hello, world", &EncodeOptions::default());
//! let data = decompress(&stream, &DecodeOptions::default()).unwrap();
//! assert_eq!(data, b"hello, world");
//!
//! // "hello hello hello hello" as the `lz4` tool writes it.
//! let stream = [
//!     0x04, 0x22, 0x4d, 0x18, 0x64, 0x40, 0xa7, 0x0f, 0x00, 0x00, 0x00,
//!     0x68, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x20, 0x06, 0x00, 0x50, 0x68,
//!     0x65, 0x6c, 0x6c, 0x6f, 0x00, 0x00, 0x00, 0x00, 0xf2, 0x6b, 0x94,
//!     0x0b,
//! ];
//! let mut decoder = Decoder::new();
//! let mut out = [0u8; 64];
//! let progress = decoder.decompress(&stream, &mut out).unwrap();
//! assert_eq!(&out[..progress.produced], b"hello hello hello hello");
//! assert!(decoder.header().is_some_and(|h| h.content_checksum));
//! ```
//!
//! # Several threads
//!
//! With the `std` feature, `compress_parallel` compresses one input on
//! several threads, to the bytes of [`compress`], and `decompress_parallel`
//! decodes one with the result of [`decompress`].
//!
//! # Memory and untrusted input
//!
//! The streaming encoder holds the input of a block, or of 1 MiB if the
//! blocks are smaller and linked, up to 64 KiB before it, and about as much
//! for the output of the block: 8.5 MiB in all for blocks of 4 MiB.
//!
//! The streaming decoder holds up to 64 KiB of history, whatever the size of
//! the blocks. Matches are checked against the history that exists, and a
//! block may not decode to more than the header allows. Malformed input is
//! an error, never a panic. [`DecodeOptions::max_output`] bounds the decoded
//! size.

mod block;
mod copy;
mod decode;
mod encode;
mod error;
mod header;
#[cfg(feature = "std")]
mod parallel;

pub use decode::{DecodeOptions, Decoder, decompress};
pub use encode::{EncodeOptions, Encoder, Level, compress};
pub use error::FormatError;
pub use header::Header;
#[cfg(feature = "std")]
pub use parallel::{compress_parallel, decompress_parallel};

/// The most bytes that a block of a frame decodes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BlockSize {
    /// 64 KiB.
    KiB64,
    /// 256 KiB.
    KiB256,
    /// 1 MiB.
    MiB1,
    /// 4 MiB.
    #[default]
    MiB4,
}

impl BlockSize {
    /// The size in bytes.
    #[must_use]
    pub const fn bytes(self) -> usize {
        1 << (8 + 2 * self.code())
    }

    /// The code of the size in the frame header.
    const fn code(self) -> u8 {
        match self {
            Self::KiB64 => 4,
            Self::KiB256 => 5,
            Self::MiB1 => 6,
            Self::MiB4 => 7,
        }
    }

    /// The size with this code, if it is a valid one.
    const fn from_code(code: u8) -> Option<Self> {
        match code {
            4 => Some(Self::KiB64),
            5 => Some(Self::KiB256),
            6 => Some(Self::MiB1),
            7 => Some(Self::MiB4),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
