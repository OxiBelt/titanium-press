//! The matches at every position, for the levels with the smallest output.
//!
//! Matches of 4 bytes and more come from binary trees ([`crate::trees`]),
//! which find the nearest one of nearly every length in the whole window,
//! and those of 3 bytes from a table with the last position of each hash.
//!
//! The trees go on from one segment to the next, so they work with
//! positions in the frame. These have 32 bits, and a frame has no limit. So
//! position 0 moves on every [`EPOCH`] bytes, always before the same
//! segments, and with it all positions in the trees.

use alloc::vec::Vec;

use super::block::BlockWriter;
use super::blocks::{Blocks, Part};
use super::level::{Config, Rounds, Strategy, Trees};
use super::matches::{Parse, load_u32};
use super::optimal::{Choices, Finder};
use crate::trees::{Input, Layout, Limits, Lists, Reader, Tree};

/// How many bytes of a string the trees may read. So many have to follow a
/// segment, unless the frame ends.
pub(super) const TEXT: usize = 264;

/// The longest match that the trees look for.
pub(super) const MAX_NICE: u32 = TEXT as u32 - 8;

/// Position 0 is at a multiple of this in the frame.
const EPOCH: u64 = if cfg!(any(test, fuzzing)) {
    1 << 15
} else {
    1 << 30
};

/// The offset in the frame of position 0, for the segment that starts at
/// `offset`.
pub(super) const fn epoch(offset: u64, window: u32) -> u64 {
    let oldest = offset.saturating_sub(window as u64);
    oldest - oldest % EPOCH
}

impl Config {
    /// The limits of the trees and their layout, if the strategy has trees.
    pub(super) fn trees(&self) -> (Limits, Layout) {
        let (depth, nice) = match self.strategy {
            Strategy::Trees(Trees { depth, rounds }) => (depth, rounds.nice),
            _ => (0, 0),
        };
        let limits = Limits {
            window: self.history.min(1 << self.window) as u32,
            depth,
            nice: nice.min(MAX_NICE) as usize,
        };
        (limits, Layout::new(1 << self.table))
    }
}

/// Up to where the trees can take the positions of a part that ends at
/// `end`. A string of a position near the end of the data can only be
/// compared in full when more of the input is there, unless there is none.
fn insert_end(data: &[u8], end: usize, last: bool) -> usize {
    if last {
        end
    } else {
        end.min(data.len().saturating_sub(TEXT - 1))
    }
}

/// The trees of the encoder of one thread, and its parser.
#[derive(Clone, Debug)]
pub(super) struct Forest {
    limits: Limits,
    layout: Layout,
    trees: Vec<Tree>,
    /// The offset in the frame of position 0.
    epoch: u64,
    /// The positions that the trees have.
    found: u32,
    lists: Lists,
    /// Whether the lists are from other trees.
    lent: bool,
    threes: Threes,
    blocks: Blocks,
}

impl Forest {
    pub(super) fn new(limits: Limits, layout: Layout) -> Self {
        let mut trees = Vec::new();
        trees.resize_with(layout.parts(), Tree::default);
        Self {
            limits,
            layout,
            trees,
            epoch: 0,
            found: 0,
            lists: Lists::default(),
            lent: false,
            threes: Threes::new(limits.window),
            blocks: Blocks::new(),
        }
    }

    /// Starts the segment at `offset` in the frame.
    pub(super) fn start(&mut self, offset: u64) {
        self.blocks.reset();
        if offset == 0 {
            for tree in &mut self.trees {
                tree.reset(self.layout);
            }
            (self.epoch, self.found) = (0, 0);
            self.threes.reset();
            return;
        }
        let epoch = epoch(offset, self.limits.window);
        if epoch != self.epoch {
            let by = (epoch - self.epoch) as u32;
            for tree in &mut self.trees {
                tree.rebase((offset - self.epoch) as u32, self.limits.window, by);
            }
            self.epoch = epoch;
            self.found -= by;
            self.threes.reset();
        }
    }

    /// Appends the blocks for `part`, which starts at `offset` in the frame.
    pub(super) fn write(
        &mut self,
        part: Part<'_>,
        offset: u64,
        rounds: &Rounds,
        parse: &mut Parse,
        writer: &mut BlockWriter,
        out: &mut Vec<u8>,
    ) {
        let (blocks, found) = self.search(part, offset);
        blocks.write(part, rounds, &found, parse, writer, out);
    }

    /// Finds the matches of a part, ready for parsing.
    pub(super) fn search(&mut self, part: Part<'_>, offset: u64) -> (&mut Blocks, Found<'_>) {
        let start = (offset - self.epoch) as u32;
        let base = start - part.start as u32;
        if !self.lent {
            self.insert(part, base);
        }
        self.threes.find(part.data, base, part.start, part.end);
        let found = Found {
            reader: Reader::new(&self.lists, false),
            threes: &self.threes.offsets,
            position: start,
        };
        (&mut self.blocks, found)
    }

    /// Adds the positions of `part` to the trees and finds their matches. The
    /// first byte of the data has the position `base`.
    fn insert(&mut self, part: Part<'_>, base: u32) {
        let to = base + insert_end(part.data, part.end, part.whole) as u32;
        let end = base + part.end as u32;
        let start = base + part.start as u32;
        let input = Input {
            data: part.data,
            base,
            limits: self.limits,
            layout: self.layout,
            report: start,
            unfinished: to,
            tail: start,
        };
        self.lists.start(self.layout, input, self.found, end);
        self.found = self.found.max(to);
        for (part, tree) in self.trees.iter_mut().enumerate() {
            let list = &mut self.lists.parts[part];
            tree.insert::<TEXT, 2>(input, &self.lists.order, part, list);
        }
    }

    /// Takes the matches of the segment at `offset` in the frame, which other
    /// trees have found. Those here stay as they are.
    #[cfg(feature = "std")]
    pub(super) fn lend(&mut self, offset: u64, lists: Lists) {
        self.blocks.reset();
        self.threes.reset();
        self.epoch = epoch(offset, self.limits.window);
        (self.lists, self.lent) = (lists, true);
    }

    /// Gives these back.
    #[cfg(feature = "std")]
    pub(super) fn give_back(&mut self) -> Lists {
        self.lent = false;
        core::mem::take(&mut self.lists)
    }
}

/// The matches of a part, position by position.
#[derive(Clone)]
pub(super) struct Found<'a> {
    reader: Reader<'a>,
    /// The offset of the nearest match of 3 bytes at each position, or 0.
    threes: &'a [u32],
    position: u32,
}

impl Finder for Found<'_> {
    #[inline(always)]
    fn next(&mut self) -> Choices<'_> {
        let position = self.position;
        self.position += 1;
        let three = match self.threes {
            [three, rest @ ..] => {
                self.threes = rest;
                *three
            }
            [] => 0,
        };
        Choices {
            three,
            matches: self.reader.matches(position).as_chunks().0,
        }
    }

    fn skip(&mut self, count: usize) {
        for _ in 0..count {
            self.next();
        }
    }
}

/// Finds matches of 3 bytes.
#[derive(Clone, Debug)]
pub(super) struct Threes {
    /// The last position of each hash plus one, or 0.
    table: Vec<u32>,
    /// The next position.
    next: u32,
    offsets: Vec<u32>,
    /// The largest offset.
    reach: u32,
}

impl Threes {
    /// A match of 3 bytes farther away hardly ever takes fewer bits than the
    /// literals.
    const REACH: u32 = 1 << 17;
    /// The logarithm of the size of the table.
    const LOG: u32 = 16;

    pub(super) fn new(window: u32) -> Self {
        Self {
            table: Vec::new(),
            next: 0,
            offsets: Vec::new(),
            reach: window.min(Self::REACH),
        }
    }

    /// Forgets all positions.
    fn reset(&mut self) {
        self.table.clear();
    }

    /// Finds the matches from `start` to `end` in the data, whose first byte
    /// has the position `base`. What it finds only depends on the bytes
    /// within the reach.
    pub(super) fn find(&mut self, data: &[u8], base: u32, start: usize, end: usize) {
        let first = base + start as u32;
        if self.table.is_empty() || !(first.saturating_sub(4)..=first).contains(&self.next) {
            self.table.clear();
            self.table.resize(1 << Self::LOG, 0);
            self.next = base.max(first.saturating_sub(self.reach));
        }
        self.offsets.clear();
        self.offsets.resize(end - start, 0);
        // Four bytes are loaded.
        let to = end.min(data.len().saturating_sub(3));
        for at in (self.next - base) as usize..to {
            let bytes = load_u32(data, at) << 8;
            let hash = bytes.wrapping_mul(0x9E37_79B1) >> (32 - Self::LOG);
            let position = base + at as u32;
            let earlier = &mut self.table[hash as usize % (1 << Self::LOG)];
            let offset = position + 1 - *earlier;
            if at >= start
                && offset <= self.reach
                && *earlier > base
                && load_u32(data, at - offset as usize) << 8 == bytes
            {
                self.offsets[at - start] = offset;
            }
            *earlier = position + 1;
        }
        self.next = self.next.max(base + to as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::super::segment::tests::sample;
    use super::*;
    use crate::trees::tests::naive;

    #[test]
    fn epochs_start_before_the_window() {
        for window in [1 << 12, 20_000, 1 << 15] {
            let mut last = 0;
            for offset in (0..500_000).step_by(5000) {
                let epoch = epoch(offset, window);
                assert!(epoch.is_multiple_of(EPOCH) && epoch >= last);
                assert!(epoch + u64::from(window) <= offset || epoch == 0);
                assert!(offset - epoch <= EPOCH + u64::from(window));
                last = epoch;
            }
            assert!(last > 0);
        }
        // Far less than the 32 bits of a position.
        assert!(epoch(u64::MAX, 1 << 27) > u64::MAX - (1 << 28));
    }

    /// The nearest match of 3 bytes for `data[at..]`.
    fn nearest(data: &[u8], at: usize, reach: usize) -> Option<usize> {
        let own = data.get(at..at + 3)?;
        (1..=reach.min(at)).find(|&offset| &data[at - offset..at - offset + 3] == own)
    }

    #[test]
    fn matches_of_three_bytes() {
        let data = crate::trees::tests::sample(30_000, 5);
        let mut threes = Threes::new(3000);
        let ends = [1, 2, 5000, 5001, 20_000, 30_000];
        let (mut start, mut all) = (0, Vec::new());
        for end in ends {
            threes.find(&data, 0, start, end);
            assert_eq!(threes.offsets.len(), end - start);
            all.extend_from_slice(&threes.offsets);
            start = end;
        }
        // The last bytes are not looked at.
        for (at, &offset) in all[..data.len() - 3].iter().enumerate() {
            assert_eq!(nearest(&data, at, 3000).unwrap_or(0), offset as usize);
        }
        // Another one that starts there finds the same.
        for base in [2000, 9000] {
            let mut later = Threes::new(3000);
            later.find(&data[base..], base as u32, 12_000 - base, 13_000 - base);
            assert_eq!(later.offsets, all[12_000..13_000]);
        }
    }

    #[test]
    fn a_forest_finds_the_nearest_matches() {
        const WINDOW: usize = 3000;
        let mut data = sample(40_000);
        data.extend_from_within(35_000..);
        let limits = Limits {
            window: WINDOW as u32,
            depth: u32::MAX,
            nice: 200,
        };
        let mut forest = Forest::new(limits, Layout::new(1 << 16));
        assert_eq!(forest.trees.len(), 2);
        let rounds = Rounds {
            nice: 200,
            guess: false,
            repeats: 0,
        };
        let (mut parse, mut writer) = (Parse::new(), BlockWriter::new());
        // Two parts for each segment.
        for start in (0..data.len()).step_by(10_000) {
            forest.start(start as u64);
            let from = start.saturating_sub(WINDOW);
            for (at, end) in [(start, start + 3000), (start + 3000, start + 10_000)] {
                let end = end.min(data.len());
                let to = data.len().min(end + TEXT);
                let part = Part {
                    data: &data[from..to],
                    start: at - from,
                    end: end - from,
                    window: WINDOW,
                    whole: to == data.len(),
                };
                let mut out = Vec::new();
                forest.write(part, at as u64, &rounds, &mut parse, &mut writer, &mut out);
                let mut found = Found {
                    reader: Reader::new(&forest.lists, false),
                    threes: &forest.threes.offsets,
                    position: (at as u64 - forest.epoch) as u32,
                };
                for at in at..end {
                    let expected = naive(&data, at, WINDOW, 4, 200);
                    let matches = found.next().matches.iter();
                    let matches = matches.map(|&[len, distance]| (len as usize, distance));
                    assert!(matches.eq(expected), "{at}");
                }
            }
        }
        assert!(forest.epoch > 0);
    }
}
