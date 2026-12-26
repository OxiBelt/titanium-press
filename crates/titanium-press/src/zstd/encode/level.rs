//! Compression levels and the settings behind them.

use super::Effort;
use super::forest::TEXT;
use super::pairs::Depths;
use crate::zstd::frame::{BLOCK_MAX, Frame};

/// A Zstandard compression level: from 1 to 22, or below 0.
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
/// | 16, 17 | binary trees with up to 24 or 32 candidates, and the same choice | 4 MiB, 8 MiB |
/// | 18, 19 | the same with 32 or 64 candidates, and once more with better estimates | 8 MiB |
/// | 20 to 22 | the same with 64 candidates | 32, 64 and 128 MiB |
///
/// From level 16 on, an encoder needs about 30 times the memory of the
/// window, or of the input if that is shorter, and 150 MiB more: about 300 MiB
/// at level 16, 400 MiB at level 19, 1.2 GiB at level 20 and up to 4 GiB at
/// level 22. Data with very many matches, such as those of two symbols, can
/// take another 100 MiB. A decoder needs a little more than the window. Some
/// refuse one of more than 8 MiB unless they are told to take it, like the
/// `zstd` program one of more than 128 MiB.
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
    /// Level 22: the smallest output. It takes up to 4 GiB of memory for a
    /// large input, see [`Level`].
    pub const BEST: Self = Self(22);

    /// The level `level`, or `None` if it is 0, over 22 or below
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
            // And so that they do not take their time for empty tables.
            config.table = config.table.min(14);
            if let Strategy::Pairs { long, .. } = &mut config.strategy {
                *long = 14;
            }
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
        rounds: Rounds,
        /// The settings for a short input.
        short: Trees,
    },
    /// Binary trees, and the same parse.
    Trees(Trees),
}

/// The settings for binary trees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Trees {
    /// The most candidates of a search.
    pub(super) depth: u32,
    pub(super) rounds: Rounds,
}

/// How much work the parser of the higher levels does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rounds {
    /// A match of this length is taken without looking further.
    pub(super) nice: u32,
    /// Whether to make a second draft with other prices.
    pub(super) guess: bool,
    /// How often each block is parsed after the drafts.
    pub(super) repeats: u32,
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

/// Up to so much input, some levels have other settings, like those of the
/// reference implementation. The ones below 0 use hashes of 5 bytes, which
/// find more matches and take more time. Levels 13 to 15 use trees, which do
/// not take more time than rows then, and the levels above parse it more
/// often. No segment is shorter.
const SHORT_LEN: usize = if cfg!(any(test, fuzzing)) {
    1 << 13
} else {
    1 << 18
};

impl Config {
    /// The most input that the encoder takes at once: a block, or a segment
    /// for those that find out themselves where blocks should end.
    pub(super) const fn part(&self) -> usize {
        match self.strategy {
            Strategy::Trees(_) => self.segment,
            _ => BLOCK_MAX,
        }
    }

    /// How much of the input behind a part the encoder looks at. That does
    /// not change what a decoder needs.
    pub(super) const fn lookahead(&self) -> usize {
        match self.strategy {
            Strategy::Trees(_) => TEXT,
            _ => 0,
        }
    }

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
    /// it would not fill them, and more for a short input.
    pub(crate) fn for_len(mut self, len: usize) -> Self {
        let log = (len.max(1) - 1).checked_ilog2().unwrap_or(0) + 1;
        if len <= SHORT_LEN {
            match &mut self.strategy {
                Strategy::Fast { .. } if self.effort == Effort::Least => self.bytes = 5,
                Strategy::Pairs { short, .. } => self.strategy = Strategy::Trees(*short),
                Strategy::Trees(Trees { rounds, .. }) => {
                    rounds.guess = true;
                    rounds.repeats = rounds.repeats.max(1);
                }
                _ => (),
            }
        }
        self.table = self.table.min((log + 1).max(10));
        match &mut self.strategy {
            Strategy::Double { short } => *short = (*short).min(log.max(10)),
            Strategy::Pairs { long, .. } => *long = (*long).min(log + 1),
            Strategy::Trees(_) => self.table = self.table.min(log.max(10)),
            _ => (),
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

const fn rounds(nice: u32, guess: bool, repeats: u32) -> Rounds {
    Rounds {
        nice,
        guess,
        repeats,
    }
}

const fn trees(depth: u32, rounds: Rounds) -> Strategy {
    Strategy::Trees(Trees { depth, rounds })
}

const fn rows(row: u32, depth: u32, lazy: u32) -> Strategy {
    Strategy::Rows { row, depth, lazy }
}

/// The settings of levels 1 to 22. Those of the match finders up to level 12
/// are like the ones of the reference implementation for a large input, and
/// so are all windows. The others are what makes a smaller output than there
/// in up to twice the time, as measured with the Silesia corpus. After the
/// strategy come the logarithms of the window and of the table, the bytes of
/// the hash, and the logarithms of the segment and of its history.
const CONFIGS: [Config; 22] = [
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
    config(
        Strategy::Pairs {
            long: 21,
            depths: Depths { short: 4, long: 16 },
            rounds: rounds(72, false, 0),
            short: Trees {
                depth: 16,
                rounds: rounds(48, false, 0),
            },
        },
        [22, 20, 5],
        [22, 21],
        Effort::Best,
    ),
    config(
        Strategy::Pairs {
            long: 22,
            depths: Depths { short: 4, long: 32 },
            rounds: rounds(96, false, 0),
            short: Trees {
                depth: 16,
                rounds: rounds(64, false, 1),
            },
        },
        [22, 20, 5],
        [22, 21],
        Effort::Best,
    ),
    config(
        Strategy::Pairs {
            long: 22,
            depths: Depths { short: 8, long: 48 },
            rounds: rounds(128, false, 0),
            short: Trees {
                depth: 24,
                rounds: rounds(96, true, 1),
            },
        },
        [22, 21, 5],
        [22, 22],
        Effort::Best,
    ),
    config(
        trees(24, rounds(64, false, 0)),
        [22, 22, 4],
        [20, 22],
        Effort::Best,
    ),
    config(
        trees(32, rounds(64, false, 0)),
        [23, 23, 4],
        [20, 23],
        Effort::Best,
    ),
    config(
        trees(32, rounds(96, false, 1)),
        [23, 23, 4],
        [20, 23],
        Effort::Best,
    ),
    config(
        trees(64, rounds(192, true, 1)),
        [23, 23, 4],
        [20, 23],
        Effort::Best,
    ),
    config(
        trees(64, rounds(256, true, 1)),
        [25, 25, 4],
        [21, 25],
        Effort::Best,
    ),
    config(
        trees(64, rounds(256, true, 1)),
        [26, 26, 4],
        [21, 26],
        Effort::Best,
    ),
    config(
        trees(64, rounds(256, true, 1)),
        [27, 27, 4],
        [21, 27],
        Effort::Best,
    ),
];
