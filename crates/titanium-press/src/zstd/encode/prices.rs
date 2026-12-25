//! What literals and sequences cost, as the optimal parser sees it.
//!
//! How many bits a literal or a code takes follows from how often it occurs
//! in the block, which is known only when the block is parsed. So the parser
//! gets its prices from [`Stats`] of an earlier parse, of the same data or
//! of the data before.

use super::Sequence;
use super::fse::SYMBOLS;
use super::matches::Token;
use super::sequences::{EXTRA_BITS, codes, log2 as whole_log2};
use crate::zstd::codes::{LL_DEFAULT, MIN_MATCH, ML_DEFAULT, OF_DEFAULT};

/// Prices are in units of `1 / UNIT` bits.
pub(super) const UNIT: u32 = 256;

/// The price of a literal that did not occur. Its code would have 11 bits at
/// the most.
const NEW_LITERAL: u32 = 11 * UNIT + UNIT / 2;
/// The price of a code that did not occur, without its extra bits.
const NEW_CODE: u32 = 10 * UNIT;
/// The least price of a literal. A Huffman code has at least one bit, but a
/// smaller price is right if the literals become a single repeated byte.
const LEAST_LITERAL: u32 = UNIT / 2;
/// The least price of a code.
const LEAST_CODE: u32 = UNIT / 32;

/// Match lengths below this have their prices in a table.
pub(super) const TABLE_LENS: usize = 1 << 10;

/// The fractions of logarithms, for the 10 bits after the first one.
static FRACTIONS: [u16; 1 << 10] = {
    let mut table = [0; 1 << 10];
    let mut i = 0;
    while i < table.len() {
        // The middle of the range, from 1 to 2, in units of `1 / (1 << 31)`.
        // Each squaring gives one more bit of its logarithm.
        let mut mantissa = ((1024 + i as u64) << 21) + (1 << 20);
        let mut log = 0;
        let mut bit = 0;
        while bit < 10 {
            mantissa = (mantissa * mantissa) >> 31;
            let two = (mantissa >> 32) as u32;
            mantissa >>= two;
            log = log << 1 | two;
            bit += 1;
        }
        table[i] = ((log + 2) >> 2) as u16;
        i += 1;
    }
    table
};

/// The binary logarithm of `x`, which is not 0, in units of `1 / UNIT`.
#[inline(always)]
pub(super) fn log2(x: u32) -> u32 {
    let whole = whole_log2(x);
    let mantissa = (x << (31 - whole)) >> 21;
    whole * UNIT + u32::from(FRACTIONS[mantissa as usize % (1 << 10)])
}

/// How often each literal and each code occurs in a parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stats {
    pub(super) literals: [u32; 256],
    /// The codes of the literal lengths, the offsets and the match lengths.
    pub(super) codes: [[u32; SYMBOLS]; 3],
}

impl Stats {
    /// So many literals and sequences are enough to go by.
    const ENOUGH: u32 = 1 << 15;

    pub(super) const EMPTY: Self = Self {
        literals: [0; 256],
        codes: [[0; SYMBOLS]; 3],
    };

    /// A guess for `block`, without any parse of it: every byte as a literal,
    /// and codes that occur as in the predefined tables.
    pub(super) fn guess(block: &[u8]) -> Self {
        let mut stats = Self::EMPTY;
        for &literal in block {
            stats.literals[usize::from(literal)] += 1;
        }
        let [ll, of, ml] = &mut stats.codes;
        for (counts, cells) in [(ll, &LL_DEFAULT[..]), (of, &OF_DEFAULT), (ml, &ML_DEFAULT)] {
            for (count, cells) in counts.iter_mut().zip(cells) {
                *count = u32::from(cells.unsigned_abs());
            }
        }
        stats
    }

    /// Counts what a token stands for, whose literals start at `at`.
    #[inline(always)]
    pub(super) fn count(&mut self, data: &[u8], at: usize, token: &Token) {
        for &literal in &data[at..at + token.literals as usize] {
            self.literals[usize::from(literal)] += 1;
        }
        if token.len > 0 {
            for (counts, code) in self.codes.iter_mut().zip(codes(&token.sequence())) {
                counts[usize::from(code) % SYMBOLS] += 1;
            }
        }
    }

    /// The number of literals and sequences.
    fn symbols(&self) -> u32 {
        self.literals.iter().sum::<u32>() + self.codes[0].iter().sum::<u32>()
    }

    /// These, or together with a part of the ones `before` if they are few,
    /// as good prices need many.
    pub(super) fn after(mut self, before: Self) -> Self {
        let room = Self::ENOUGH.saturating_sub(self.symbols());
        if let Some(times) = before.symbols().checked_div(room) {
            // Halved as often as it takes to fit.
            let shift = u32::BITS - times.leading_zeros();
            let codes = self.codes.iter_mut().flatten();
            let counts = self.literals.iter_mut().chain(codes);
            let codes = before.codes.iter().flatten();
            for (count, before) in counts.zip(before.literals.iter().chain(codes)) {
                *count += before >> shift;
            }
        }
        self
    }

    /// About the bits that a block with these statistics takes, in units of
    /// `1 / UNIT`.
    pub(super) fn price(&self) -> u64 {
        let mut sum = entropy(&self.literals);
        for (counts, extra) in self.codes.iter().zip(&EXTRA_BITS) {
            let extra = counts.iter().zip(extra);
            let extra: u64 = extra
                .map(|(&n, &bits)| u64::from(n) * u64::from(bits))
                .sum();
            sum += entropy(counts) + extra * u64::from(UNIT);
        }
        sum
    }
}

/// The price of what is left over when a new code or table describes a
/// symbol that occurs, in units of `1 / UNIT`.
const DESCRIBED: u64 = 5 * UNIT as u64;

/// About the bits of the symbols counted in `counts` and of the description
/// of their code, in units of `1 / UNIT`.
#[inline(always)]
pub(super) fn entropy(counts: &[u32]) -> u64 {
    let (mut total, mut used, mut sum) = (0, 0, 0);
    for &count in counts {
        // The logarithm of 0 counts as 0 here.
        total += count;
        used += u64::from(count != 0);
        sum += u64::from(count) * u64::from(log2(count | u32::from(count == 0)));
    }
    if total == 0 {
        return 0;
    }
    u64::from(total) * u64::from(log2(total)) - sum + used * DESCRIBED
}

/// The prices of everything that a parse can have.
#[derive(Clone, Debug)]
pub(super) struct Prices {
    pub(super) literals: [u32; 256],
    /// Of the literal lengths below 64, and of the codes of all others.
    runs: [u32; 64],
    run_codes: [u32; SYMBOLS],
    /// Of an offset, by the logarithm of the value that stands for it.
    pub(super) offsets: [u32; 32],
    /// Of the match lengths from 0 on, and of the codes of all others.
    pub(super) lens: [u32; TABLE_LENS],
    len_codes: [u32; SYMBOLS],
}

/// Turns counts into prices.
fn set(prices: &mut [u32], counts: &[u32], least: u32, new: u32) {
    let total = log2(counts.iter().sum::<u32>().max(1));
    for (price, &count) in prices.iter_mut().zip(counts) {
        *price = match count {
            0 => new,
            _ => (total - log2(count).min(total)).clamp(least, new),
        };
    }
}

impl Prices {
    pub(super) const EMPTY: Self = Self {
        literals: [0; 256],
        runs: [0; 64],
        run_codes: [0; SYMBOLS],
        offsets: [0; 32],
        lens: [0; TABLE_LENS],
        len_codes: [0; SYMBOLS],
    };

    /// Turns these into the prices with which a block with `stats` takes the
    /// fewest bits.
    pub(super) fn set(&mut self, stats: &Stats) {
        set(
            &mut self.literals,
            &stats.literals,
            LEAST_LITERAL,
            NEW_LITERAL,
        );
        let [ll, of, ml] = &stats.codes;
        set(&mut self.run_codes, ll, LEAST_CODE, NEW_CODE);
        set(&mut self.offsets, of, LEAST_CODE, NEW_CODE);
        set(&mut self.len_codes, ml, LEAST_CODE, NEW_CODE);
        let [ll, of, ml] = &EXTRA_BITS;
        for (prices, extra) in [
            (&mut self.run_codes[..], ll),
            (&mut self.offsets, of),
            (&mut self.len_codes, ml),
        ] {
            for (price, &bits) in prices.iter_mut().zip(extra) {
                *price += u32::from(bits) * UNIT;
            }
        }
        for (run, price) in (0..).zip(&mut self.runs) {
            *price = self.run_codes[code(run, MIN_MATCH)[0]];
        }
        for (len, price) in (MIN_MATCH..).zip(&mut self.lens[MIN_MATCH as usize..]) {
            *price = self.len_codes[code(0, len)[2]];
        }
    }

    /// The price of the length of a run of literals before a match.
    #[inline(always)]
    pub(super) fn run(&self, run: u32) -> u32 {
        match self.runs.get(run as usize) {
            Some(price) => *price,
            None => self.run_codes[code(run, MIN_MATCH)[0]],
        }
    }

    /// The price of a match length.
    #[inline(always)]
    pub(super) fn len(&self, len: u32) -> u32 {
        match self.lens.get(len as usize) {
            Some(price) => *price,
            None => self.len_codes[code(0, len)[2]],
        }
    }

    /// The price of an offset, given the value that stands for it.
    #[inline(always)]
    pub(super) fn offset(&self, value: u32) -> u32 {
        self.offsets[whole_log2(value) as usize % 32]
    }
}

/// The codes of a sequence with these lengths.
#[inline(always)]
fn code(literals: u32, match_len: u32) -> [usize; 3] {
    let sequence = Sequence {
        literals,
        offset_value: 1,
        match_len,
    };
    codes(&sequence).map(|code| usize::from(code) % SYMBOLS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logarithms_are_close() {
        for x in (1..5000).chain([65_535, 65_536, 1_000_000, u32::MAX]) {
            let exact = f64::from(x).log2() * f64::from(UNIT);
            let error = f64::from(log2(x)) - exact;
            assert!(error.abs() < 1.0, "{x}: {error}");
        }
        assert_eq!([1, 2, 1024, 1 << 31].map(log2), [0, 256, 2560, 31 * 256]);
    }

    #[test]
    fn what_occurs_often_is_cheap() {
        let mut stats = Stats::guess(b"aaaaaaaaaaaaaaaabbbbc");
        let mut prices = Prices::EMPTY;
        prices.set(&stats);
        let [a, b, c, d] = b"abcd".map(|byte| prices.literals[usize::from(byte)]);
        assert!(a < b && b < c && c < d && d == NEW_LITERAL, "{prices:?}");
        // The predefined tables have fewer cells for long lengths.
        assert!(prices.len(3) < prices.len(60) && prices.len(60) < prices.len(70_000));
        assert!(prices.run(0) < prices.run(50) && prices.run(50) < prices.run(70_000));
        assert!(prices.offset(16) < prices.offset(1 << 20));
        // The table and the codes have the same prices.
        for len in [3, 34, 35, 130, 131, 258, 259] {
            assert_eq!(prices.lens[len as usize], prices.len_codes[code(0, len)[2]]);
        }

        let token = Token {
            literals: 2,
            offset: 9,
            offset_value: 12,
            len: 50,
        };
        let before = stats.clone();
        stats.count(b"_bc", 1, &token);
        assert_eq!(stats.symbols(), before.symbols() + 3);
        stats = Stats::EMPTY;
        prices.set(&stats);
        assert!(prices.literals.iter().all(|&price| price == NEW_LITERAL));
    }

    #[test]
    fn few_statistics_keep_some_of_those_before() {
        let block = |byte: u8, count: u32| {
            let mut stats = Stats::EMPTY;
            stats.literals[usize::from(byte)] = count;
            stats
        };
        let of = |before: u32, new: u32| {
            let stats = block(1, new).after(block(0, before));
            assert_eq!(stats.literals[1], new);
            stats.literals[0]
        };
        assert_eq!(of(100, 100), 100);
        assert_eq!(of(100, Stats::ENOUGH), 0);
        assert_eq!(of(100, 200_000), 0);
        assert_eq!(of(Stats::ENOUGH, 1), Stats::ENOUGH / 2);
        assert_eq!(of(200_000, 1), 200_000 / 8);
        assert_eq!(of(0, 1), 0);
        for (before, new) in [(40_000, 20_000), (131_072, 32_767), (33_000, 1)] {
            assert!(of(before, new) + new <= Stats::ENOUGH, "{before} {new}");
        }
    }
}
