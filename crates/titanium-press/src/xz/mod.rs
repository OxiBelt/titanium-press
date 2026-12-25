//! The xz container and the LZMA2 compression in it.
//!
//! A stream has any number of blocks, each compressed on its own and
//! followed by a [`Check`] of its data, and an index with the sizes of the
//! blocks. A file can hold several streams with padding between them. The
//! decoders read all of them, verify every check, size and header CRC, and
//! undo the Delta and BCJ filters. The encoders write one stream with the
//! LZMA2 filter alone.
//!
//! Small streams can decode to a lot: LZMA2 expands data up to about 7000
//! times. Set [`DecodeOptions::max_output`] for input that is not trusted,
//! and [`DecodeOptions::max_dictionary`] for the streaming decoder.
//!
//! ```
//! use titanium_press::xz;
//!
//! // "hello hello hello" as the `xz` program writes it.
//! let stream = [
//!     0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04, 0xe6, 0xd6, 0xb4,
//!     0x46, 0x02, 0x00, 0x21, 0x01, 0x16, 0x00, 0x00, 0x00, 0x74, 0x2f,
//!     0xe5, 0xa3, 0xe0, 0x00, 0x10, 0x00, 0x0b, 0x5d, 0x00, 0x34, 0x19,
//!     0x49, 0xee, 0x8d, 0xe9, 0x4f, 0x7e, 0x15, 0xe0, 0x00, 0x00, 0x00,
//!     0x4b, 0x88, 0xe6, 0xda, 0x44, 0x80, 0x07, 0x76, 0x00, 0x01, 0x27,
//!     0x11, 0xbc, 0x27, 0xf3, 0x90, 0x1f, 0xb6, 0xf3, 0x7d, 0x01, 0x00,
//!     0x00, 0x00, 0x00, 0x04, 0x59, 0x5a,
//! ];
//! let data = xz::decompress(&stream, &xz::DecodeOptions::default());
//! assert_eq!(data.unwrap(), b"hello hello hello");
//! ```

mod decode;
mod encode;
mod error;
mod filter;
mod header;
mod index;

#[cfg(feature = "std")]
use alloc::{vec, vec::Vec};

#[cfg(feature = "std")]
pub use decode::decompress_parallel;
pub use decode::{DecodeOptions, Decoder, decompress};
#[cfg(feature = "std")]
pub use encode::research;
pub use encode::{EncodeOptions, Encoder, Level, compress, compress_with};
#[cfg(feature = "std")]
pub use encode::{compress_parallel, compress_parallel_with};
pub use error::FormatError;

/// A zeroed vector for the output of `threads` threads, or `None` if there
/// is not enough memory for it and them. Nothing is written here where the
/// system hands out zeroed pages on demand.
#[cfg(feature = "std")]
fn zeroed(size: usize, threads: usize) -> Option<Vec<u8>> {
    // A failed allocation of `vec!` would end the program, and `size` can be
    // far more than what is needed in the end.
    if size > 1 << 20 {
        let mut probe = Vec::<u8>::new();
        let besides = threads.saturating_mul(1 << 22);
        let result = probe.try_reserve_exact(size.saturating_add(besides));
        // Keeps the compiler from leaving the allocation out.
        core::hint::black_box(&probe);
        result.ok()?;
    }
    Some(vec![0; size])
}

/// The integrity check that a stream keeps of the data of each block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Check {
    /// No check (ID 0). Damaged data may go unnoticed.
    None,
    /// CRC-32 (ID 1).
    Crc32,
    /// CRC-64 (ID 4), what the `xz` program uses by default.
    #[default]
    Crc64,
    /// SHA-256 (ID 10).
    Sha256,
}

impl Check {
    /// The check with this ID in the stream header.
    pub(crate) fn from_id(id: u8) -> Option<Self> {
        Some(match id {
            0 => Self::None,
            1 => Self::Crc32,
            4 => Self::Crc64,
            10 => Self::Sha256,
            _ => return None,
        })
    }

    /// The ID of the check in the stream header.
    pub(crate) const fn id(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Crc32 => 1,
            Self::Crc64 => 4,
            Self::Sha256 => 10,
        }
    }

    /// The size of the check after each block.
    pub(crate) const fn size(self) -> usize {
        match self {
            Self::None => 0,
            Self::Crc32 => 4,
            Self::Crc64 => 8,
            Self::Sha256 => 32,
        }
    }
}
