//! Chooses where blocks end if the options have a budget for them.
//!
//! Several threads can decode a stream only if it has several blocks, and a
//! block cannot refer to the data before it. What that costs depends on the
//! place: next to nothing between two unlike files of an archive, and often
//! a hundred times as much in the middle of one. So the input is scanned
//! first for what a cut would cost at every MiB. Then the cuts are those
//! that make the longest block as short as possible for the space that they
//! may take. A decoder with a thread for each block needs the time of the
//! longest one, and with fewer threads less than twice the time that any
//! other cuts for the same space would allow.

mod scan;

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;

use scan::{Estimate, UNIT, scan};

/// The most bytes that a block of less than 32 GiB takes besides its chunks:
/// the header, the end marker, the padding, the check and its record in the
/// index.
const CONTAINER: u64 = 66;

/// A decoder needs about as long to write so many bytes as to decode one of
/// its input.
const OUTPUT: u64 = 32;

/// Divides `input` into blocks of up to `longest` bytes. Unless this needs
/// more cuts, they cost up to about `budget` ten-thousandths of the output.
/// Matches reach up to `window` bytes back.
pub(super) fn choose(
    input: &[u8],
    window: usize,
    budget: u16,
    longest: usize,
    threads: usize,
) -> Vec<&[u8]> {
    let estimate = scan(input, window, threads);
    let all: u64 = estimate.sizes.iter().sum();
    let plan = Plan::new(&estimate, input.len(), longest / UNIT);
    let cuts = plan.cuts(all * u64::from(budget) / 10_000);
    let mut start = 0;
    let ends = cuts.iter().map(|cut| cut * UNIT).chain([input.len()]);
    ends.map(|end| &input[mem::replace(&mut start, end)..end])
        .collect()
}

/// What cuts between the units of an input cost, and what they are good for.
struct Plan {
    /// How long a decoder needs for all units before each one, and at the
    /// end for all of them.
    work: Vec<u64>,
    /// What a cut before each unit costs.
    costs: Vec<u64>,
    /// The most units that a block can have.
    longest: usize,
}

impl Plan {
    fn new(estimate: &Estimate, len: usize, longest: usize) -> Self {
        let mut work = vec![0];
        let mut all = 0;
        for (number, coded) in estimate.coded.iter().enumerate() {
            let output = UNIT.min(len - number * UNIT) as u64;
            all += coded + output / OUTPUT;
            work.push(all);
        }
        // The losses do not have what it costs to learn the probabilities
        // again. The first few KiB of output behind a cut, which can be in a
        // later unit, take some 100 bytes more, and it is more where a unit
        // is hard to compress.
        let mut ahead = 0;
        let units = estimate.losses.iter().zip(&estimate.coded);
        let cost = |(loss, &coded): (&u64, &u64)| {
            ahead = 2048.min(ahead + coded);
            loss + CONTAINER + (ahead / 4).max(coded / 256)
        };
        let mut costs: Vec<_> = units.rev().map(cost).collect();
        costs.reverse();
        Self {
            work,
            costs,
            longest,
        }
    }

    /// The cuts for which the block with the most work has as little as
    /// possible, up to a thousandth, if all of them cost up to `budget`
    /// together. The units before which there is a cut are returned.
    fn cuts(&self, budget: u64) -> Vec<usize> {
        let all = self.work.last().copied().unwrap_or(0);
        let (_, needed) = self.cheapest(all).unwrap_or_default();
        let mut cuts = needed.clone();
        let (mut low, mut high) = (0, all);
        while high - low > 1.max(high / 1024) {
            let most = u64::midpoint(low, high);
            match self.cheapest(most) {
                Some((cost, found)) if cost <= budget => (high, cuts) = (most, found),
                _ => low = most,
            }
        }
        // It is not worth a cut to save a decoder a quarter of the time.
        if high > all / 4 * 3 { needed } else { cuts }
    }

    /// The cuts that cost the least together if no block may have more work
    /// than `most`, and what they cost. There are none if a unit alone has
    /// more.
    fn cheapest(&self, most: u64) -> Option<(u64, Vec<usize>)> {
        let count = self.costs.len();
        // For a cut before each unit, what it costs together with the ones
        // before it, and where the last of these is.
        let mut best = vec![(0, 0)];
        // The cuts that can be the last one before a later one, in order.
        // Each costs more than those before it.
        let mut open = VecDeque::from([0]);
        for at in 1..=count {
            while let Some(&first) = open.front()
                && (self.work[at] - self.work[first] > most || at - first > self.longest)
            {
                open.pop_front();
            }
            let &last = open.front()?;
            let own = self.costs.get(at).copied().unwrap_or(0);
            let cost = best[last].0 + own;
            best.push((cost, last));
            while open.back().is_some_and(|&other| best[other].0 >= cost) {
                open.pop_back();
            }
            open.push_back(at);
        }
        let (cost, mut last) = best[count];
        let mut cuts = Vec::new();
        while last != 0 {
            cuts.push(last);
            last = best[last].1;
        }
        cuts.reverse();
        Some((cost, cuts))
    }
}

#[cfg(test)]
mod tests;
