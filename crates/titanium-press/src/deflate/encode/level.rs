//! Compression levels and the match finder settings behind them.

/// A DEFLATE compression level, from 0 to 9.
///
/// Higher levels search harder for matches: they compress better and run
/// slower. The settings of levels 2 to 9 follow zlib's, so they compress
/// about as well as the same zlib level.
///
/// | Level | Parsing | Chain depth | Lazy / insert limit | Good | Nice |
/// |-------|---------|-------------|---------------------|------|------|
/// | 0     | stored blocks only, no compression | - | - | - | - |
/// | 1     | greedy, with a table of two candidates per hash | 2 | - | - | 32 |
/// | 2     | greedy  | 8           | 5                   | 4    | 16   |
/// | 3     | greedy  | 32          | 6                   | 4    | 32   |
/// | 4     | lazy    | 16          | 4                   | 4    | 16   |
/// | 5     | lazy    | 32          | 16                  | 8    | 32   |
/// | 6     | lazy    | 128         | 16                  | 8    | 128  |
/// | 7     | lazy    | 256         | 32                  | 8    | 128  |
/// | 8     | lazy    | 1024        | 128                 | 32   | 258  |
/// | 9     | lazy    | 4096        | 258                 | 32   | 258  |
///
/// Level 1 keeps the two latest positions of each 4-byte hash, takes
/// matches of 4 bytes or more and stops searching at 32 bytes. At the
/// other levels,
/// the chain depth bounds the candidates examined per position (a quarter
/// of it once a match of the good length is in hand), and the search stops
/// at a match of the nice length. Greedy levels insert the positions
/// inside a match into the hash chains only up to the insert limit; lazy
/// levels look for a longer match at the next position only while the
/// current one is shorter than the lazy limit. The hash chains cover 4
/// bytes; lazy levels also look for 3-byte matches at most 4096 bytes
/// back. Levels 6 to 9 switch to the hash chain of another offset within
/// the best match so far when it skips more candidates, and once they
/// find a match of the good length that ends before the current
/// position, they examine at most an eighth of the chain depth more.
///
/// ```
/// use titanium_press::deflate::Level;
///
/// assert_eq!(Level::new(6), Some(Level::DEFAULT));
/// assert_eq!(Level::new(10), None);
/// assert_eq!(Level::default().get(), 6);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    /// Level 0: stored blocks, no compression.
    pub const NONE: Self = Self(0);
    /// Level 1: the fastest compression.
    pub const FASTEST: Self = Self(1);
    /// Level 6: the default balance of speed and size, as in zlib.
    pub const DEFAULT: Self = Self(6);
    /// Level 9: the smallest output.
    pub const BEST: Self = Self(9);

    /// The level `level`, or `None` above 9.
    #[must_use]
    pub const fn new(level: u8) -> Option<Self> {
        if level <= 9 { Some(Self(level)) } else { None }
    }

    /// The level as a number from 0 to 9.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// The match finder settings of the level.
    pub(super) fn config(self) -> Config {
        CONFIGS
            .get(usize::from(self.0))
            .copied()
            .unwrap_or(CONFIGS[6])
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How a level parses its input into literals and matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Parser {
    /// Stored blocks only.
    Stored,
    /// The level 1 parser, with its own settings.
    Fast,
    /// Take the longest match found at each position.
    Greedy,
    /// Defer a match by one position when the next one is longer.
    Lazy,
}

/// The match finder settings of a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Config {
    pub(super) parser: Parser,
    /// Divide the chain depth by four once a match this long is found.
    pub(super) good: usize,
    /// Lazy parsing: do not look for a better match once the current one
    /// is this long. Greedy parsing: insert the positions inside a match
    /// into the hash chains only when it is at most this long.
    pub(super) lazy: usize,
    /// Stop searching at a match this long.
    pub(super) nice: usize,
    /// The most candidates examined per search.
    pub(super) chain: usize,
}

const fn config(parser: Parser, good: usize, lazy: usize, nice: usize, chain: usize) -> Config {
    Config {
        parser,
        good,
        lazy,
        nice,
        chain,
    }
}

/// The settings of levels 0 to 9: zlib's configuration table.
const CONFIGS: [Config; 10] = [
    config(Parser::Stored, 0, 0, 0, 0),
    config(Parser::Fast, 0, 0, 0, 0),
    config(Parser::Greedy, 4, 5, 16, 8),
    config(Parser::Greedy, 4, 6, 32, 32),
    config(Parser::Lazy, 4, 4, 16, 16),
    config(Parser::Lazy, 8, 16, 32, 32),
    config(Parser::Lazy, 8, 16, 128, 128),
    config(Parser::Lazy, 8, 32, 128, 256),
    config(Parser::Lazy, 32, 128, 258, 1024),
    config(Parser::Lazy, 32, 258, 258, 4096),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds() {
        for n in 0..=9 {
            assert_eq!(Level::new(n).map(Level::get), Some(n));
        }
        for n in 10..=u8::MAX {
            assert_eq!(Level::new(n), None);
        }
        assert_eq!(Level::NONE.get(), 0);
        assert_eq!(Level::FASTEST.get(), 1);
        assert_eq!(Level::DEFAULT.get(), 6);
        assert_eq!(Level::BEST.get(), 9);
        assert_eq!(Level::default(), Level::DEFAULT);
        assert!(Level::FASTEST < Level::BEST);
    }

    #[test]
    fn configs() {
        assert_eq!(Level::NONE.config().parser, Parser::Stored);
        assert_eq!(Level::FASTEST.config().parser, Parser::Fast);
        for n in 2..=3 {
            let level = Level::new(n).map(Level::config);
            assert_eq!(level.map(|c| c.parser), Some(Parser::Greedy));
        }
        for n in 4..=9 {
            let level = Level::new(n).map(Level::config);
            assert_eq!(level.map(|c| c.parser), Some(Parser::Lazy));
        }
        for pair in CONFIGS[4..].windows(2) {
            assert!(pair[0].chain <= pair[1].chain);
            assert!(pair[0].nice <= pair[1].nice);
        }
        for c in &CONFIGS[2..] {
            assert!((3..=258).contains(&c.nice));
            assert!(c.chain >= 1);
        }
    }
}
