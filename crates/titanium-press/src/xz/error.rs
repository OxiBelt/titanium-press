//! What can be wrong with an xz stream.

use core::fmt;

use crate::deflate::DecodeError;

/// Why an xz stream could not be decoded.
///
/// The decoders return it as [`DecodeError::Xz`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FormatError {
    /// The input does not start with the xz magic bytes.
    NotXz,
    /// A stream header, stream footer or block header sets reserved flag
    /// bits.
    ReservedFlags,
    /// The stream uses the integrity check with this ID, which is none of
    /// those of [`Check`](super::Check).
    UnsupportedCheck(u8),
    /// The CRC-32 of a stream header, block header, index or stream footer
    /// does not match its contents.
    HeaderChecksumMismatch {
        /// The CRC-32 stored in the stream.
        expected: u32,
        /// The CRC-32 of the header, index or footer.
        actual: u32,
    },
    /// A block header is malformed: a size or a filter that does not fit
    /// into it, a number that is not in its shortest form, or padding that
    /// is not zero.
    InvalidBlockHeader,
    /// A block uses the filter with this ID, which this crate does not
    /// know.
    UnsupportedFilter(u64),
    /// The filters of a block are not a valid chain: LZMA2 must be the last
    /// one and only there, and the properties must be valid.
    InvalidFilters,
    /// A block declares a dictionary of this many bytes: more than
    /// [`max_dictionary`](super::DecodeOptions::max_dictionary) allows, or
    /// more than there is memory for.
    DictionaryTooLarge(u32),
    /// The header of an LZMA2 chunk is invalid: a reserved control byte,
    /// invalid properties, or no reset where one is needed.
    InvalidChunk,
    /// The LZMA data of a chunk is invalid, or does not end where the chunk
    /// does.
    InvalidData,
    /// A match refers to data before the last dictionary reset, or farther
    /// back than the dictionary size.
    DistanceTooFarBack,
    /// The compressed or uncompressed size in a block header is not that of
    /// the block.
    BlockSizeMismatch,
    /// The padding after a block is not zero, or the padding between two
    /// streams is not a multiple of four bytes.
    InvalidPadding,
    /// The integrity check of a block does not match its data.
    CheckMismatch,
    /// The index is malformed: a number that is not in its shortest form or
    /// out of range, or padding that is not zero.
    InvalidIndex,
    /// The index does not list the blocks of the stream.
    IndexMismatch,
    /// The stream footer does not end with the footer magic bytes, or does
    /// not match the stream header or the size of the index.
    InvalidFooter,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::NotXz => "not an xz stream",
            Self::ReservedFlags => "reserved xz header flags set",
            Self::UnsupportedCheck(id) => {
                return write!(f, "unsupported xz integrity check {id}");
            }
            Self::HeaderChecksumMismatch { expected, actual } => {
                return write!(
                    f,
                    "xz header CRC mismatch: stream has {expected:#010x}, header has {actual:#010x}"
                );
            }
            Self::InvalidBlockHeader => "invalid xz block header",
            Self::UnsupportedFilter(id) => return write!(f, "unsupported xz filter {id:#x}"),
            Self::InvalidFilters => "invalid xz filter chain",
            Self::DictionaryTooLarge(size) => {
                return write!(f, "LZMA2 dictionary of {size} bytes is too large");
            }
            Self::InvalidChunk => "invalid LZMA2 chunk header",
            Self::InvalidData => "invalid LZMA data",
            Self::DistanceTooFarBack => "LZMA match distance too far back",
            Self::BlockSizeMismatch => "xz block sizes do not match the block header",
            Self::InvalidPadding => "invalid xz padding",
            Self::CheckMismatch => "xz integrity check does not match the data",
            Self::InvalidIndex => "invalid xz index",
            Self::IndexMismatch => "xz index does not match the blocks",
            Self::InvalidFooter => "invalid xz stream footer",
        };
        f.write_str(message)
    }
}

impl core::error::Error for FormatError {}

impl From<FormatError> for DecodeError {
    fn from(error: FormatError) -> Self {
        Self::Xz(error)
    }
}
