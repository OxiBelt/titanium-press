//! Divides the symbols of a category into blocks in one pass.
//!
//! The symbols are taken in pieces of the same length. Each piece joins the
//! type of blocks where it costs least, or makes a new one. Then types that
//! turned out to be similar are joined, and the ends of the blocks, which so
//! far are multiples of that length, move to where they save most.

use alloc::vec::Vec;

use super::cluster::{Clusters, Table};
use super::cost::{BIT, Stats, log2, weigh};
use super::split::{MAX_TYPES, Split};

/// The most rows of a type.
pub(super) const MAX_ROWS: usize = 64;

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
}

/// Divides symbols into blocks.
#[derive(Clone, Debug, Default)]
pub(super) struct Greedy {
    /// The types with their counts.
    pub(super) types: Table,
    piece: Piece,
    clusters: Clusters,
}

/// The counts of some symbols in a row.
#[derive(Clone, Debug, Default)]
struct Piece {
    counts: Vec<u32>,
    /// The symbols that occur.
    distinct: Vec<u16>,
    totals: Vec<u32>,
}

impl Piece {
    fn count(&mut self, symbols: &[u16], width: usize) {
        for &symbol in &self.distinct {
            self.counts[usize::from(symbol)] = 0;
        }
        self.distinct.clear();
        self.totals.fill(0);
        for &symbol in symbols {
            let count = &mut self.counts[usize::from(symbol)];
            if *count == 0 {
                self.distinct.push(symbol);
            }
            *count += 1;
        }
        self.distinct.sort_unstable();
        for &symbol in &self.distinct {
            self.totals[usize::from(symbol) / width] += self.counts[usize::from(symbol)];
        }
    }

    /// The bits that the piece adds to a type with these counts.
    fn added_cost(&self, counts: &[u32], stats: &[Stats], width: usize) -> i64 {
        let mut cost = 0;
        let mut rest = self.distinct.as_slice();
        while let Some(&first) = rest.first() {
            let row = usize::from(first) / width;
            let end = (row + 1) * width;
            let len = rest
                .iter()
                .take_while(|&&symbol| usize::from(symbol) < end)
                .count();
            let mut joined = stats[row];
            cost -= joined.cost() as i64;
            joined.total += self.totals[row];
            for &symbol in &rest[..len] {
                let old = counts[usize::from(symbol)];
                let new = old + self.counts[usize::from(symbol)];
                joined.most = joined.most.max(new);
                joined.used += u32::from(old == 0);
                joined.weights += weigh(new) - weigh(old);
            }
            cost += joined.cost() as i64;
            rest = &rest[len..];
        }
        cost
    }

    /// Adds the piece to a type.
    fn add_to(&self, counts: &mut [u32], stats: &mut [Stats], width: usize) {
        for &symbol in &self.distinct {
            let stats = &mut stats[usize::from(symbol) / width];
            let count = &mut counts[usize::from(symbol)];
            let new = *count + self.counts[usize::from(symbol)];
            stats.total += new - *count;
            stats.most = stats.most.max(new);
            stats.used += u32::from(*count == 0);
            stats.weights += weigh(new) - weigh(*count);
            *count = new;
        }
    }
}

impl Greedy {
    /// Divides the symbols of `input` into the blocks of `split`, and leaves
    /// the counts of its types in `types`.
    pub(super) fn run(&mut self, input: Input<'_>, tuning: Tuning, split: &mut Split) {
        self.divide(input, tuning, split);
        if split.type_count == 1 {
            return;
        }
        self.join_types(input, split);
        for _ in 0..2 {
            if split.type_count == 1 {
                break;
            }
            self.move_ends(input, split);
            self.count_types(input, split);
        }
    }

    /// Puts each piece into the type of blocks where it is cheapest.
    fn divide(&mut self, input: Input<'_>, tuning: Tuning, split: &mut Split) {
        let Input {
            symbols,
            width,
            rows,
        } = input;
        let size = width * rows;
        self.types.reset(width, rows);
        self.piece.distinct.clear();
        self.piece.counts.clear();
        self.piece.counts.resize(size, 0);
        self.piece.totals.clear();
        self.piece.totals.resize(rows, 0);
        split.types.clear();
        split.lengths.clear();
        let empty = [Stats::default(); MAX_ROWS];
        let zeros = alloc::vec![0; size];
        for symbols in symbols.chunks(tuning.piece) {
            self.piece.count(symbols, width);
            let last = split.types.last().copied().map(usize::from);
            let switch = if last.is_some() {
                tuning.switch as i64
            } else {
                0
            };
            let alone = self.piece.added_cost(&zeros, &empty[..rows], width);
            let mut best = (alone + switch, self.types.len());
            if self.types.len() == MAX_TYPES {
                best.0 = i64::MAX;
            }
            for kind in 0..self.types.len() {
                let mut cost = self.piece.added_cost(
                    self.types.counts_of(kind),
                    self.types.stats_of(kind),
                    width,
                );
                if Some(kind) != last {
                    cost += switch;
                }
                if cost < best.0 || (cost == best.0 && Some(kind) == last) {
                    best = (cost, kind);
                }
            }
            let (_, kind) = best;
            if kind == self.types.len() {
                self.types.push_empty(1);
            }
            let counts = &mut self.types.counts[kind * size..][..size];
            self.piece
                .add_to(counts, &mut self.types.stats[kind * rows..][..rows], width);
            match (last, split.lengths.last_mut()) {
                (Some(last), Some(length)) if last == kind => *length += symbols.len() as u32,
                _ => {
                    split.types.push(kind as u8);
                    split.lengths.push(symbols.len() as u32);
                }
            }
        }
        split.type_count = self.types.len();
    }

    /// Joins similar types.
    fn join_types(&mut self, input: Input<'_>, split: &mut Split) {
        self.clusters.run(&mut self.types, 8 * BIT, MAX_TYPES);
        split.rename(&self.clusters.names);
        self.count_types(input, split);
    }

    /// Counts the symbols of each type.
    fn count_types(&mut self, input: Input<'_>, split: &Split) {
        self.types.reset(input.width, input.rows);
        self.types.push_empty(split.type_count);
        let size = self.types.size();
        let mut rest = input.symbols;
        for (&kind, &length) in split.types.iter().zip(&split.lengths) {
            let (block, behind) = rest.split_at(length as usize);
            rest = behind;
            let counts = &mut self.types.counts[usize::from(kind) * size..][..size];
            for &symbol in block {
                counts[usize::from(symbol)] += 1;
            }
        }
        self.types.update_stats();
    }

    /// Moves the end of each block to where the symbols around it cost least
    /// with the prefix codes of the two types.
    fn move_ends(&mut self, input: Input<'_>, split: &mut Split) {
        let mut end = 0;
        for block in 1..split.types.len() {
            end += split.lengths[block - 1] as usize;
            let left = split.lengths[block - 1] as usize - 1;
            let right = split.lengths[block] as usize - 1;
            let start = end - left.min(1 << 10);
            let stop = end + right.min(1 << 10);
            let [a, b] = [split.types[block - 1], split.types[block]].map(usize::from);
            let size = self.types.size();
            let (counts_a, counts_b) = (self.types.counts_of(a), self.types.counts_of(b));
            let (stats_a, stats_b) = (self.types.stats_of(a), self.types.stats_of(b));
            debug_assert_eq!(counts_a.len(), size);
            let (mut sum, mut best) = (0i64, (0i64, start));
            for (i, &symbol) in input.symbols[start..stop].iter().enumerate() {
                let row = usize::from(symbol) / input.width;
                let cost = |counts: &[u32], stats: &[Stats]| {
                    bits_of(counts[usize::from(symbol)], stats[row].total)
                };
                sum += cost(counts_a, stats_a) - cost(counts_b, stats_b);
                if sum < best.0 {
                    best = (sum, start + i + 1);
                }
            }
            let (_, moved) = best;
            split.lengths[block - 1] = (split.lengths[block - 1] as usize + moved - end) as u32;
            split.lengths[block] = (split.lengths[block] as usize + end - moved) as u32;
            end = moved;
        }
    }
}

/// The bits of a symbol that occurs `count` times among `total`. One that
/// does not occur would also need a place in the description of the code.
fn bits_of(count: u32, total: u32) -> i64 {
    match count {
        0 => (log2(total) + 2 * BIT) as i64,
        _ => log2(total) as i64 - log2(count) as i64,
    }
}
