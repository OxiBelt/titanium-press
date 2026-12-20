//! The decoding errors of DEFLATE and its containers.

use core::fmt;

/// Why a compressed stream could not be decoded.
///
/// Every malformed input is reported as one of these errors; decoding
/// never panics on untrusted input. The streaming decoders keep returning
/// the first error once they have reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// A block header names the reserved block type 3.
    InvalidBlockType,
    /// The length of a stored block does not match its one's complement.
    StoredLengthMismatch,
    /// A dynamic block declares more than 286 literal/length codes or more
    /// than 30 distance codes.
    TooManySymbols,
    /// The code lengths of a dynamic block do not form a valid prefix
    /// code: over-subscribed, or incomplete where RFC 1951 decoders
    /// reject it.
    InvalidCodeLengths,
    /// A code length repeat has no previous length to repeat, or runs past
    /// the declared number of code lengths.
    InvalidRepeat,
    /// The literal/length code of a dynamic block has no end-of-block code.
    MissingEndOfBlock,
    /// The input holds a literal/length code that is not part of the code,
    /// or one of the reserved symbols 286 and 287.
    InvalidLiteralLength,
    /// The input holds a distance code that is not part of the code, or
    /// one of the reserved symbols 30 and 31.
    InvalidDistance,
    /// A match refers to data before the start of the stream (or of the
    /// preset dictionary), or farther back than the window allows.
    DistanceTooFarBack,
    /// The decoded data would exceed the caller's
    /// [`max_output`](super::InflateOptions::max_output).
    OutputLimit,
    /// The input of a one-shot decoder ended before the end of the stream.
    Truncated,
    /// A one-shot decoder found bytes after the end of the stream.
    TrailingData,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidBlockType => "invalid DEFLATE block type",
            Self::StoredLengthMismatch => "stored block length does not match its complement",
            Self::TooManySymbols => "too many literal/length or distance codes",
            Self::InvalidCodeLengths => "invalid Huffman code lengths",
            Self::InvalidRepeat => "invalid code length repeat",
            Self::MissingEndOfBlock => "literal/length code without an end-of-block code",
            Self::InvalidLiteralLength => "invalid literal/length code",
            Self::InvalidDistance => "invalid distance code",
            Self::DistanceTooFarBack => "match distance too far back",
            Self::OutputLimit => "decoded data exceeds the output limit",
            Self::Truncated => "compressed stream is truncated",
            Self::TrailingData => "trailing data after the compressed stream",
        };
        f.write_str(message)
    }
}

impl std::error::Error for DecodeError {}
