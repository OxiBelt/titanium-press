//! The decoding errors: those of DEFLATE and its zlib and gzip containers,
//! and those that every format has.

use core::fmt;

use crate::brotli;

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
    /// A one-shot decoder found bytes after the end of the stream, or a
    /// gzip decoder found bytes that do not start another member.
    TrailingData,
    /// The container names a compression method other than DEFLATE (8).
    UnsupportedMethod,
    /// The zlib header check bits (FCHECK) are wrong.
    InvalidHeaderCheck,
    /// The zlib header declares a window larger than 32 KiB.
    InvalidWindowSize,
    /// The zlib stream needs a preset dictionary with this Adler-32 and
    /// none was given.
    DictionaryRequired {
        /// The dictionary identifier (DICTID) of the stream.
        id: u32,
    },
    /// The preset dictionary given is not the one the zlib stream needs.
    DictionaryMismatch {
        /// The dictionary identifier (DICTID) of the stream.
        expected: u32,
        /// The Adler-32 of the dictionary given.
        actual: u32,
    },
    /// The checksum of the decoded data (Adler-32 for zlib, CRC-32 for
    /// gzip) does not match the stream's trailer.
    ChecksumMismatch {
        /// The checksum stored in the stream.
        expected: u32,
        /// The checksum of the decoded data.
        actual: u32,
    },
    /// The input does not start with the gzip magic bytes.
    NotGzip,
    /// The gzip header sets reserved flag bits.
    ReservedFlags,
    /// A gzip header field (extra field, file name or comment) is longer
    /// than the decoder's limit.
    HeaderFieldTooLong,
    /// The gzip header CRC (FHCRC) does not match the header.
    HeaderChecksumMismatch {
        /// The header CRC stored in the stream.
        expected: u16,
        /// The low 16 bits of the CRC-32 of the header.
        actual: u16,
    },
    /// The gzip member size (ISIZE) does not match the decoded size
    /// modulo 2^32.
    LengthMismatch {
        /// The size stored in the stream.
        expected: u32,
        /// The decoded size modulo 2^32.
        actual: u32,
    },
    /// The Brotli stream is malformed.
    Brotli(brotli::FormatError),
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
            Self::UnsupportedMethod => "unsupported compression method",
            Self::InvalidHeaderCheck => "incorrect zlib header check",
            Self::InvalidWindowSize => "invalid zlib window size",
            Self::DictionaryRequired { id } => {
                return write!(f, "preset dictionary {id:#010x} required");
            }
            Self::DictionaryMismatch { expected, actual } => {
                return write!(
                    f,
                    "preset dictionary {actual:#010x} given, {expected:#010x} required"
                );
            }
            Self::ChecksumMismatch { expected, actual } => {
                return write!(
                    f,
                    "checksum mismatch: stream has {expected:#010x}, data has {actual:#010x}"
                );
            }
            Self::NotGzip => "not a gzip stream",
            Self::ReservedFlags => "reserved gzip header flags set",
            Self::HeaderFieldTooLong => "gzip header field too long",
            Self::HeaderChecksumMismatch { expected, actual } => {
                return write!(
                    f,
                    "gzip header CRC mismatch: stream has {expected:#06x}, header has {actual:#06x}"
                );
            }
            Self::LengthMismatch { expected, actual } => {
                return write!(
                    f,
                    "gzip size mismatch: stream has {expected}, data has {actual}"
                );
            }
            Self::Brotli(error) => return error.fmt(f),
        };
        f.write_str(message)
    }
}

impl core::error::Error for DecodeError {}
