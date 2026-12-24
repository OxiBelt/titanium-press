//! The decoding errors that only LZ4 frames have.

use core::fmt;

/// Why an LZ4 frame is malformed, as part of
/// [`DecodeError::Lz4`](crate::deflate::DecodeError::Lz4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FormatError {
    /// The input does not start with the magic number of an LZ4 frame or of
    /// a skippable frame.
    NotLz4,
    /// The frame header names a version of the format other than 1.
    UnsupportedVersion,
    /// The frame header sets reserved bits.
    ReservedBits,
    /// The frame header names no valid block maximum size.
    InvalidBlockSize,
    /// The checksum of the frame header does not match the header.
    HeaderChecksumMismatch {
        /// The checksum stored in the stream.
        expected: u8,
        /// The checksum of the header.
        actual: u8,
    },
    /// The stored size of a block is larger than the block maximum size.
    BlockTooLong,
    /// A block decodes to more than the block maximum size.
    BlockTooLarge,
    /// The data of a block ends inside a sequence, or after a match.
    UnfinishedBlock,
    /// A match has the distance 0.
    ZeroDistance,
    /// The content size in the frame header does not match the decoded
    /// size.
    ContentSizeMismatch {
        /// The size stored in the stream.
        expected: u64,
        /// The decoded size.
        actual: u64,
    },
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::NotLz4 => "not an LZ4 frame",
            Self::UnsupportedVersion => "unsupported LZ4 frame version",
            Self::ReservedBits => "reserved LZ4 frame header bits set",
            Self::InvalidBlockSize => "invalid LZ4 block maximum size",
            Self::HeaderChecksumMismatch { expected, actual } => {
                return write!(
                    f,
                    "LZ4 header checksum mismatch: \
                     stream has {expected:#04x}, header has {actual:#04x}"
                );
            }
            Self::BlockTooLong => "LZ4 block longer than the block maximum size",
            Self::BlockTooLarge => "LZ4 block decodes to more than the block maximum size",
            Self::UnfinishedBlock => "LZ4 block ends inside a sequence",
            Self::ZeroDistance => "LZ4 match with the distance 0",
            Self::ContentSizeMismatch { expected, actual } => {
                return write!(
                    f,
                    "LZ4 content size mismatch: stream has {expected}, data has {actual}"
                );
            }
        };
        f.write_str(message)
    }
}

impl core::error::Error for FormatError {}

impl From<FormatError> for crate::deflate::DecodeError {
    fn from(error: FormatError) -> Self {
        Self::Lz4(error)
    }
}
