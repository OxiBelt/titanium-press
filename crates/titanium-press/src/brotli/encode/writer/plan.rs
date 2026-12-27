//! Plans a category: its blocks, its prefix codes and its context map.

use alloc::vec;
use alloc::vec::Vec;
use core::mem::swap;

use super::category::{Category, Histograms, Tools};
use super::cluster::{Clusters, Table};
use super::cost::BIT;
use super::greedy::{Greedy, Input, Tuning};
use super::prefix::Effort;
use super::refine::{Refiner, Rounds};
use super::split::Split;

/// Memory to plan a category.
#[derive(Clone, Debug, Default)]
pub(super) struct Planner {
    /// The symbols that occur.
    used: Vec<u16>,
    /// The number of each symbol among those that occur.
    pub(super) numbers: Vec<u16>,
    /// The symbols of the category, by their numbers, plus those of the
    /// symbols that occur times the group of the context.
    pub(super) symbols: Vec<u16>,
    split: Split,
    greedy: Greedy,
    refiner: Refiner,
    types: Table,
    trees: Table,
    /// The prefix code of each row of each type.
    tree_of: Vec<u16>,
    clusters: Clusters,
    histograms: Histograms,
}

impl Planner {
    /// Starts with a category whose symbols occur `counts` times. The next
    /// step is to fill in `symbols`.
    pub(super) fn start(&mut self, counts: &[u32]) {
        self.used.clear();
        self.numbers.clear();
        self.symbols.clear();
        for (symbol, &count) in counts.iter().enumerate() {
            self.numbers.push(self.used.len() as u16);
            if count != 0 {
                self.used.push(symbol as u16);
            }
        }
    }

    /// The number of symbols that occur.
    pub(super) const fn width(&self) -> usize {
        self.used.len()
    }

    /// Divides the symbols, which have no contexts yet, into blocks in one
    /// pass.
    pub(super) fn divide_quickly(&mut self, tuning: Tuning) {
        self.greedy
            .run(&self.symbols, self.used.len(), tuning, &mut self.split);
    }

    /// Whether the last division left the symbols as they were.
    pub(super) const fn has_one_block(&self) -> bool {
        self.split.type_count == 1
    }

    /// Divides the symbols, which have no contexts yet, into blocks in many
    /// rounds.
    pub(super) fn divide(&mut self, rounds: Rounds, cancel: &dyn Fn() -> bool) -> Option<()> {
        let input = Input {
            symbols: &self.symbols,
            width: self.width(),
            rows: 1,
        };
        self.refiner.run(input, rounds, &mut self.split, cancel)
    }

    /// Codes the category with the blocks that were found last.
    pub(super) fn code(
        &mut self,
        groups: &[u8],
        effort: Effort,
        tools: &mut Tools,
        category: &mut Category,
    ) {
        let input = Input {
            symbols: &self.symbols,
            width: self.width(),
            rows: rows_of(groups),
        };
        self.types.count(input, &self.split);
        self.code_types(groups, effort, tools, category);
    }

    /// Finds the best blocks for the prefix codes and the context map that
    /// the category was coded with last.
    pub(super) fn divide_again(&mut self, groups: &[u8], switch: u64) {
        let input = Input {
            symbols: &self.symbols,
            width: self.width(),
            rows: rows_of(groups),
        };
        self.refiner
            .run_again(input, &self.trees, &self.tree_of, switch, &mut self.split);
    }

    /// Codes the category with the counts of its types.
    fn code_types(
        &mut self,
        groups: &[u8],
        effort: Effort,
        tools: &mut Tools,
        category: &mut Category,
    ) {
        category.split.clone_from(&self.split);
        category.map.clear();
        if groups.is_empty() {
            // Each type has its own prefix code.
            swap(&mut self.trees, &mut self.types);
            self.clusters.set_apart(self.trees.len());
            self.tree_of.clone_from(&self.clusters.names);
        } else {
            self.group_trees(groups, &mut category.map);
        }
        let alphabet = self.numbers.len();
        self.histograms.reset(alphabet, self.clusters.left.len());
        for (row, &tree) in self.clusters.left.iter().enumerate() {
            let counts = self.trees.counts_of(tree.into());
            let row = self.histograms.row_mut(row);
            for (&symbol, &count) in self.used.iter().zip(counts) {
                row[usize::from(symbol)] = count;
            }
        }
        category.code(&self.histograms, effort, tools);
    }

    /// Groups the rows of all types into prefix codes, and makes the context
    /// map.
    fn group_trees(&mut self, groups: &[u8], map: &mut Vec<u8>) {
        let types = &self.types;
        let (kinds, rows) = (types.len(), types.rows);
        self.trees.reset(types.width, 1);
        self.trees.counts.extend_from_slice(&types.counts);
        self.trees.stats.extend_from_slice(&types.stats);
        self.clusters.run(&mut self.trees, 8 * BIT, 256);
        let items = (0..kinds).flat_map(|kind| {
            groups
                .iter()
                .map(move |&group| kind * rows + usize::from(group))
        });
        let occurs = |&item: &usize| types.stats[item].total != 0;
        // The prefix codes are numbered in the order of the map. A context
        // that does not occur can have any of them. It must not add one:
        // there may be 256 already.
        let first = items.clone().find(occurs).unwrap_or(0);
        let mut order = vec![self.clusters.names[first]];
        let mut last = 0;
        self.tree_of.clear();
        self.tree_of.resize(kinds * rows, 0);
        for item in items {
            if occurs(&item) {
                let name = self.clusters.names[item];
                last = order.iter().position(|&n| n == name).unwrap_or(order.len());
                if last == order.len() {
                    order.push(name);
                }
            }
            map.push(last as u8);
            self.tree_of[item] = order[last];
        }
        self.clusters.left = order;
    }
}

/// The number of rows of a type for some groups of contexts.
fn rows_of(groups: &[u8]) -> usize {
    let last = groups.iter().max();
    last.map_or(1, |&group| usize::from(group) + 1)
}
