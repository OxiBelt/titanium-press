//! Divides the symbols of a category into blocks.
//!
//! The symbols are taken in pieces of the same length. Each piece joins the
//! type of blocks where it costs least, or makes a new one. Then types that
//! turned out to be similar are joined, and the ends of the blocks, which so
//! far are multiples of that length, move to where they save most.

use alloc::vec::Vec;

use super::cluster::{Clusters, Table};
use super::cost::{BIT, Stats, log2};
use super::split::{MAX_TYPES, Split};

/// The symbols of a category: `row * width + symbol`, where the row stands
/// for a group of contexts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Input<'a> {
    pub(super) symbols: &'a [u16],
    pub(super) width: usize,
    pub(super) rows: usize,
}

/// How to divide a category.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tuning {
    /// The number of symbols of a piece.
    pub(super) piece: usize,
    /// The bits of a switch to another block.
    pub(super) switch: u64,
    /// The number of types, the latest ones, that a piece may join.
    pub(super) compared: usize,
}

/// Divides symbols into blocks.
#[derive(Clone, Debug, Default)]
pub(super) struct Greedy {
    types: Table,
    piece: Piece,
    /// The types of the last blocks, the latest first.
    recent: Vec<usize>,
    clusters: Clusters,
}

/// The counts of some symbols that follow each other.
#[derive(Clone, Debug, Default)]
struct Piece {
    counts: Vec<u32>,
    /// The symbols that occur.
    distinct: Vec<u16>,
    stats: Stats,
}

impl Piece {
    /// Gets ready for `width` symbols.
    fn reset(&mut self, width: usize) {
        self.counts.clear();
        self.counts.resize(width, 0);
        self.distinct.clear();
    }

    /// Counts `symbols` instead of the ones before.
    fn count(&mut self, symbols: &[u16]) {
        for &symbol in &self.distinct {
            self.counts[usize::from(symbol)] = 0;
        }
        self.distinct.clear();
        for &symbol in symbols {
            let count = &mut self.counts[usize::from(symbol)];
            if *count == 0 {
                self.distinct.push(symbol);
            }
            *count += 1;
        }
        let counts = self.distinct.iter().map(|&s| self.counts[usize::from(s)]);
        self.stats = Stats::of(counts);
    }

    /// The least that the piece is expected to cost with codes that were
    /// made for its source, whose counts do not follow the accidents of the
    /// piece.
    fn least_cost(&self) -> u64 {
        // Each free parameter of the distribution costs log2(e) / 2 bits.
        const ACCIDENT: u64 = BIT * 72 / 100;
        self.stats.symbols() + ACCIDENT * self.distinct.len() as u64
    }

    /// The bits that the piece adds to a type with these counts.
    fn added_cost(&self, counts: &[u32], stats: &Stats) -> i64 {
        let mut joined = *stats;
        for &symbol in &self.distinct {
            let symbol = usize::from(symbol);
            joined.add(counts[symbol], self.counts[symbol]);
        }
        joined.cost() as i64 - stats.cost() as i64
    }

    /// Adds the piece to a type.
    fn add_to(&self, counts: &mut [u32], stats: &mut Stats) {
        for &symbol in &self.distinct {
            let symbol = usize::from(symbol);
            stats.add(counts[symbol], self.counts[symbol]);
            counts[symbol] += self.counts[symbol];
        }
    }
}

impl Greedy {
    /// Divides `symbols`, all below `width`, into the blocks of `split`.
    pub(super) fn run(&mut self, symbols: &[u16], width: usize, tuning: Tuning, split: &mut Split) {
        self.divide(symbols, width, tuning, split);
        if split.type_count == 1 {
            return;
        }
        self.clusters.run(&mut self.types, 8 * BIT, MAX_TYPES);
        split.rename(&self.clusters.names);
        if split.type_count > 1 {
            let input = Input {
                symbols,
                width,
                rows: 1,
            };
            self.types.count(input, split);
            self.move_ends(symbols, tuning, split);
        }
    }

    /// Puts each piece into the type of blocks where it is cheapest.
    fn divide(&mut self, symbols: &[u16], width: usize, tuning: Tuning, split: &mut Split) {
        self.types.reset(width, 1);
        self.piece.reset(width);
        self.recent.clear();
        split.types.clear();
        split.lengths.clear();
        for symbols in symbols.chunks(tuning.piece) {
            self.piece.count(symbols);
            let kind = self.choose_type(tuning);
            if kind == self.types.len() {
                self.types.push_empty(1);
            }
            let counts = &mut self.types.counts[kind * width..][..width];
            self.piece.add_to(counts, &mut self.types.stats[kind]);
            if self.recent.first() == Some(&kind) {
                if let Some(length) = split.lengths.last_mut() {
                    *length += symbols.len() as u32;
                }
                continue;
            }
            split.types.push(kind as u8);
            split.lengths.push(symbols.len() as u32);
            self.recent.retain(|&other| other != kind);
            self.recent.insert(0, kind);
            self.recent.truncate(tuning.compared);
        }
        split.type_count = self.types.len();
    }

    /// The type for the current piece, a new one if it is their number.
    fn choose_type(&self, tuning: Tuning) -> usize {
        let Some((&last, others)) = self.recent.split_first() else {
            return 0;
        };
        let added = |kind| {
            let (counts, stats) = (self.types.counts_of(kind), &self.types.stats[kind]);
            self.piece.added_cost(counts, stats)
        };
        let switch = tuning.switch as i64;
        let mut best = (added(last), last);
        if best.0 <= self.piece.least_cost() as i64 + switch {
            return last;
        }
        for &kind in others {
            best = best.min((added(kind) + switch, kind));
        }
        let new = self.piece.stats.cost() as i64 + switch;
        if new < best.0 && self.types.len() < MAX_TYPES {
            return self.types.len();
        }
        best.1
    }

    /// Moves the end of each block to where the symbols around it cost least
    /// with the prefix codes of the two types.
    fn move_ends(&mut self, symbols: &[u16], tuning: Tuning, split: &mut Split) {
        let mut end = 0;
        for block in 1..split.types.len() {
            end += split.lengths[block - 1] as usize;
            let left = (split.lengths[block - 1] as usize - 1).min(tuning.piece);
            let right = (split.lengths[block] as usize - 1).min(tuning.piece);
            let kinds = [split.types[block - 1], split.types[block]].map(usize::from);
            let moved = end - left + self.best_end(&symbols[end - left..end + right], kinds);
            split.lengths[block - 1] = (split.lengths[block - 1] as usize + moved - end) as u32;
            split.lengths[block] = (split.lengths[block] as usize + end - moved) as u32;
            end = moved;
        }
    }

    /// How many of `symbols` should belong to the first of two types, the
    /// others being in the second one.
    fn best_end(&self, symbols: &[u16], kinds: [usize; 2]) -> usize {
        let [counts_a, counts_b] = kinds.map(|kind| self.types.counts_of(kind));
        let [log_a, log_b] = kinds.map(|kind| log2(self.types.stats[kind].total) as i64);
        let (mut sum, mut best) = (0, (0, 0));
        for (place, &symbol) in symbols.iter().enumerate() {
            let symbol = usize::from(symbol);
            sum += log_a - log_of(counts_a[symbol]);
            sum -= log_b - log_of(counts_b[symbol]);
            if sum < best.0 {
                best = (sum, place + 1);
            }
        }
        best.1
    }
}

/// The binary logarithm of a count. A symbol that does not occur would need
/// a rare code and a place in its description.
#[inline(always)]
fn log_of(count: u32) -> i64 {
    match count {
        0 => -2 * BIT as i64,
        _ => log2(count) as i64,
    }
}
