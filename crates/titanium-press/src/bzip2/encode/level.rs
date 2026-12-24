//! The size of the blocks.

/// A bzip2 level, from 1 to 9: the size of the blocks in units of 100 000
/// bytes.
///
/// Larger blocks compress better, as long as there is enough input to fill
/// them, and take more memory. The speed hardly differs.
///
/// ```
/// use titanium_press::bzip2::Level;
///
/// assert_eq!(Level::new(9), Some(Level::DEFAULT));
/// assert_eq!(Level::new(0), None);
/// assert_eq!(Level::default().get(), 9);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    /// Level 1: the smallest blocks, which take the least memory.
    pub const FASTEST: Self = Self(1);
    /// Level 9: the default, as in bzip2.
    pub const DEFAULT: Self = Self(9);
    /// Level 9: the largest blocks and so the smallest output.
    pub const BEST: Self = Self(9);

    /// The level `level`, or `None` if it is not from 1 to 9.
    #[must_use]
    pub const fn new(level: u8) -> Option<Self> {
        match level {
            1..=9 => Some(Self(level)),
            _ => None,
        }
    }

    /// The level as a number from 1 to 9.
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
