//! Compression levels and the settings behind them.

use super::Effort;
use super::pairs::Depths;
use crate::zstd::frame::Frame;

/// A Zstandard compression level: from 1 to 15, or below 0.
///
/// Higher levels search harder for matches: they compress better and run
/// slower. The numbers mean about the same as those of the reference
/// implementation. There is no level 0, which stands for the default there.
///
/// Levels below 0 are faster than level 1, but their output is a good deal
/// larger. Level -5 is what the `zstd` program calls `--fast=5`. Each level
/// further down skips one more byte between the places where it looks for a
/// match. Bytes without a match are not compressed at all, which makes
/// decompression faster, too.
///
/// | Level | Search | Window |
/// |-------|--------|--------|
/// | -1 and below | as level 1, at fewer and fewer positions | 512 KiB |
/// | 1, 2  | the last position of each hash | 512 KiB, 1 MiB |
/// | 3, 4  | the same with a second hash for long matches | 2 MiB |
/// | 5     | the best of 8 candidates | 2 MiB |
/// | 6, 7  | 8 or 16 candidates, and again at the next position | 2 MiB |
/// | 8     | 16 candidates, and again at the next two positions | 2 MiB |
/// | 9     | the same with a larger window | 4 MiB |
/// | 10 to 12 | the same with 32 or 64 candidates | 4 MiB |
/// | 13 to 15 | up to 20, 36 or 56 candidates at every position, and the choice of matches that takes the fewest bits | 4 MiB |
///
/// ```
/// use titanium_press::zstd::Level;
///
/// assert_eq!(Level::new(3), Some(Level::DEFAULT));
/// assert_eq!(Level::new(0), None);
/// assert!(Level::new(-5) < Some(Level::FASTEST));
/// assert_eq!(Level::default().get(), 3);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(i32);

impl Level {
    /// Level -131072, the lowest one. It skips whole blocks and finds no
    /// match, and levels below about -1000 find too few to be of much use.
    pub const MIN: Self = Self(-(1 << 17));
    /// Level 1: the fastest compression, apart from the levels below 0.
    pub const FASTEST: Self = Self(1);
    /// Level 3: the default balance of speed and size, as in the reference
    /// implementation.
    pub const DEFAULT: Self = Self(3);
    /// Level 15: the smallest output.
    pub const BEST: Self = Self(15);

    /// The level `level`, or `None` if it is 0, over 15 or below
    /// [`Level::MIN`].
    #[must_use]
    pub const fn new(level: i32) -> Option<Self> {
        if Self::MIN.0 <= level && level <= Self::BEST.0 && level != 0 {
            Some(Self(level))
        } else {
            None
        }
    }

    /// The level as a number, which is not 0.
    #[must_use]
    pub const fn get(self) -> i32 {
        self.0
    }

    /// The settings of the level.
    pub(crate) fn config(self) -> Config {
        let mut config = match usize::try_from(self.0 - 1) {
            Ok(index) => CONFIGS.get(index).copied().unwrap_or(CONFIGS[2]),
            Err(_) => negative(self.0.unsigned_abs()),
        };
        if cfg!(fuzzing) {
            // So that the inputs of a fuzzer have several segments.
            config.segment = 1 << 14;
            config.history = 1 << 12;
        }
        config
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How a level looks for matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Strategy {
    /// One table with the last position of each hash.
    Fast {
        /// How far it is at first from one pair of positions where it looks
        /// for a match to the next one, at least 2.
        step: u32,
    },
    /// Two of them, for long and for short matches.
    Double {
        /// The logarithm of the size of the second one.
        short: u32,
    },
    /// Rows of the last positions of each hash.
    Rows {
        /// The logarithm of the length of a row.
        row: u32,
        /// The most candidates of a search.
        depth: u32,
        /// At how many more positions to look for a better match.
        lazy: u32,
    },
    /// Two sets of rows, for short and for long matches, and the parse that
    /// takes the fewest bits.
    Pairs {
        /// The logarithm of the size of the rows for long matches.
        long: u32,
        depths: Depths,
        /// A match of this length is taken without looking further.
        nice: u32,
    },
}

/// The settings of a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Config {
    pub(super) strategy: Strategy,
    /// The logarithm of the size of the window.
    pub(super) window: u32,
    /// The logarithm of the size of the (first) table.
    pub(super) table: u32,
    /// How many bytes the hash is made of.
    pub(super) bytes: u32,
    /// The input after which the encoder starts over.
    pub(crate) segment: usize,
    /// The last part of the input before that, which it does not forget.
    pub(crate) history: usize,
    pub(super) effort: Effort,
}

/// Up to so much input, the levels below 0 use hashes of 5 bytes, like the
/// reference implementation. They find more matches, which takes more time.
const SHORT_LEN: usize = 1 << 18;

impl Config {
    /// What the header of a frame says.
    pub(crate) const fn frame(&self, content_size: Option<u64>, checksum: bool) -> Frame {
        Frame {
            window: 1 << self.window,
            content_size,
            checksum,
            dictionary: 0,
        }
    }

    /// The settings for an input of `len` bytes in all: smaller tables, if
    /// it would not fill them, and other hashes at the levels below 0.
    pub(crate) fn for_len(mut self, len: usize) -> Self {
        let log = (len.max(1) - 1).checked_ilog2().unwrap_or(0) + 1;
        self.table = self.table.min((log + 1).max(10));
        if let Strategy::Double { short } = &mut self.strategy {
            *short = (*short).min(log.max(10));
        }
        if let Strategy::Pairs { long, .. } = &mut self.strategy {
            *long = (*long).min((log + 1).max(10));
        }
        if self.effort == Effort::Least && len <= SHORT_LEN {
            self.bytes = 5;
        }
        self
    }
}

const fn config(
    strategy: Strategy,
    [window, table, bytes]: [u32; 3],
    [segment, history]: [u32; 2],
    effort: Effort,
) -> Config {
    Config {
        strategy,
        window,
        table,
        bytes,
        segment: 1 << segment,
        history: 1 << history,
        effort,
    }
}

/// The settings of level `-number`. Only the step depends on it, and it is
/// the one of the reference implementation.
const fn negative(number: u32) -> Config {
    config(
        Strategy::Fast { step: number + 1 },
        [19, 13, 6],
        [21, 16],
        Effort::Least,
    )
}

/// The strategy of the levels from 13 on. The first number is the logarithm
/// of the size of the rows for long matches, and the last one the length of
/// a match that is taken at once.
const fn pairs(long: u32, depths: [u32; 2], nice: u32) -> Strategy {
    Strategy::Pairs {
        long,
        depths: Depths {
            short: depths[0],
            long: depths[1],
        },
        nice,
    }
}

const fn rows(row: u32, depth: u32, lazy: u32) -> Strategy {
    Strategy::Rows { row, depth, lazy }
}

/// The settings of levels 1 to 15. Those of the match finders up to level 12
/// are like the ones of the reference implementation for a large input. The
/// others are what gives a smaller output than there in the same time, as
/// measured with the Silesia corpus. After the
/// strategy come the logarithms of the window and of the table, the bytes
/// of the hash, and the logarithms of the segment and of its history.
const CONFIGS: [Config; 15] = [
    config(
        Strategy::Fast { step: 2 },
        [19, 14, 7],
        [21, 17],
        Effort::Fast,
    ),
    config(
        Strategy::Fast { step: 2 },
        [20, 16, 6],
        [21, 19],
        Effort::Fast,
    ),
    config(
        Strategy::Double { short: 16 },
        [21, 17, 5],
        [21, 20],
        Effort::Normal,
    ),
    config(
        Strategy::Double { short: 18 },
        [21, 18, 5],
        [21, 20],
        Effort::Normal,
    ),
    config(rows(4, 8, 0), [21, 19, 5], [21, 20], Effort::Normal),
    config(rows(4, 8, 1), [21, 19, 5], [21, 20], Effort::Normal),
    config(rows(4, 16, 1), [21, 20, 5], [21, 20], Effort::Normal),
    config(rows(4, 16, 2), [21, 20, 5], [21, 20], Effort::Normal),
    config(rows(4, 16, 2), [22, 21, 5], [22, 21], Effort::Normal),
    config(rows(5, 32, 2), [22, 22, 5], [22, 21], Effort::Best),
    config(rows(6, 64, 2), [22, 22, 5], [22, 21], Effort::Best),
    config(rows(6, 64, 2), [22, 23, 5], [22, 21], Effort::Best),
    config(pairs(21, [4, 16], 72), [22, 20, 5], [22, 21], Effort::Best),
    config(pairs(22, [4, 32], 96), [22, 20, 5], [22, 21], Effort::Best),
    config(pairs(22, [8, 48], 128), [22, 21, 5], [22, 22], Effort::Best),
];
