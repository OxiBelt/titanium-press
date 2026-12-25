//! Compression levels and the settings behind them.

use crate::trees::Limits;

/// An xz compression level, from 0 to 9.
///
/// Higher levels remember more of the data and search harder for matches:
/// they compress better, run slower and take more memory. A decoder needs
/// the dictionary only, whatever the level.
///
/// | Level | Dictionary | Parsing | Search     | Depth | Nice |
/// |-------|------------|---------|------------|-------|------|
/// | 0     | 256 KiB    | lazy    | hash chain | 4     | 128  |
/// | 1     | 1 MiB      | lazy    | hash chain | 8     | 128  |
/// | 2     | 2 MiB      | lazy    | hash chain | 24    | 273  |
/// | 3     | 4 MiB      | lazy    | hash chain | 48    | 273  |
/// | 4     | 4 MiB      | optimal | tree       | 24    | 16   |
/// | 5     | 8 MiB      | optimal | tree       | 32    | 32   |
/// | 6     | 8 MiB      | optimal | tree       | 48    | 64   |
/// | 7     | 16 MiB     | optimal | tree       | 48    | 64   |
/// | 8     | 32 MiB     | optimal | tree       | 48    | 64   |
/// | 9     | 64 MiB     | optimal | tree       | 48    | 64   |
///
/// A search looks at most at that many earlier positions, and a match of
/// the nice length is taken at once. These are the settings of the presets
/// of the `xz` program.
///
/// From level 4 on an encoder needs about 36 bytes of memory for each byte
/// of the dictionary, or of the input if that is smaller: about 400 MB at
/// level 6 and 2.4 GB at level 9. Data with very many matches can take a
/// fifth more.
///
/// ```
/// use titanium_press::xz::Level;
///
/// assert_eq!(Level::new(6), Some(Level::DEFAULT));
/// assert_eq!(Level::new(10), None);
/// assert_eq!(Level::default().get(), 6);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    /// Level 0: the fastest compression.
    pub const FASTEST: Self = Self(0);
    /// Level 6: the default balance of speed and size, as in `xz`.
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

    /// The settings of the level.
    pub(super) const fn settings(self) -> Settings {
        let (dictionary, search, depth, nice) = match self.0 {
            0 => (18, Search::Chain, 4, 128),
            1 => (20, Search::Chain, 8, 128),
            2 => (21, Search::Chain, 24, 273),
            3 => (22, Search::Chain, 48, 273),
            4 => (22, Search::Tree, 24, 16),
            5 => (23, Search::Tree, 32, 32),
            6 => (23, Search::Tree, 48, 64),
            7 => (24, Search::Tree, 48, 64),
            8 => (25, Search::Tree, 48, 64),
            _ => (26, Search::Tree, 48, 64),
        };
        let dictionary = if cfg!(fuzzing) { 12 } else { dictionary };
        Settings {
            dictionary: 1 << dictionary,
            search,
            depth,
            nice,
        }
    }
}

impl Default for Level {
    /// [`Level::DEFAULT`].
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// How matches are found, which also decides how they are chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Search {
    /// Hash chains, searched only where the lazy parser asks.
    Chain,
    /// Binary trees, searched at every position for the optimal parser.
    Tree,
}

/// The settings of a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    /// The dictionary size in bytes, at most 64 MiB: the finders pack a
    /// distance into 26 bits.
    pub(super) dictionary: u32,
    pub(super) search: Search,
    /// The most earlier positions that a search looks at.
    pub(super) depth: u32,
    /// The length of a match that is taken without looking further.
    pub(super) nice: usize,
}

impl Settings {
    /// The limits of the trees.
    pub(super) const fn limits(self) -> Limits {
        Limits {
            window: self.dictionary,
            depth: self.depth,
            nice: self.nice,
        }
    }
}

/// The largest nice length of the levels that use trees.
pub(super) const MAX_TREE_NICE: usize = 64;

#[cfg(test)]
mod tests {
    use super::super::matches::REACH;
    use super::*;

    #[test]
    fn the_settings_keep_within_their_limits() {
        for level in (0..=9).filter_map(Level::new) {
            let settings = level.settings();
            assert!((REACH..=1 << 26).contains(&settings.dictionary));
            if settings.search == Search::Tree {
                assert!(settings.nice <= MAX_TREE_NICE);
            }
        }
        assert!(Level::FASTEST < Level::DEFAULT && Level::DEFAULT < Level::BEST);
    }
}
