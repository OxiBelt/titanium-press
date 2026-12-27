//! Divides the symbols of a category into blocks in many rounds.
//!
//! At first, every stretch of the symbols is a type. Each round assigns
//! every symbol to the type where it costs least, with a price for each
//! change of the type, and counts the symbols of the types again. After some
//! rounds, types that turned out to be similar are joined in each of them.

use super::assign::{Assigner, SymbolCosts};
use super::cluster::{Clusters, Table};
use super::cost::{BIT, Stats, log2};
use super::greedy::Input;
use super::split::{MAX_TYPES, Split};

/// How to divide a category in rounds.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rounds {
    /// The most types to start with.
    pub(super) types: usize,
    /// The bits of a switch to another block.
    pub(super) switch: u64,
    /// The number of rounds before similar types are joined.
    pub(super) apart: u32,
    /// The number of rounds that join them.
    pub(super) joining: u32,
    /// The number of rounds that take the contexts into account.
    pub(super) with_contexts: u32,
}

/// Divides symbols into blocks in rounds.
#[derive(Clone, Debug, Default)]
pub(super) struct Refiner {
    types: Table,
    clusters: Clusters,
    costs: SymbolCosts,
    assigner: Assigner,
}

impl Refiner {
    /// Divides symbols without contexts into the blocks of `split`.
    pub(super) fn run(
        &mut self,
        input: Input<'_>,
        rounds: Rounds,
        split: &mut Split,
        cancel: &dyn Fn() -> bool,
    ) -> Option<()> {
        /// The least symbols of a type at the start.
        const LEAST: usize = 512;
        let types = (input.symbols.len() / LEAST + 1).min(rounds.types);
        split.types.clear();
        split.lengths.clear();
        for (kind, piece) in input
            .symbols
            .chunks(input.symbols.len().div_ceil(types))
            .enumerate()
        {
            split.types.push(kind as u8);
            split.lengths.push(piece.len() as u32);
        }
        split.type_count = split.types.len();
        self.types.count(input, split);
        for round in 0..rounds.apart + rounds.joining {
            if split.type_count == 1 {
                break;
            }
            if cancel() {
                return None;
            }
            self.set_costs();
            self.assigner
                .run(input.symbols, &self.costs, rounds.switch, split);
            split.rename_in_order();
            self.types.count(input, split);
            if round >= rounds.apart {
                self.clusters.run(&mut self.types, 8 * BIT, MAX_TYPES);
                split.rename(&self.clusters.names);
                self.types.count(input, split);
            }
        }
        Some(())
    }

    /// Finds the costs of the symbols with each type.
    fn set_costs(&mut self) {
        let types = self.types.len();
        self.costs.reset(self.types.size(), types);
        for kind in 0..types {
            let counts = self.types.counts_of(kind).chunks_exact(self.types.width);
            for (row, (counts, stats)) in counts.zip(self.types.stats_of(kind)).enumerate() {
                self.costs.set_row(row, kind, counts, stats);
            }
        }
    }

    /// Divides symbols with contexts again, given the prefix codes and which
    /// of them each row of each type has.
    pub(super) fn run_again(
        &mut self,
        input: Input<'_>,
        trees: &Table,
        tree_of: &[u16],
        switch: u64,
        split: &mut Split,
    ) {
        self.costs
            .reset(input.width * input.rows, tree_of.len() / input.rows);
        for (kind, trees_of) in tree_of.chunks_exact(input.rows).enumerate() {
            for (row, &tree) in trees_of.iter().enumerate() {
                let tree = usize::from(tree);
                self.costs
                    .set_row(row, kind, trees.counts_of(tree), &trees.stats_of(tree)[0]);
            }
        }
        self.assigner.run(input.symbols, &self.costs, switch, split);
        split.rename_in_order();
    }
}

impl SymbolCosts {
    /// Sets the costs of the symbols of a row with a type, from the counts
    /// of its prefix code.
    fn set_row(&mut self, row: usize, kind: usize, counts: &[u32], stats: &Stats) {
        /// A symbol that does not occur would need a rare code and a place
        /// in its description.
        const MISSING: u64 = 2 * BIT;
        let log = log2(stats.total);
        for (symbol, &count) in counts.iter().enumerate() {
            let cost = match count {
                0 => log + MISSING,
                _ => log - log2(count),
            };
            self.set(row * counts.len() + symbol, kind, cost);
        }
    }
}
