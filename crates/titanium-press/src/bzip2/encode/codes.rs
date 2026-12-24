//! The Huffman tables of a block and the table for each group of symbols.
//!
//! A block has two to six tables, and each group of 50 symbols names the one
//! that it is coded with. To choose them, every group takes the table that
//! codes it with the fewest bits, and then every table is made anew for the
//! groups that took it. A few such rounds find good tables, but not the
//! best: that depends on the first ones. So there are two starts, from
//! tables for ranges of symbols, as in bzip2, and from groups with symbols of
//! about the same size. Long blocks try them on some of their groups. The
//! better start then goes on with all groups.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::bzip2::{GROUP, MAX_SYMBOLS, MAX_TABLES};
use crate::deflate::build_lengths;

/// The longest code. Decoders have to read codes of 20 bits, but bzip2
/// itself has stopped at 17 since version 1.0.3.
const MAX_LEN: u8 = 17;
/// The rounds that show which start is better.
const TRIALS: usize = 4;
/// The rounds with all groups after that.
const ROUNDS: usize = 2;
/// The symbols that show it well enough. A block with more of them is tried
/// on a part of its groups: on the first [`STRETCH`] ones of every two to
/// [`MAX_PART`] times as many.
const ENOUGH: usize = 12_500;
const MAX_PART: usize = 8;
const STRETCH: usize = 16;
/// A power of two above every symbol, for indices that need no check.
const SLOTS: usize = 512;
/// The tables of a block and two more, which no group takes.
const LANES: usize = 8;

/// The bits that each table takes for something.
type Bits = [u16; LANES];

/// How often each symbol is at the even and at the odd places of some
/// groups. Equal symbols are often next to each other, and to count both in
/// the same place takes longer.
type Counts = [[u32; SLOTS]; 2];

/// The tables for a block, and the memory to find them with.
pub(super) struct Tables {
    /// How many tables there are, 2 to 6.
    pub(super) count: usize,
    /// The table for each group.
    pub(super) selectors: Vec<u8>,
    /// The bits of the symbols and the selectors.
    pub(super) bits: u64,
    lengths: Box<Lengths>,
    /// The lengths of the better start so far.
    other: Box<Lengths>,
    /// The symbols in the groups of each table.
    counts: Box<[Counts; MAX_TABLES]>,
}

/// The lengths of the codes for each symbol, one for each table.
type Lengths = [Bits; SLOTS];

impl Tables {
    pub(super) fn new() -> Self {
        Self {
            count: 0,
            selectors: Vec::new(),
            bits: 0,
            lengths: Box::new([[0; LANES]; SLOTS]),
            other: Box::new([[0; LANES]; SLOTS]),
            counts: Box::new([[[0; SLOTS]; 2]; MAX_TABLES]),
        }
    }

    /// The lengths of the codes of a table, 1 to [`MAX_LEN`] each.
    pub(super) fn lengths(&self, table: usize, alphabet: usize) -> impl Iterator<Item = u16> {
        self.lengths[..alphabet]
            .iter()
            .map(move |lengths| lengths[table])
    }

    /// Chooses the tables for `symbols`, which are below `alphabet`.
    pub(super) fn choose(&mut self, symbols: &[u16], alphabet: usize) {
        // More tables fit the groups better, but have to be written. These
        // numbers are from trials with many kinds of files.
        self.count = match symbols.len() {
            0..7_000 => 2,
            7_000..14_000 => 3,
            14_000..28_000 => 4,
            28_000..40_000 => 5,
            _ => 6,
        };
        let part = (symbols.len() / ENOUGH).clamp(1, MAX_PART);
        self.start_with_ranges(symbols, alphabet, part);
        let ranges = self.improve(symbols, alphabet, part, TRIALS);
        core::mem::swap(&mut self.lengths, &mut self.other);
        self.start_with_sizes(symbols, alphabet, part);
        if self.improve(symbols, alphabet, part, TRIALS) >= ranges {
            core::mem::swap(&mut self.lengths, &mut self.other);
        }
        self.improve(symbols, alphabet, 1, ROUNDS);
        self.bits = self.assign(symbols, 1);
    }

    /// Improves the tables in some rounds. Returns the bits that the groups
    /// took in the last one.
    fn improve(&mut self, symbols: &[u16], alphabet: usize, part: usize, rounds: usize) -> u64 {
        let mut bits = 0;
        for _ in 0..rounds {
            bits = self.assign(symbols, part);
            self.build(symbols, alphabet, part);
        }
        bits
    }

    /// Makes the first tables from ranges of symbols with about the same
    /// number of occurrences: a group takes the one whose range has the most
    /// of its symbols.
    fn start_with_ranges(&mut self, symbols: &[u16], alphabet: usize, part: usize) {
        const OUTSIDE: u16 = 15;
        let all = &mut self.counts[0];
        *all = [[0; SLOTS]; 2];
        let mut left = 0;
        for group in groups_of(symbols, part) {
            count(all, group);
            left += group.len();
        }
        let of = |symbol: usize| (all[0][symbol] + all[1][symbol]) as usize;
        self.lengths[..alphabet].fill([OUTSIDE; LANES]);
        let mut start = 0;
        for table in 0..self.count {
            let enough = left / (self.count - table);
            let mut end = start;
            let mut size = 0;
            while size < enough && end < alphabet {
                size += of(end);
                end += 1;
            }
            // Of the symbols that go beyond their share, only every other
            // one stays in the range.
            if table % 2 == 1 && table + 1 < self.count && end > start + 1 {
                end -= 1;
                size -= of(end);
            }
            for lengths in &mut self.lengths[start..end] {
                lengths[table] = 0;
            }
            start = end;
            left -= size;
        }
        self.assign(symbols, part);
        self.build(symbols, alphabet, part);
    }

    /// Makes the first tables from groups with about the same size of
    /// symbols: the first one from those with the smallest, and so on.
    fn start_with_sizes(&mut self, symbols: &[u16], alphabet: usize, part: usize) {
        /// Larger symbols count as this one.
        const LARGE: u16 = 60;
        const SUMS: usize = GROUP * LARGE as usize + 1;
        let sum = |group: &[u16]| {
            let sum: u16 = group.iter().map(|&symbol| symbol.min(LARGE)).sum();
            usize::from(sum)
        };
        // The number of groups with each sum, then of those with a smaller
        // one.
        let mut groups = [0u32; SUMS];
        let mut total = 0;
        for group in groups_of(symbols, part) {
            groups[sum(group)] += 1;
            total += 1;
        }
        let mut before = 0;
        for groups in &mut groups {
            before += core::mem::replace(groups, before);
        }
        let tables = groups_of(symbols, part)
            .map(|group| (groups[sum(group)] as usize * self.count / total) as u8);
        self.selectors.clear();
        self.selectors.extend(tables);
        self.build(symbols, alphabet, part);
    }

    /// Gives every group the table that takes the fewest bits. Returns the
    /// bits of all groups.
    fn assign(&mut self, symbols: &[u16], part: usize) -> u64 {
        /// More bits than any table takes for a group.
        const NEVER: u16 = 1 << 12;
        self.selectors.clear();
        // The selector takes one more bit for each table that was used after
        // the last use of its own.
        let mut selector = [1, 2, 3, 4, 5, 6, 7, 8];
        selector[self.count..].fill(NEVER);
        let mut total = 0;
        for group in groups_of(symbols, part) {
            let mut bits = selector;
            let of = |symbol: u16| &self.lengths[usize::from(symbol) % SLOTS];
            let (fours, rest) = group.as_chunks();
            for &[a, b, c, d] in fours {
                let (a, b, c, d) = (of(a), of(b), of(c), of(d));
                for (i, bits) in bits.iter_mut().enumerate() {
                    *bits += (a[i] + b[i]) + (c[i] + d[i]);
                }
            }
            for &symbol in rest {
                for (bits, length) in bits.iter_mut().zip(of(symbol)) {
                    *bits += length;
                }
            }
            // The first table with the fewest bits.
            let mut least = u16::MAX;
            for (table, bits) in bits.iter().enumerate() {
                least = least.min(bits * LANES as u16 + table as u16);
            }
            total += u64::from(least / LANES as u16);
            let best = usize::from(least) % LANES;
            self.selectors.push(best as u8);
            let place = selector[best];
            for bits in &mut selector {
                *bits += u16::from(*bits < place);
            }
            selector[best] = 1;
        }
        total
    }

    /// Makes every table for the groups that take it.
    fn build(&mut self, symbols: &[u16], alphabet: usize, part: usize) {
        for places in self.counts[..self.count].iter_mut().flatten() {
            places[..alphabet].fill(0);
        }
        for (group, &table) in groups_of(symbols, part).zip(&self.selectors) {
            count(&mut self.counts[usize::from(table) % MAX_TABLES], group);
        }
        for (table, [even, odd]) in self.counts.iter().enumerate().take(self.count) {
            // Every symbol needs a code, even if it does not occur.
            let mut weights = [0; MAX_SYMBOLS];
            for ((weight, even), odd) in weights.iter_mut().zip(even).zip(odd) {
                *weight = (even + odd).max(1);
            }
            let mut lengths = [0; MAX_SYMBOLS];
            build_lengths(&weights[..alphabet], MAX_LEN, &mut lengths[..alphabet]);
            for (all, &length) in self.lengths.iter_mut().zip(&lengths) {
                all[table] = u16::from(length);
            }
        }
    }
}

/// The groups of a block, or one `part` of them.
fn groups_of(symbols: &[u16], part: usize) -> impl Iterator<Item = &[u16]> {
    symbols
        .chunks(GROUP * STRETCH)
        .step_by(part)
        .flat_map(|stretch| stretch.chunks(GROUP))
}

/// Counts the symbols of a group.
fn count([even, odd]: &mut Counts, group: &[u16]) {
    let (pairs, rest) = group.as_chunks();
    for &[one, other] in pairs {
        even[usize::from(one) % SLOTS] += 1;
        odd[usize::from(other) % SLOTS] += 1;
    }
    for &symbol in rest {
        even[usize::from(symbol) % SLOTS] += 1;
    }
}

/// The codes with these lengths: shorter ones first and those of the same
/// length in the order of the symbols. Each one is shifted up by five bits,
/// which hold its length.
pub(super) fn codes(lengths: impl Iterator<Item = u16>) -> [u32; SLOTS] {
    let mut codes = [0; SLOTS];
    let mut next = [0u32; MAX_LEN as usize + 2];
    for (code, length) in codes.iter_mut().zip(lengths) {
        *code = u32::from(length);
        next[usize::from(length) + 1] += 1;
    }
    // The first code of a length follows the last one that is a bit
    // shorter.
    let mut first = 0;
    for next in &mut next {
        first = (first + *next) << 1;
        *next = first;
    }
    for code in codes.iter_mut().take_while(|code| **code != 0) {
        let next = &mut next[*code as usize];
        *code |= *next << 5;
        *next += 1;
    }
    codes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lengths(tables: &Tables, alphabet: usize) -> Vec<Vec<u16>> {
        (0..tables.count)
            .map(|table| tables.lengths(table, alphabet).collect())
            .collect()
    }

    /// The bits of the symbols and the selectors, one by one.
    fn bits(tables: &Tables, symbols: &[u16], alphabet: usize) -> u64 {
        let lengths = lengths(tables, alphabet);
        let mut order = vec![0, 1, 2, 3, 4, 5];
        let mut bits = 0;
        for (group, table) in symbols.chunks(GROUP).zip(&tables.selectors) {
            let place = order.iter().position(|t| t == table).unwrap();
            order.remove(place);
            order.insert(0, *table);
            let lengths = &lengths[usize::from(*table)];
            let codes = group.iter().map(|&s| u64::from(lengths[usize::from(s)]));
            bits += place as u64 + 1 + codes.sum::<u64>();
        }
        bits
    }

    fn check(symbols: &[u16], alphabet: usize) -> Tables {
        let mut tables = Tables::new();
        tables.choose(symbols, alphabet);
        assert_eq!(tables.selectors.len(), symbols.len().div_ceil(GROUP));
        assert!(
            tables
                .selectors
                .iter()
                .all(|&t| usize::from(t) < tables.count)
        );
        assert_eq!(tables.bits, bits(&tables, symbols, alphabet));
        for lengths in lengths(&tables, alphabet) {
            assert!(lengths.iter().all(|length| (1..=17).contains(length)));
            // The codes are all there are, and none starts with another one.
            let sum: u32 = lengths.iter().map(|length| 1 << (17 - length)).sum();
            assert_eq!(sum, 1 << 17);
            let codes = codes(lengths.into_iter());
            let mut codes: Vec<_> = codes[..alphabet]
                .iter()
                .map(|code| (code >> 5 << (17 - (code & 31)), code & 31))
                .collect();
            codes.sort_unstable();
            for pair in codes.windows(2) {
                assert_eq!(pair[0].0 + (1 << (17 - pair[0].1)), pair[1].0);
                assert!(pair[0].1 <= pair[1].1);
            }
        }
        tables
    }

    #[test]
    fn few_symbols() {
        check(&[2], 3);
        check(&[0, 2], 3);
        check(&[1; 51], 3);
        check(&(0..258).collect::<Vec<_>>(), 258);
    }

    #[test]
    fn groups_of_different_kinds_get_different_tables() {
        // Six kinds of groups, each with symbols of its own.
        let symbols: Vec<u16> = (0..1200 * GROUP)
            .map(|i| (i / GROUP * 7 % 6 * 10 + i * i % 10) as u16)
            .collect();
        let tables = check(&symbols, 62);
        assert_eq!(tables.count, 6);
        let mut kinds = [None; 6];
        for (group, &table) in tables.selectors.iter().enumerate() {
            let table = *kinds[group * 7 % 6].get_or_insert(table);
            assert_eq!(table, tables.selectors[group]);
        }
    }

    #[test]
    fn a_part_of_a_long_block_is_enough_to_start_with() {
        let mut state = 1_u32;
        let symbols: Vec<u16> = (0..MAX_PART * ENOUGH + 25)
            .map(|i| {
                state = state.wrapping_mul(0x915f_77f5).wrapping_add(1);
                let spread = 1 + (i / 5000) as u32 % 9;
                (state >> 20).pow(2) as u16 >> 8 >> (spread / 2)
            })
            .collect();
        check(&symbols, 258);
    }

    #[test]
    fn no_code_is_too_long() {
        // In any order they come in, each symbol twice as often as the next
        // one: the last two would get codes of 18 bits.
        let mut state = 1_u32;
        let symbols: Vec<u16> = (1..1_u32 << 19)
            .map(|_| {
                // Every state but 0 comes once in 2^32.
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 13 | 1 << 18).trailing_zeros() as u16
            })
            .collect();
        let tables = check(&symbols, 19);
        let lengths = lengths(&tables, 19);
        assert!(lengths.iter().flatten().any(|&length| length == 17));
        // Fibonacci's numbers, which make the longest codes, in order.
        let (mut a, mut b) = (1, 1);
        let mut symbols = Vec::new();
        for symbol in (0..25).rev() {
            symbols.resize(symbols.len() + a, symbol);
            (a, b) = (b, a + b);
        }
        check(&symbols, 25);
    }
}
