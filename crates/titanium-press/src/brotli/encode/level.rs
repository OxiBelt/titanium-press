//! Compression levels.

/// A Brotli compression level, from 0 to 11.
///
/// Higher levels search harder for matches and for a cheaper way to code
/// them: they compress better and run slower.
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
}

impl Default for Level {
    fn default() -> Self {
        Self::DEFAULT
    }
}
