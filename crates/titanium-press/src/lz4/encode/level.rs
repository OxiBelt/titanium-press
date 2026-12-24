//! The compression levels.

/// An LZ4 compression level: 1 or 2.
///
/// Both take the first match that they find. They look for it in a table
/// with one position for each hash of five bytes. The sizes are those of the
/// 211.9 MB of the
/// [Silesia corpus](https://sun.aei.polsl.pl/~sdeor/index.php?page=silesia)
/// in independent blocks of 4 MiB.
///
/// | Level | Positions in the table | Size |
/// |---|---|---|
/// | 1 | 8,192 | 97.0 MB |
/// | 2 | 65,536 | 92.9 MB |
///
/// ```
/// use titanium_press::lz4::Level;
///
/// assert_eq!(Level::new(1), Some(Level::DEFAULT));
/// assert_eq!(Level::new(0), None);
/// assert_eq!(Level::BEST.get(), 2);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    /// Level 1: the fastest compression.
    pub const FASTEST: Self = Self(1);
    /// Level 1, as in the `lz4` tool.
    pub const DEFAULT: Self = Self(1);
    /// Level 2: the smallest output.
    pub const BEST: Self = Self(2);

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
