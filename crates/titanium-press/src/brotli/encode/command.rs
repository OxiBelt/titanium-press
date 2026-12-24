//! What the parse hands to the writer of a meta-block.

/// Distance codes below this are the short codes of RFC 7932 section 4,
/// which refer to the last four distances.
pub(in crate::brotli) const SHORT_CODES: u32 = 16;

/// An insert-and-copy command: some literals, then a copy.
///
/// The commands of a meta-block cover its data without a gap: the literals
/// of a command are the next `insert` bytes of the data, and the copy makes
/// the `output` bytes behind them. Only the last command may have no copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::brotli) struct Command {
    /// The number of literals in front of the copy.
    pub(in crate::brotli) insert: u32,
    /// The copy length that the stream holds, from 2 on: the number of
    /// bytes to copy, or for a word of the static dictionary the length of
    /// the word before its transform. 0 if there is no copy.
    pub(in crate::brotli) copy: u32,
    /// The number of bytes that the copy makes. It differs from `copy` for
    /// words of the static dictionary only.
    pub(in crate::brotli) output: u32,
    /// The distance code: below [`SHORT_CODES`] one of the short codes,
    /// else the distance plus `SHORT_CODES - 1`. 0 if there is no copy.
    pub(in crate::brotli) distance: u32,
}
