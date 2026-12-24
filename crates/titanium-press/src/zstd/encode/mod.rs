//! The encoder.
//!
//! A match finder ([`fast`], [`double`] or [`rows`], as the level says)
//! parses a block into literals and sequences, and [`block`] writes them.
//! [`segment`] does that for a segment of the input, after which the encoder
//! starts over, and [`one_shot`] and [`stream`] make frames of them.

mod bits;
mod block;
mod double;
mod fast;
mod fse;
mod huffman;
mod level;
mod literals;
mod matches;
mod one_shot;
mod rows;
mod segment;
mod sequences;
#[cfg(test)]
mod spec;
mod stream;
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse",
    not(titanium_press_force_soft)
))]
mod x86_64;

pub use level::Level;
pub use one_shot::compress;
#[cfg(feature = "std")]
pub use one_shot::compress_parallel;
pub use stream::{Encoder, EncoderBuilder};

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
