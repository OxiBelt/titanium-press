//! Chooses which literals share prefix codes by the two bytes before them.

use super::super::command::Command;
use super::cluster::{Clusters, Table};
use super::cost::{BIT, Stats};
use crate::brotli::context::{LITERAL, LITERAL_CONTEXTS};

/// The literals of a meta-block with the bytes in front of each.
#[derive(Clone, Copy, Debug)]
pub(super) struct Literals<'a> {
    pub(super) data: &'a [u8],
    /// Where the first command starts.
    pub(super) start: usize,
    pub(super) commands: &'a [Command],
}

impl Literals<'_> {
    /// Calls `visit` with each literal run and the two bytes before it, the
    /// last one first.
    pub(super) fn runs(self, mut visit: impl FnMut(&[u8], [u8; 2])) {
        let mut at = self.start;
        for command in self.commands {
            let end = at + command.insert as usize;
            if at != end {
                let before = |distance| at.checked_sub(distance).map_or(0, |at| self.data[at]);
                visit(&self.data[at..end], [before(1), before(2)]);
            }
            at = end + command.output as usize;
        }
    }
}

/// The groups of contexts that share prefix codes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Grouping {
    /// The context mode.
    pub(super) mode: u8,
    /// The group of each context ID.
    pub(super) group_of: [u8; LITERAL_CONTEXTS],
}

/// Finds the context mode and the groups of contexts for some literals.
#[derive(Clone, Debug, Default)]
pub(super) struct ContextChooser {
    table: Table,
    best: Table,
    clusters: Clusters,
}

impl ContextChooser {
    /// Chooses at most `most` groups.
    pub(super) fn choose(&mut self, literals: Literals<'_>, most: usize) -> Grouping {
        let mut best = (u64::MAX, 0);
        for mode in 0..LITERAL.len() {
            self.count(literals, mode);
            let cost = self.table.stats.iter().map(Stats::cost).sum();
            if cost < best.0 {
                best = (cost, mode);
                core::mem::swap(&mut self.table, &mut self.best);
            }
        }
        self.clusters.run(&mut self.best, 8 * BIT, most);
        let left = &self.clusters.left;
        let group = |name: u16| left.iter().position(|&n| n == name).unwrap_or(0) as u8;
        Grouping {
            mode: best.1 as u8,
            group_of: core::array::from_fn(|id| group(self.clusters.names[id])),
        }
    }

    fn count(&mut self, literals: Literals<'_>, mode: usize) {
        self.table.reset(256, 1);
        self.table.push_empty(LITERAL_CONTEXTS);
        let [last_table, second_table] = &LITERAL[mode];
        let counts = self.table.counts.as_mut_slice();
        literals.runs(|run, [mut last, mut second]| {
            for &byte in run {
                let id = last_table[usize::from(last)] | second_table[usize::from(second)];
                counts[usize::from(id) << 8 | usize::from(byte)] += 1;
                (last, second) = (byte, last);
            }
        });
        self.table.update_stats();
    }
}
