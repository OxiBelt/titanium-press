//! Chooses which literals share prefix codes by the two bytes before them.

use alloc::vec::Vec;
use core::ops::Range;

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
    /// The number of literals.
    pub(super) count: usize,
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

/// About how many literals are looked at to group the contexts, and which
/// part of them to choose the context mode.
const SAMPLE: usize = 1 << 16;
const MODE_PART: usize = 4;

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
    /// Where the literals are that are looked at.
    sample: Vec<Range<usize>>,
    table: Table,
    clusters: Clusters,
}

impl ContextChooser {
    /// Chooses the mode and at most `most` groups.
    pub(super) fn choose(&mut self, literals: Literals<'_>, most: usize) -> Grouping {
        let stride = literals.count / SAMPLE + 1;
        self.take_sample(literals, stride);
        let mut best = (u64::MAX, 0);
        for mode in 0..LITERAL.len() {
            self.count(literals.data, mode, MODE_PART, stride);
            let cost = self.table.stats.iter().map(Stats::cost).sum();
            if cost < best.0 {
                best = (cost, mode);
            }
        }
        let (_, mode) = best;
        self.count(literals.data, mode, 1, stride);
        self.table.remove_unused();
        self.clusters.run(&mut self.table, 8 * BIT, most);
        let left = &self.clusters.left;
        let group = |name: u16| left.iter().position(|&n| n == name).unwrap_or(0) as u8;
        Grouping {
            mode: mode as u8,
            group_of: core::array::from_fn(|id| group(self.clusters.names[id])),
        }
    }

    /// Takes one of `stride` pieces of the literals.
    fn take_sample(&mut self, literals: Literals<'_>, stride: usize) {
        /// The most literals of a piece.
        const PIECE: usize = 64;
        self.sample.clear();
        let mut wait = 0;
        let mut at = literals.start;
        for command in literals.commands {
            let end = at + command.insert as usize;
            while at < end {
                let piece = at..end.min(at + PIECE);
                at = piece.end;
                if wait == 0 {
                    self.sample.push(piece);
                    wait = stride;
                }
                wait -= 1;
            }
            at = end + command.output as usize;
        }
    }

    /// Counts the literals of each context with a mode, in one of `part`
    /// pieces of the sample.
    fn count(&mut self, data: &[u8], mode: usize, part: usize, stride: usize) {
        self.table.reset(256, 1);
        self.table.push_empty(LITERAL_CONTEXTS);
        let [last_table, second_table] = &LITERAL[mode];
        let counts = self.table.counts.as_mut_slice();
        for piece in self.sample.iter().step_by(part) {
            let before = |distance| piece.start.checked_sub(distance).map_or(0, |at| data[at]);
            let [mut last, mut second] = [before(1), before(2)];
            for &byte in &data[piece.clone()] {
                let id = last_table[usize::from(last)] | second_table[usize::from(second)];
                counts[usize::from(id) << 8 | usize::from(byte)] += 1;
                (last, second) = (byte, last);
            }
        }
        // So the descriptions of the prefix codes keep their weight.
        for count in counts {
            *count *= (stride * part) as u32;
        }
        self.table.update_stats();
    }
}
