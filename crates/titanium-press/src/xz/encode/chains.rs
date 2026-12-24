//! Finds matches with hash chains, for the fast levels.
//!
//! Each segment has an index of its own: every position links to the latest
//! one before it in the segment with the same hash of 4 bytes, and a table
//! has the last position of each hash. A search follows the links and goes
//! on in the index of the segment before, through that table. So it meets
//! the same positions as in a single chain, and yet the indexes of all
//! segments can be made at the same time.

use alloc::vec::Vec;
use core::mem;

use super::matches::{Matches, Source};
use super::trees::{common, read};

/// The index of a segment. Positions are stored plus one, and 0 is none.
#[derive(Debug, Default)]
pub(super) struct Index {
    first: u32,
    links: Vec<u32>,
    last: Vec<u32>,
}

#[inline(always)]
fn hash(bytes: [u8; 4], log: u32) -> usize {
    (u32::from_le_bytes(bytes).wrapping_mul(0x9E37_79B1) >> (32 - log)) as usize
}

impl Index {
    /// Makes the index of the positions from `first` to `end`. The first
    /// byte of `data` has the position `base`. Every index of a block has
    /// a table of the same size, `1 << log`.
    pub(super) fn make(&mut self, data: &[u8], base: u32, first: u32, end: u32, log: u32) {
        self.first = first;
        self.last.clear();
        self.last.resize(1 << log, 0);
        self.links.clear();
        self.extend(data, base, end);
    }

    /// Adds the positions from the end of the index to `end`.
    pub(super) fn extend(&mut self, data: &[u8], base: u32, end: u32) {
        let first = self.end();
        let log = self.last.len().ilog2();
        let last = &mut self.last;
        let links = data[(first - base) as usize..].array_windows();
        self.links.extend(
            links
                .zip(first..end)
                .map(|(&bytes, position)| mem::replace(&mut last[hash(bytes, log)], position + 1)),
        );
    }

    /// The first position of the index.
    pub(super) fn first(&self) -> u32 {
        self.first
    }

    /// The position after the last one of the index: up to 3 before the end
    /// of the data that was there, because a hash takes 4 bytes.
    pub(super) fn end(&self) -> u32 {
        self.first + self.links.len() as u32
    }
}

/// The indexes that a segment can need: its own and those before it as far
/// as the dictionary reaches, the latest last.
pub(super) struct Chains<'a> {
    pub(super) indexes: Vec<&'a Index>,
    pub(super) dictionary: u32,
    pub(super) depth: u32,
}

impl Chains<'_> {
    /// Adds the matches at `at` that are longer than those that `matches`
    /// has.
    #[inline(always)]
    pub(super) fn search(
        &self,
        source: Source<'_>,
        at: usize,
        limit: usize,
        matches: &mut Matches,
    ) {
        let block = source.block;
        let Some(bytes) = read::<4>(block, at) else {
            return;
        };
        let Some((mut index, mut earlier)) = self.indexes.split_last() else {
            return;
        };
        let position = source.base + at as u32;
        let Some(&(mut link)) = index.links.get((position - index.first) as usize) else {
            return;
        };
        let nice = source.nice.min(limit);
        let reach = self.dictionary.min(at as u32);
        let mut best = matches.longest().0.max(3);
        let mut depth = self.depth;
        loop {
            while link == 0 {
                let Some((next, rest)) = earlier.split_last() else {
                    return;
                };
                (index, earlier) = (next, rest);
                if position - index.end() >= reach {
                    return;
                }
                link = index.last[hash(bytes, index.last.len().ilog2())];
            }
            let distance = position + 1 - link;
            if distance > reach || depth == 0 {
                return;
            }
            depth -= 1;
            let older = at - distance as usize;
            // Only a longer match counts, so look at its last byte first.
            if best < limit && block[older + best] == block[at + best] {
                let len = common(block, older, at, 0, limit);
                if len > best {
                    best = len;
                    matches.push(len, distance - 1);
                    if len >= nice {
                        return;
                    }
                }
            }
            link = index.links[(link - 1 - index.first) as usize];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::matches::tests::{naive, sample};
    use super::*;

    #[test]
    fn a_search_without_a_limit_finds_the_nearest_matches() {
        let data = sample(2000, 11);
        let ends = &[400, 401, 1500, 2000];
        // One index for all positions, one for each part, and one for all
        // parts, to which the later ones are added.
        for (dictionary, ends, apart) in [
            (5000, &ends[3..], true),
            (500, ends, true),
            (500, ends, false),
        ] {
            let mut indexes = Vec::new();
            let mut start = 0;
            for &end in ends {
                match indexes.last_mut() {
                    Some(index) if !apart => Index::extend(index, &data, 0, end),
                    _ => {
                        let mut index = Index::default();
                        index.make(&data, 0, start, end, 10);
                        indexes.push(index);
                    }
                }
                assert_eq!(indexes[indexes.len() - 1].end(), end.min(1997));
                let source = Source {
                    block: &data,
                    end: end as usize,
                    nice: 273,
                    base: 0,
                };
                let chains = Chains {
                    indexes: indexes.iter().collect(),
                    dictionary,
                    depth: u32::MAX,
                };
                for at in start as usize..end as usize {
                    let limit = 100.min(data.len() - at);
                    let mut matches = Matches::NONE;
                    chains.search(source, at, limit, &mut matches);
                    let found: Vec<_> = (0..matches.count()).map(|k| matches.get(k)).collect();
                    let exact = naive(&data, at, dictionary as usize, 4, limit);
                    assert_eq!(found, exact, "{at} of {dictionary}");
                }
                start = end;
            }
        }
    }
}
