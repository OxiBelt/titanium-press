//! Compression levels.

/// A Brotli compression level, from 0 to 11.
///
/// Higher levels search harder for matches and for a cheaper way to code
/// them: they compress better and run slower.
///
/// | Level | Parsing | Candidates | Window  | Stripe |
/// |-------|---------|------------|---------|--------|
/// | 0     | greedy  | 1          | 256 KiB | 16 MiB |
/// | 1     | greedy  | 1          | 256 KiB | 16 MiB |
/// | 2     | lazy    | 1          | 1 MiB   | 16 MiB |
/// | 3     | greedy  | 8          | 1 MiB   | 16 MiB |
/// | 4     | lazy    | 8          | 1 MiB   | 16 MiB |
/// | 5     | lazy    | 16         | 2 MiB   | 32 MiB |
/// | 6     | lazy    | 16         | 4 MiB   | 32 MiB |
/// | 7     | lazy    | 64         | 4 MiB   | 32 MiB |
/// | 8     | lazy    | 128        | 4 MiB   | 32 MiB |
/// | 9     | lazy    | 256        | 4 MiB   | 32 MiB |
/// | 10    | optimal | 48         | 16 MiB  | 64 MiB |
/// | 11    | optimal | 64         | 16 MiB  | 64 MiB |
///
/// A search looks at the candidates, the latest positions with the same
/// hash, and at some of the last distances. Levels 0 and 1 have only each
/// fourth or second position as a candidate. Greedy levels take the first
/// match or the best one at a position. Lazy levels take the match at the
/// next position instead if it is clearly better. Optimal levels choose the
/// commands of a whole segment of 1 MiB so that they take the fewest bits,
/// by the prices of the pass before. Words of the static dictionary count
/// from level 2 on, up to level 9 only near the start of a
/// [stripe](super::Encoder#stripes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    /// Level 0: the fastest compression.
    pub const FASTEST: Self = Self(0);
    /// Level 6: the default balance of speed and size.
    pub const DEFAULT: Self = Self(6);
    /// Level 11: the smallest output.
    pub const BEST: Self = Self(11);

    /// The level `level`, or `None` above 11.
    #[must_use]
    pub const fn new(level: u8) -> Option<Self> {
        if level <= 11 { Some(Self(level)) } else { None }
    }

    /// The level as a number from 0 to 11.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// How the level looks for copies.
    pub(super) fn settings(self) -> Settings {
        SETTINGS[usize::from(self.0).min(SETTINGS.len() - 1)]
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How a level finds copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Method {
    /// Takes the first copy found, with a table that has the latest
    /// position of each hash of `key` bytes, 5 or 6, among each `step`th
    /// position: 1, 2 or 4.
    Grid { key: usize, step: u32 },
    /// Compares the latest positions of a hash, at most `entries`, and may
    /// wait for a better copy: 8, 16, 64, 128 or 256.
    Lazy { entries: usize },
}

/// How a level looks for copies. What follows `words` is for
/// [`Method::Lazy`] only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    /// The binary logarithm of the size of the window, at most 22.
    pub(super) window_bits: u32,
    pub(super) method: Method,
    /// The binary logarithm of the number of hashes. Short streams have
    /// fewer.
    pub(super) row_bits: u32,
    /// Behind `1 << calm` literals in a row the search gets sparse.
    pub(super) calm: u32,
    /// How many bytes at the start of a stripe may come from the static
    /// dictionary, at most a window. Behind them the window mostly has better
    /// copies.
    pub(super) words: u32,
    /// How many short distance codes a search tries: 2, 4, 10 or 16.
    pub(super) recent: usize,
    /// How often a copy may wait for a better one at the next position.
    pub(super) lazy: u32,
    /// A copy of so many bytes ends the search and does not wait.
    pub(super) nice: u32,
}

const fn grid(
    window_bits: u32,
    key: usize,
    step: u32,
    row_bits: u32,
    calm: u32,
    words: u32,
) -> Settings {
    Settings {
        window_bits,
        method: Method::Grid { key, step },
        row_bits,
        calm,
        words,
        recent: 1,
        lazy: 0,
        nice: 0,
    }
}

const fn lazy(
    window_bits: u32,
    entries: usize,
    row_bits: u32,
    recent: usize,
    lazy: u32,
) -> Settings {
    Settings {
        window_bits,
        method: Method::Lazy { entries },
        row_bits,
        calm: 6,
        words: 1 << 18,
        recent,
        lazy,
        nice: 128,
    }
}

/// The settings of levels 0 to 9.
const SETTINGS: [Settings; 10] = [
    grid(18, 6, 4, 15, 5, 0),
    grid(18, 6, 2, 16, 6, 0),
    grid(20, 5, 1, 17, 6, 1 << 16),
    lazy(20, 8, 14, 2, 0),
    lazy(20, 8, 15, 2, 1),
    lazy(21, 16, 16, 2, 1),
    lazy(22, 16, 17, 4, 2),
    lazy(22, 64, 15, 10, 4),
    lazy(22, 128, 15, 10, 4),
    lazy(22, 256, 15, 16, 4),
];

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn levels_have_bounds() {
        for n in 0..=11 {
            assert_eq!(Level::new(n).map(Level::get), Some(n));
        }
        for n in 12..=u8::MAX {
            assert_eq!(Level::new(n), None);
        }
        assert_eq!(Level::FASTEST.get(), 0);
        assert_eq!(Level::DEFAULT.get(), 6);
        assert_eq!(Level::BEST.get(), 11);
        assert_eq!(Level::default(), Level::DEFAULT);
    }

    #[test]
    fn higher_levels_search_more() {
        let settings: Vec<_> = (0..=9).map(|n| Level(n).settings()).collect();
        let work = |s: &Settings| match s.method {
            Method::Grid { step, .. } => (0, 4 / step as usize, s.lazy),
            Method::Lazy { entries } => (1, entries, s.lazy),
        };
        for pair in settings.windows(2) {
            assert!(work(&pair[0]) < work(&pair[1]), "{pair:?}");
            assert!(pair[0].window_bits <= pair[1].window_bits);
        }
        assert!(settings.iter().all(|s| (10..=22).contains(&s.window_bits)));
    }
}
