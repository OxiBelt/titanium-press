//! Compression levels and the match finder settings behind them.

/// A DEFLATE compression level, from 0 to 9.
///
/// Higher levels search harder for matches: they compress better and run
/// slower.
///
/// | Level | Parsing | Candidates | Nice |
/// |-------|---------|------------|------|
/// | 0     | stored blocks only, no compression | - | - |
/// | 1     | greedy  | 2          | 32   |
/// | 2     | greedy  | 8          | 16   |
/// | 3     | greedy  | 16         | 32   |
/// | 4     | lazy    | 8          | 24   |
/// | 5     | lazy    | 16         | 48   |
/// | 6     | lazy    | 40         | 258  |
/// | 7     | lazy    | 96         | 258  |
/// | 8     | lazy    | 256        | 258  |
/// | 9     | lazy    | 512        | 258  |
///
/// A search examines at most that many candidates and stops at a match
/// of the nice length. Level 1 keeps the two latest positions of each
/// 4-byte hash and takes matches of 4 bytes or more. The other levels
/// normally follow 4-byte chains and also find 3-byte matches up to
/// 8192 bytes back. On small alphabets they use an 8-byte key. A
/// deep search can switch to a key within the required prefix.
/// Greedy levels take the longest match found at a
/// position. Lazy levels then search at the next position as well, among
/// half as many candidates, and take the match there instead when it is
/// longer, or as long and much nearer.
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
pub(super) enum Strategy {
    /// Stored blocks only.
    Stored,
    /// The level 1 parser, with its own settings.
    Fast,
    /// Take the longest match found at each position.
    Greedy,
    /// Defer a match by one position when the next one is better.
    Lazy,
}

/// The match finder settings of a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Config {
    pub(super) strategy: Strategy,
    /// The most candidates examined per search.
    pub(super) depth: u32,
    /// Stop searching at a match this long.
    pub(super) nice: usize,
}

const fn config(strategy: Strategy, depth: u32, nice: usize) -> Config {
    Config {
        strategy,
        depth,
        nice,
    }
}

/// The settings of levels 0 to 9.
const CONFIGS: [Config; 10] = [
    config(Strategy::Stored, 0, 0),
    config(Strategy::Fast, 0, 0),
    config(Strategy::Greedy, 8, 16),
    config(Strategy::Greedy, 16, 32),
    config(Strategy::Lazy, 8, 24),
    config(Strategy::Lazy, 16, 48),
    config(Strategy::Lazy, 40, 258),
    config(Strategy::Lazy, 96, 258),
    config(Strategy::Lazy, 256, 258),
    config(Strategy::Lazy, 512, 258),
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
        let strategy = |n| Level::new(n).map(|level| level.config().strategy);
        assert_eq!(strategy(0), Some(Strategy::Stored));
        assert_eq!(strategy(1), Some(Strategy::Fast));
        for n in 2..=3 {
            assert_eq!(strategy(n), Some(Strategy::Greedy));
        }
        for n in 4..=9 {
            assert_eq!(strategy(n), Some(Strategy::Lazy));
        }
        // A level searches at least as hard as the one below it, except
        // that the first lazy level makes up for its second search.
        for (n, pair) in CONFIGS[2..].windows(2).enumerate() {
            assert!(pair[0].depth <= pair[1].depth || n == 1);
            assert!(pair[0].nice <= pair[1].nice || n == 1);
        }
        for c in &CONFIGS[2..] {
            assert!((3..=258).contains(&c.nice));
            // A search follows whole links, of four candidates each.
            assert!(c.depth >= 4 && c.depth % 4 == 0);
        }
    }
}
