//! Plans a category: its blocks, its prefix codes and its context map.

use alloc::vec::Vec;

use super::category::{Category, Histograms, Tools};
use super::cluster::{Clusters, Table};
use super::cost::BIT;
use super::greedy::{Greedy, Input, Tuning};
use super::prefix::Effort;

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
    greedy: Greedy,
    trees: Table,
    clusters: Clusters,
    histograms: Histograms,
}

impl Planner {
    /// Starts with a category whose symbols occur `counts` times. The next
    /// step is to fill in `symbols`. Returns the number of symbols that
    /// occur.
    pub(super) fn start(&mut self, counts: &[u32]) -> u16 {
        self.used.clear();
        self.numbers.clear();
        self.symbols.clear();
        for (symbol, &count) in counts.iter().enumerate() {
            self.numbers.push(self.used.len() as u16);
            if count != 0 {
                self.used.push(symbol as u16);
            }
        }
        self.used.len() as u16
    }

    /// Codes the category in blocks, with prefix codes by context. `groups`
    /// are the groups of the contexts, none for a category without them.
    pub(super) fn run(
        &mut self,
        groups: &[u8],
        tuning: Tuning,
        effort: Effort,
        tools: &mut Tools,
        category: &mut Category,
    ) {
        let rows = groups
            .iter()
            .max()
            .map_or(1, |&group| usize::from(group) + 1);
        let input = Input {
            symbols: &self.symbols,
            width: self.used.len(),
            rows,
        };
        self.greedy.run(input, tuning, &mut category.split);
        category.map.clear();
        if groups.is_empty() {
            // Each type has its own prefix code.
            core::mem::swap(&mut self.trees, &mut self.greedy.types);
            self.clusters.set_apart(self.trees.len());
        } else {
            self.group_trees(groups, rows, &mut category.map);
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
    fn group_trees(&mut self, groups: &[u8], rows: usize, map: &mut Vec<u8>) {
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
            for &group in groups {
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
