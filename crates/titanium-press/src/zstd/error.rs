//! Why a Zstandard frame cannot be decoded.

use core::fmt;

use crate::deflate::DecodeError;

/// What is wrong with a malformed Zstandard frame, or with the dictionary
/// for it: the reason inside [`DecodeError::Zstd`].
///
/// Other reasons are errors that the formats share: a truncated stream,
/// data after its end, an exceeded output limit, a wrong checksum, a
/// missing dictionary and a match that reaches too far back
/// ([`DecodeError::DistanceTooFarBack`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FormatError {
    /// The input does not start with the magic number of a frame.
    MagicNumber,
    /// The frame header sets the reserved bit.
    ReservedBit,
    /// The frame needs a larger window than
    /// [`max_window`](super::DecodeOptions::max_window) allows.
    WindowTooLarge,
    /// A block has the reserved type 3.
    BlockType,
    /// A block, or what it decodes to, is larger than the frame allows.
    BlockTooLarge,
    /// The literals section of a block does not fit into the block, or its
    /// streams do not have the sizes it declares.
    Literals,
    /// The Huffman code of the literals is not a complete prefix code of at
    /// most 11 bits, or its description is malformed.
    HuffmanCode,
    /// The header of a sequences section is malformed.
    Sequences,
    /// The distribution of an FSE table is malformed, or has symbols that
    /// do not exist.
    Distribution,
    /// A block uses a table of an earlier block, but there is none.
    MissingTable,
    /// A bit stream ends before all of its symbols, or goes on after them.
    BitStream,
    /// The sequences of a block take more literals than it has.
    LiteralLength,
    /// A repeat offset is zero.
    Offset,
    /// The frame does not decode to the size that its header declares.
    ContentSize,
    /// The dictionary is malformed.
    Dictionary,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MagicNumber => "not a Zstandard frame",
            Self::ReservedBit => "reserved frame header bit set",
            Self::WindowTooLarge => "window size exceeds the limit",
            Self::BlockType => "reserved block type",
            Self::BlockTooLarge => "block too large",
            Self::Literals => "invalid literals section",
            Self::HuffmanCode => "invalid Huffman code",
            Self::Sequences => "invalid sequences section",
            Self::Distribution => "invalid FSE distribution",
            Self::MissingTable => "no earlier table to repeat",
            Self::BitStream => "bit stream does not match its symbols",
            Self::LiteralLength => "sequences take more literals than there are",
            Self::Offset => "repeat offset is zero",
            Self::ContentSize => "content does not have the declared size",
            Self::Dictionary => "invalid dictionary",
        })
    }
}

impl core::error::Error for FormatError {}

impl From<FormatError> for DecodeError {
    fn from(error: FormatError) -> Self {
        Self::Zstd(error)
    }
}
