//! What copies are worth, and words of the static dictionary by that.
//!
//! The unit is about a thirtieth of a bit: a byte that a copy makes saves
//! the price of a literal, and a distance costs its bits.

use super::Input;
use crate::brotli::encode::level::Settings;
use crate::brotli::encode::parse::Copy;
use crate::brotli::encode::words::{self, Word};

/// What a byte of a copy is worth.
pub(super) const BYTE: i32 = 135;
/// What each bit of a distance costs.
pub(super) const BIT: i32 = 30;
/// A copy has to be worth more than this.
pub(super) const FLOOR: i32 = 100;
/// What a copy has to be worth more than one that starts a byte earlier.
pub(super) const MARGIN: i32 = 175;
/// What a copy with a short distance code is worth on top of its bytes.
pub(super) const SHORT: [i32; 16] = [
    15, -24, -28, -28, -24, -24, -32, -32, -34, -34, -26, -26, -36, -36, -30, -30,
];

/// What a copy of `len` bytes with any other distance is worth.
#[inline(always)]
pub(super) fn score(len: u32, distance: u32) -> i32 {
    BYTE * len as i32 - BIT * (distance | 1).ilog2() as i32
}

/// The search in the static dictionary, which stops when it finds too
/// little.
pub(super) struct Words {
    /// No search from here on.
    pub(super) end: u32,
    lookups: u32,
    found: u32,
}

impl Words {
    pub(super) fn new(settings: &Settings, input: Input<'_>) -> Self {
        // Within the first window of a stripe, the data starts with it.
        let end = if input.start < input.window {
            settings.words
        } else {
            0
        };
        Self {
            end: end.min(input.data.len() as u32),
            lookups: 0,
            found: 0,
        }
    }

    /// Replaces `best` with a better word that makes the bytes of `next`,
    /// if there is one. The first 8 of them are in `here`. The distances of
    /// the words start behind `far`.
    #[inline(always)]
    pub(super) fn search(&mut self, next: &[u8], here: u64, far: u32, best: &mut Copy) {
        let forms = words::forms(here);
        if forms == 0 || self.lookups / 128 > self.found {
            return;
        }
        self.lookups += 1;
        let worth = |word: Word| score(word.output, far + word.beyond);
        if let Some(word) = words::find(next, forms, best.score, worth) {
            self.found += 1;
            *best = Copy {
                len: word.output,
                word: word.copy,
                distance: far + word.beyond,
                score: worth(word),
            };
        }
    }
}
