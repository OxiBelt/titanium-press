//! Divides the symbols of a category into blocks.
//!
//! The symbols are taken in pieces of the same length. Each piece joins the
//! type of blocks where it costs least, or makes a new one. Then types that
//! turned out to be similar are joined, and the ends of the blocks, which so
//! far are multiples of that length, move to where they save most. With more
//! effort, every symbol is assigned to a type anew instead.

use alloc::vec::Vec;

use super::assign::{Assigner, SymbolCosts};
use super::cluster::{Clusters, Table};
use super::cost::{BIT, Stats, log2};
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
    /// The number of types, the latest ones, that a piece may join.
    pub(super) compared: usize,
    /// How often every symbol is assigned to the best type, before and again
    /// after similar types are joined. With 0, only the ends of the blocks
    /// move.
    pub(super) rounds: u32,
}

/// Divides symbols into blocks.
#[derive(Clone, Debug, Default)]
pub(super) struct Greedy {
    /// The types with their counts.
    pub(super) types: Table,
    piece: Piece,
    /// The types of the last blocks, the latest first.
    recent: Vec<usize>,
    clusters: Clusters,
    /// The binary logarithms of the numbers of symbols of each row.
    logs: Vec<i64>,
    costs: SymbolCosts,
    assigner: Assigner,
}

/// The counts of some symbols that follow each other.
#[derive(Clone, Debug, Default)]
struct Piece {
    counts: Vec<u32>,
    /// The symbols that occur, with the row of each.
    distinct: Vec<(u16, u16)>,
    /// What the counts of each row say.
    stats: Vec<Stats>,
}

impl Piece {
    /// Gets ready for symbols of so many rows of `width` symbols.
    fn reset(&mut self, width: usize, rows: usize) {
        self.counts.clear();
        self.counts.resize(width * rows, 0);
        self.distinct.clear();
        self.stats.clear();
        self.stats.resize(rows, Stats::default());
    }

    /// Counts `symbols` instead of the ones before.
    fn count(&mut self, symbols: &[u16], width: usize) {
        for &(symbol, row) in &self.distinct {
            self.counts[usize::from(symbol)] = 0;
            self.stats[usize::from(row)] = Stats::default();
        }
        self.distinct.clear();
        for &symbol in symbols {
            let count = &mut self.counts[usize::from(symbol)];
            if *count == 0 {
                self.distinct.push((symbol, 0));
            }
            *count += 1;
        }
        for (symbol, row) in &mut self.distinct {
            *row = *symbol / width as u16;
            self.stats[usize::from(*row)].add(0, self.counts[usize::from(*symbol)]);
        }
    }

    /// The bits of the piece with prefix codes of its own.
    fn cost(&self) -> u64 {
        self.stats.iter().map(Stats::cost).sum()
    }

    /// The least that the piece is expected to cost with codes that were
    /// made for its source, whose counts do not follow the accidents of the
    /// piece.
    fn least_cost(&self) -> u64 {
        // Each free parameter of the distribution costs log2(e) / 2 bits.
        const ACCIDENT: u64 = BIT * 72 / 100;
        let symbols: u64 = self.stats.iter().map(Stats::symbols).sum();
        symbols + ACCIDENT * self.distinct.len() as u64
    }

    /// The bits that the piece adds to a type with these counts.
    fn added_cost(&self, counts: &[u32], stats: &[Stats]) -> i64 {
        let mut joined = [Stats::default(); MAX_ROWS];
        let joined = &mut joined[..stats.len()];
        joined.copy_from_slice(stats);
        for &(symbol, row) in &self.distinct {
            let symbol = usize::from(symbol);
            joined[usize::from(row)].add(counts[symbol], self.counts[symbol]);
        }
        let mut cost = 0;
        for ((old, new), own) in stats.iter().zip(joined).zip(&self.stats) {
            if own.total != 0 {
                cost += new.cost() as i64 - old.cost() as i64;
            }
        }
        cost
    }

    /// Adds the piece to a type.
    fn add_to(&self, counts: &mut [u32], stats: &mut [Stats]) {
        for &(symbol, row) in &self.distinct {
            let symbol = usize::from(symbol);
            stats[usize::from(row)].add(counts[symbol], self.counts[symbol]);
            counts[symbol] += self.counts[symbol];
        }
    }
}

impl Greedy {
    /// Divides the symbols of `input` into the blocks of `split`, and leaves
    /// the counts of its types in `types`.
    pub(super) fn run(&mut self, input: Input<'_>, tuning: Tuning, split: &mut Split) {
        self.divide(input, tuning, split);
        self.assign(input, tuning, split);
        if split.type_count == 1 {
            return;
        }
        self.join_types(input, split);
        if tuning.rounds != 0 {
            self.assign(input, tuning, split);
        } else if split.type_count > 1 {
            self.move_ends(input, tuning, split);
            self.count_types(input, split);
        }
    }

    /// Assigns every symbol to the type where it costs least with the prefix
    /// codes of the types, and counts the types again, some times.
    fn assign(&mut self, input: Input<'_>, tuning: Tuning, split: &mut Split) {
        for _ in 0..tuning.rounds {
            if split.type_count == 1 {
                return;
            }
            self.set_costs();
            self.assigner
                .run(input.symbols, &self.costs, tuning.switch, split);
            split.rename_in_order();
            self.count_types(input, split);
        }
    }

    /// Finds the costs of the symbols with each type.
    fn set_costs(&mut self) {
        let types = self.types.len();
        self.costs.reset(self.types.size(), types);
        for kind in 0..types {
            let counts = self.types.counts_of(kind).chunks_exact(self.types.width);
            for (row, (counts, stats)) in counts.zip(self.types.stats_of(kind)).enumerate() {
                let log = log2(stats.total) as i64;
                for (symbol, &count) in counts.iter().enumerate() {
                    let cost = (log - log_of(count)) as u64;
                    self.costs.set(row * self.types.width + symbol, kind, cost);
                }
            }
        }
    }

    /// Puts each piece into the type of blocks where it is cheapest.
    fn divide(&mut self, input: Input<'_>, tuning: Tuning, split: &mut Split) {
        let Input {
            symbols,
            width,
            rows,
        } = input;
        self.types.reset(width, rows);
        self.piece.reset(width, rows);
        self.recent.clear();
        split.types.clear();
        split.lengths.clear();
        for symbols in symbols.chunks(tuning.piece) {
            self.piece.count(symbols, width);
            let kind = self.choose_type(tuning);
            if kind == self.types.len() {
                self.types.push_empty(1);
            }
            let size = self.types.size();
            let counts = &mut self.types.counts[kind * size..][..size];
            self.piece
                .add_to(counts, &mut self.types.stats[kind * rows..][..rows]);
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
            let (counts, stats) = (self.types.counts_of(kind), self.types.stats_of(kind));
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
        let new = self.piece.cost() as i64 + switch;
        if new < best.0 && self.types.len() < MAX_TYPES {
            return self.types.len();
        }
        best.1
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
    fn move_ends(&mut self, input: Input<'_>, tuning: Tuning, split: &mut Split) {
        self.logs.clear();
        self.logs.extend(
            self.types
                .stats
                .iter()
                .map(|stats| log2(stats.total) as i64),
        );
        let mut end = 0;
        for block in 1..split.types.len() {
            end += split.lengths[block - 1] as usize;
            let left = (split.lengths[block - 1] as usize - 1).min(tuning.piece);
            let right = (split.lengths[block] as usize - 1).min(tuning.piece);
            let kinds = [split.types[block - 1], split.types[block]].map(usize::from);
            let around = &input.symbols[end - left..end + right];
            let moved = end - left + self.best_end(around, kinds, input.width);
            split.lengths[block - 1] = (split.lengths[block - 1] as usize + moved - end) as u32;
            split.lengths[block] = (split.lengths[block] as usize + end - moved) as u32;
            end = moved;
        }
    }

    /// How many of `symbols` should belong to the first of two types, the
    /// others being in the second one.
    fn best_end(&self, symbols: &[u16], kinds: [usize; 2], width: usize) -> usize {
        let [a, b] = kinds;
        let (counts_a, counts_b) = (self.types.counts_of(a), self.types.counts_of(b));
        let logs = |kind: usize| &self.logs[kind * self.types.rows..][..self.types.rows];
        let (logs_a, logs_b) = (logs(a), logs(b));
        let (mut sum, mut best) = (0, (0, 0));
        for (place, &symbol) in symbols.iter().enumerate() {
            let symbol = usize::from(symbol);
            let row = symbol / width;
            sum += logs_a[row] - log_of(counts_a[symbol]);
            sum -= logs_b[row] - log_of(counts_b[symbol]);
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
