//! The encoder.
//!
//! A match finder ([`fast`], [`double`] or [`rows`], as the level says)
//! parses a block into literals and sequences, and [`block`] writes them.
//! [`segment`] does that for a segment of the input, after which the encoder
//! starts over, and [`one_shot`] and [`stream`] make frames of them.

mod bits;
mod block;
mod blocks;
mod double;
mod fast;
mod forest;
mod fse;
#[cfg(feature = "std")]
mod grove;
mod huffman;
mod level;
mod literals;
mod matches;
mod one_shot;
mod optimal;
mod pairs;
mod prices;
mod rows;
mod segment;
mod sequences;
#[cfg(test)]
mod spec;
mod split;
mod stream;

use core::num::NonZeroU64;

pub(crate) use fast::backend;
pub use level::Level;
pub use one_shot::{compress, compress_with};
#[cfg(feature = "std")]
pub use one_shot::{compress_parallel, compress_parallel_with};
pub(crate) use segment::dictionary::DictionaryBlocks;
pub use stream::{Encoder, EncoderBuilder};

/// The largest frame size that has an effect.
const MAX_FRAME: u64 = 1 << 31;

/// Options of the functions that compress a whole input.
///
/// ```
/// use std::num::NonZeroU64;
/// use titanium_press::zstd::{EncodeOptions, Level};
///
/// let options = EncodeOptions {
///     frame_size: NonZeroU64::new(16 << 20),
///     ..EncodeOptions::from(Level::BEST)
/// };
/// # let _ = options;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EncodeOptions {
    /// How hard to compress.
    pub level: Level,
    /// The bytes of input in each frame but the last, at most 2 GiB. `None`,
    /// the default, makes a single frame.
    ///
    /// No frame needs another one, so a decoder can start at each of them,
    /// and several threads can decode one each. That helps the most if there
    /// are at least as many frames as threads. But every frame forgets the
    /// data before it. With 16 MiB, the output for the Silesia corpus, 212
    /// MB, got 0.02% larger at level 1 and 0.3% at level 9; with 4 MiB, 0.1%
    /// and 1.6%. Decoders have to read frames in a row as one stream, but
    /// some programs stop after the first one.
    pub frame_size: Option<NonZeroU64>,
}

impl From<Level> for EncodeOptions {
    /// The default options at `level`.
    fn from(level: Level) -> Self {
        Self {
            level,
            ..Self::default()
        }
    }
}

/// The bytes of input after which a frame ends for this
/// [`frame_size`](EncodeOptions::frame_size). Without one, no input is that
/// long.
fn frame_limit(frame_size: Option<NonZeroU64>) -> u64 {
    frame_size.map_or(u64::MAX, |size| size.get().min(MAX_FRAME))
}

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
    /// As [`Fast`](Self::Fast), but literals stay as they are, unless all of
    /// them are equal.
    Least,
    /// One size of each new table, the usual one for the number of codes.
    Fast,
    /// Two sizes of each new table.
    Normal,
    /// Every size of each new table, and a closer look at literals that
    /// seem random.
    Best,
}
