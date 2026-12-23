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

/// How a level looks for copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) window_bits: u32,
    /// The entries of a row: 12, 24 or 48.
    pub(super) entries: usize,
    /// The binary logarithm of the most rows.
    pub(super) row_bits: u32,
    /// How many short distance codes a search tries.
    pub(super) recent: usize,
    /// How often a copy may wait for a better one at the next position.
    pub(super) lazy: u32,
    pub(super) nice: u32,
    pub(super) calm: u32,
    pub(super) byte: i32,
    pub(super) bit: i32,
    pub(super) margin: i32,
    pub(super) floor: i32,
    pub(super) short: [i32; 16],
}

const SHORT: [i32; 16] = [
    15, -24, -28, -28, -24, -24, -32, -32, -34, -34, -26, -26, -36, -36, -30, -30,
];

const BASE: Settings = Settings {
    window_bits: 22,
    entries: 16,
    row_bits: 15,
    recent: 4,
    lazy: 4,
    nice: 128,
    calm: 64,
    byte: 135,
    bit: 30,
    margin: 175,
    floor: 100,
    short: SHORT,
};

/// The settings of levels 0 to 9.
const SETTINGS: [Settings; 10] = [
    BASE,
    BASE,
    BASE,
    BASE,
    BASE,
    BASE,
    Settings {
        entries: 32,
        ..BASE
    },
    Settings {
        entries: 64,
        recent: 10,
        ..BASE
    },
    Settings {
        entries: 64,
        row_bits: 16,
        recent: 16,
        ..BASE
    },
    Settings {
        entries: 64,
        row_bits: 17,
        recent: 16,
        nice: 512,
        ..BASE
    },
];
