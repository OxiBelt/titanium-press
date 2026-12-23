//! The ways a Brotli stream can be malformed.

use core::fmt;

/// Why a Brotli stream is malformed (RFC 7932).
///
/// [`DecodeError::Brotli`](crate::deflate::DecodeError::Brotli) holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FormatError {
    /// The stream starts with the bits that are reserved. Streams with a
    /// window of more than 24 bits, an extension of the format that is not
    /// supported, start like this.
    InvalidWindowBits,
    /// The length of a meta-block or of its metadata takes more digits than
    /// it needs: the highest one is zero.
    InvalidMetaBlockLength,
    /// The reserved bit in the header of a metadata block is set.
    ReservedBit,
    /// The bits that fill up the last byte in front of stored bytes, or at
    /// the end of the stream, are not zero.
    InvalidPadding,
    /// A simple prefix code has a symbol twice, or one that is not in its
    /// alphabet.
    InvalidSymbol,
    /// The code lengths of a prefix code do not form a complete code, or
    /// there are more of them than symbols.
    InvalidCodeLengths,
    /// A run of zeros goes past the end of a context map.
    InvalidContextMap,
    /// A block ended and there is no other block type to switch to. Such a
    /// block has 2^24 symbols, more than any meta-block needs.
    MissingBlockType,
    /// A command makes more bytes than its meta-block has left.
    InvalidLength,
    /// A distance is zero or negative.
    InvalidDistance,
    /// A distance beyond the window does not lead to a word of the static
    /// dictionary: there are no words of this length, or fewer transforms.
    InvalidDictionaryWord,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidWindowBits => "invalid Brotli window size",
            Self::InvalidMetaBlockLength => "invalid Brotli meta-block length",
            Self::ReservedBit => "reserved Brotli meta-block bit set",
            Self::InvalidPadding => "nonzero Brotli padding bits",
            Self::InvalidSymbol => "invalid symbol in a simple Brotli prefix code",
            Self::InvalidCodeLengths => "invalid Brotli code lengths",
            Self::InvalidContextMap => "invalid Brotli context map",
            Self::MissingBlockType => "Brotli block switch without another block type",
            Self::InvalidLength => "Brotli command longer than its meta-block",
            Self::InvalidDistance => "invalid Brotli distance",
            Self::InvalidDictionaryWord => "invalid Brotli dictionary reference",
        })
    }
}

impl core::error::Error for FormatError {}
