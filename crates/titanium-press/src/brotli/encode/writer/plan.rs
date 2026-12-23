//! Plans a category: its blocks, its prefix codes and its context map.

use alloc::vec::Vec;

use super::category::{Category, Histograms, Tools};
use super::cluster::{Clusters, Table};
use super::cost::BIT;
use super::greedy::{Greedy, Input, Tuning};
use super::prefix::Effort;

/// The symbols of a category with their contexts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Symbols<'a> {
    pub(super) symbols: &'a [u16],
    /// The number of symbols of the alphabet.
    pub(super) alphabet: usize,
    /// The group of contexts of each symbol. Empty if there is only one.
    pub(super) groups: &'a [u8],
    /// The group of each context. Empty for commands, which have none.
    pub(super) group_of: &'a [u8],
}

/// Memory to plan categories.
#[derive(Clone, Debug, Default)]
pub(super) struct Planner {
    /// The symbols that occur, by their numbers among them.
    used: Vec<u16>,
    /// The symbols as [`Input`] wants them.
    symbols: Vec<u16>,
    greedy: Greedy,
    trees: Table,
    clusters: Clusters,
    histograms: Histograms,
}

impl Planner {
    /// Codes the symbols of `input` in blocks, with prefix codes by context.
    pub(super) fn run(
        &mut self,
        input: Symbols<'_>,
        tuning: Tuning,
        effort: Effort,
        tools: &mut Tools,
        category: &mut Category,
    ) {
        let rows = input
            .group_of
            .iter()
            .max()
            .map_or(1, |&group| usize::from(group) + 1);
        self.number_symbols(input);
        let blocks = Input {
            symbols: &self.symbols,
            width: self.used.len(),
            rows,
        };
        self.greedy.run(blocks, tuning, &mut category.split);
        category.map.clear();
        if input.group_of.is_empty() {
            // Each type has its own prefix code.
            core::mem::swap(&mut self.trees, &mut self.greedy.types);
            self.clusters.set_apart(self.trees.len());
        } else {
            self.group_trees(input.group_of, rows, &mut category.map);
        }
        self.histograms
            .reset(input.alphabet, self.clusters.left.len());
        for (row, &tree) in self.clusters.left.iter().enumerate() {
            let counts = self.trees.counts_of(tree.into());
            let row = self.histograms.row_mut(row);
            for (&symbol, &count) in self.used.iter().zip(counts) {
                row[usize::from(symbol)] = count;
            }
        }
        category.code(&self.histograms, effort, tools);
    }

    /// Numbers the symbols that occur, so that the histograms are small.
    fn number_symbols(&mut self, input: Symbols<'_>) {
        const UNUSED: u16 = u16::MAX;
        let mut numbers = alloc::vec![UNUSED; input.alphabet];
        for &symbol in input.symbols {
            numbers[usize::from(symbol)] = 0;
        }
        self.used.clear();
        for (symbol, number) in numbers.iter_mut().enumerate() {
            if *number != UNUSED {
                *number = self.used.len() as u16;
                self.used.push(symbol as u16);
            }
        }
        let width = self.used.len() as u16;
        self.symbols.clear();
        let numbered = input
            .symbols
            .iter()
            .map(|&symbol| numbers[usize::from(symbol)]);
        if input.groups.is_empty() {
            self.symbols.extend(numbered);
        } else {
            let groups = input.groups.iter().map(|&group| u16::from(group) * width);
            self.symbols
                .extend(numbered.zip(groups).map(|(symbol, group)| symbol + group));
        }
    }

    /// Groups the rows of all types into prefix codes, and makes the context
    /// map.
    fn group_trees(&mut self, group_of: &[u8], rows: usize, map: &mut Vec<u8>) {
        let types = &self.greedy.types;
        let kinds = types.len();
        self.trees.reset(types.width, 1);
        self.trees.counts.extend_from_slice(&types.counts);
        self.trees.stats.extend_from_slice(&types.stats);
        self.clusters.run(&mut self.trees, 8 * BIT, 256);
        // The prefix codes are numbered in the order of the map.
        let mut order: Vec<u16> = Vec::new();
        let mut last = 0;
        for kind in 0..kinds {
            for &group in group_of {
                let item = kind * rows + usize::from(group);
                // A context that does not occur can have any code.
                if self.greedy.types.stats[item].total != 0 || order.is_empty() {
                    let name = self.clusters.names[item];
                    last = order.iter().position(|&n| n == name).unwrap_or(order.len());
                    if last == order.len() {
                        order.push(name);
                    }
                }
                map.push(last as u8);
            }
        }
        self.clusters.left = order;
    }
}
