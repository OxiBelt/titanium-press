//! The compression levels.

/// An LZ4 compression level, from 1 to 12, as the `lz4` tool numbers them.
///
/// Levels 1 and 2 take the first match that they find. They look for it in a
/// table with one position for each hash of five bytes, of 8,192 or 65,536
/// positions. The others compare several positions with the same hash of
/// four bytes, twice as many at each level: 2 at level 3 and 1,024 at level
/// 12. Then they find the best way to use matches that overlap.
///
/// The sizes are those of the 211.9 MB of the
/// [Silesia corpus](https://sun.aei.polsl.pl/~sdeor/index.php?page=silesia)
/// in independent blocks of 4 MiB:
///
/// | Level | Size | | Level | Size |
/// |---|---|---|---|---|
/// | 1 | 97.0 MB | | 5 | 78.6 MB |
/// | 2 | 92.9 MB | | 6 | 78.0 MB |
/// | 3 | 81.2 MB | | 9 | 77.5 MB |
/// | 4 | 79.5 MB | | 12 | 77.5 MB |
///
/// ```
/// use titanium_press::lz4::Level;
///
/// assert_eq!(Level::new(1), Some(Level::DEFAULT));
/// assert_eq!(Level::new(0), None);
/// assert_eq!(Level::BEST.get(), 12);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    /// Level 1: the fastest compression.
    pub const FASTEST: Self = Self(1);
    /// Level 1, as in the `lz4` tool.
    pub const DEFAULT: Self = Self(1);
    /// Level 12: the smallest output.
    pub const BEST: Self = Self(12);

    /// The level `level`, or `None` if there is none with this number.
    #[must_use]
    pub const fn new(level: u8) -> Option<Self> {
        if level >= Self::FASTEST.0 && level <= Self::BEST.0 {
            Some(Self(level))
        } else {
            None
        }
    }

    /// The level as a number.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::DEFAULT
    }
}
