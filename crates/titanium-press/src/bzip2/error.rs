//! What can be wrong with a bzip2 stream.

use core::fmt;

/// Why the input is not a valid bzip2 stream.
///
/// It is the reason inside [`DecodeError::Bzip2`]. Errors that other
/// formats have as well, such as a wrong checksum or input that ends too
/// early, are variants of [`DecodeError`] itself.
///
/// [`DecodeError`]: crate::deflate::DecodeError
/// [`DecodeError::Bzip2`]: crate::deflate::DecodeError::Bzip2
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FormatError {
    /// The input does not start with `BZh` and a digit from 1 to 9.
    InvalidHeader,
    /// Neither a block nor the end of the stream starts where one of them
    /// has to.
    InvalidBlockHeader,
    /// A block says that it has no byte value at all.
    NoSymbols,
    /// The number of Huffman tables of a block is not from 2 to 6.
    InvalidTableCount,
    /// A block has no selectors, selects a table that it does not have, or
    /// goes on after its last selector.
    InvalidSelector,
    /// A Huffman code length is not from 1 to 20.
    InvalidCodeLength,
    /// The code lengths of a table that is used give more codes than there
    /// are.
    InvalidCodeLengths,
    /// The input holds a code that is not in the table.
    InvalidCode,
    /// A block has more data than the header of the stream allows.
    BlockTooLong,
    /// A block names a row to start with that it does not have.
    InvalidOrigin,
    /// A block ends after four equal bytes, without the number of further
    /// ones that has to follow them.
    MissingRunLength,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidHeader => "not a bzip2 stream",
            Self::InvalidBlockHeader => "invalid bzip2 block header",
            Self::NoSymbols => "bzip2 block without symbols",
            Self::InvalidTableCount => "invalid number of bzip2 Huffman tables",
            Self::InvalidSelector => "invalid bzip2 table selector",
            Self::InvalidCodeLength => "bzip2 code length out of range",
            Self::InvalidCodeLengths => "over-subscribed bzip2 Huffman code",
            Self::InvalidCode => "invalid bzip2 Huffman code",
            Self::BlockTooLong => "bzip2 block longer than its stream allows",
            Self::InvalidOrigin => "bzip2 block origin out of range",
            Self::MissingRunLength => "bzip2 block without its last run length",
        })
    }
}

impl core::error::Error for FormatError {}
