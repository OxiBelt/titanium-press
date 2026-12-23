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

/// How a level finds copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Method {
    /// Takes the first copy found, with a table that has the latest
    /// position of each hash of `key` bytes, 5 or 6, among each `step`th
    /// position: 1, 2 or 4.
    Grid { key: usize, step: u32 },
    /// Compares the latest positions of a hash, at most `entries`, and may
    /// wait for a better copy: 8, 16, 32 or 64.
    Lazy { entries: usize },
}

/// How a level looks for copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) window_bits: u32,
    pub(super) method: Method,
    /// The binary logarithm of the most rows.
    pub(super) row_bits: u32,
    /// How many short distance codes a search tries.
    pub(super) recent: usize,
    /// How often a copy may wait for a better one at the next position.
    pub(super) lazy: u32,
    pub(super) nice: u32,
    pub(super) calm: u32,
    pub(super) words: u32,
    pub(super) byte: i32,
    pub(super) inverse: u32,
    pub(super) bit: i32,
    pub(super) margin: i32,
    pub(super) floor: i32,
    pub(super) short: [i32; 16],
}

impl Settings {
    /// What a copy of `len` bytes is worth.
    #[inline(always)]
    pub(super) fn score(&self, len: u32, distance: u32) -> i32 {
        self.byte * len as i32 - self.bit * (distance | 1).ilog2() as i32
    }
}

const SHORT: [i32; 16] = [
    15, -24, -28, -28, -24, -24, -32, -32, -34, -34, -26, -26, -36, -36, -30, -30,
];

const BASE: Settings = Settings {
    window_bits: 22,
    method: Method::Lazy { entries: 16 },
    row_bits: 15,
    recent: 4,
    lazy: 4,
    nice: 128,
    calm: 64,
    words: 1 << 18,
    byte: 135,
    inverse: (1 << 20) / 135,
    bit: 30,
    margin: 175,
    floor: 100,
    short: SHORT,
};

/// The settings of levels 0 to 9.
const SETTINGS: [Settings; 10] = [
    Settings {
        window_bits: 18,
        method: Method::Grid { key: 6, step: 4 },
        row_bits: 15,
        calm: 5,
        ..BASE
    },
    Settings {
        window_bits: 18,
        method: Method::Grid { key: 6, step: 2 },
        row_bits: 16,
        calm: 6,
        ..BASE
    },
    Settings {
        window_bits: 20,
        method: Method::Grid { key: 5, step: 1 },
        row_bits: 16,
        calm: 6,
        ..BASE
    },
    Settings {
        window_bits: 20,
        method: Method::Lazy { entries: 8 },
        recent: 2,
        lazy: 0,
        row_bits: 14,
        ..BASE
    },
    Settings {
        window_bits: 20,
        method: Method::Lazy { entries: 8 },
        recent: 2,
        lazy: 1,
        row_bits: 15,
        ..BASE
    },
    Settings {
        window_bits: 21,
        method: Method::Lazy { entries: 16 },
        recent: 2,
        lazy: 1,
        row_bits: 15,
        ..BASE
    },
    Settings {
        window_bits: 21,
        method: Method::Lazy { entries: 32 },
        recent: 4,
        lazy: 2,
        row_bits: 15,
        ..BASE
    },
    Settings {
        method: Method::Lazy { entries: 64 },
        recent: 10,
        row_bits: 15,
        ..BASE
    },
    Settings {
        method: Method::Lazy { entries: 64 },
        recent: 16,
        row_bits: 16,
        ..BASE
    },
    Settings {
        method: Method::Lazy { entries: 64 },
        recent: 16,
        row_bits: 17,
        nice: 512,
        ..BASE
    },
];
