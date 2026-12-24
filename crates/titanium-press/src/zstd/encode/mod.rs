//! Encoding of blocks (RFC 8878 section 3.1.1.2).

mod bits;
mod block;
mod fse;
mod huffman;
mod literals;
mod sequences;
#[cfg(test)]
mod spec;

pub(crate) use block::BlockWriter;

/// `literals` bytes of literals, then a match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sequence {
    pub(crate) literals: u32,
    /// As in the format: 1 to 3 name a repeat offset, a larger value is
    /// the offset plus 3.
    pub(crate) offset_value: u32,
    pub(crate) match_len: u32,
}

/// How much time to spend on making a block smaller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Effort {
    /// One size of each new table, the usual one for the number of codes.
    Fast,
    /// Two sizes of each new table.
    Normal,
    /// Every size of each new table, and a closer look at literals that
    /// seem random.
    Best,
}
