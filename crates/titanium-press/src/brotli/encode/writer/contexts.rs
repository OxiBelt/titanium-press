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

/// About how many literals are looked at to choose the context mode, and to
/// group the contexts.
const MODE_SAMPLE: usize = 1 << 14;
const SAMPLE: usize = 1 << 16;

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
    clusters: Clusters,
}

impl ContextChooser {
    /// Chooses at most `most` groups for `count` literals.
    pub(super) fn choose(&mut self, literals: Literals<'_>, count: usize, most: usize) -> Grouping {
        let stride = count / MODE_SAMPLE + 1;
        let mut best = (u64::MAX, 0);
        for mode in 0..LITERAL.len() {
            self.count(literals, mode, stride);
            let cost = self.table.stats.iter().map(Stats::cost).sum();
            if cost < best.0 {
                best = (cost, mode);
            }
        }
        let (_, mode) = best;
        self.count(literals, mode, count / SAMPLE + 1);
        self.table.remove_unused();
        self.clusters.run(&mut self.table, 8 * BIT, most);
        let left = &self.clusters.left;
        let group = |name: u16| left.iter().position(|&n| n == name).unwrap_or(0) as u8;
        Grouping {
            mode: mode as u8,
            group_of: core::array::from_fn(|id| group(self.clusters.names[id])),
        }
    }

    /// Counts the literals of each context with a mode, in one of `stride`
    /// pieces.
    fn count(&mut self, literals: Literals<'_>, mode: usize, stride: usize) {
        /// The number of literals of a piece.
        const PIECE: usize = 64;
        self.table.reset(256, 1);
        self.table.push_empty(LITERAL_CONTEXTS);
        let [last_table, second_table] = &LITERAL[mode];
        let counts = self.table.counts.as_mut_slice();
        let mut number = 0usize;
        literals.runs(|run, before| {
            for (piece, bytes) in run.chunks(PIECE).enumerate() {
                number += 1;
                if !number.is_multiple_of(stride) {
                    continue;
                }
                let at = piece * PIECE;
                let [mut last, mut second] = match at {
                    0 => before,
                    _ => [run[at - 1], run[at - 2]],
                };
                for &byte in bytes {
                    let id = last_table[usize::from(last)] | second_table[usize::from(second)];
                    counts[usize::from(id) << 8 | usize::from(byte)] += 1;
                    (last, second) = (byte, last);
                }
            }
        });
        // So the descriptions of the prefix codes keep their weight.
        for count in counts {
            *count *= stride as u32;
        }
        self.table.update_stats();
    }
}
