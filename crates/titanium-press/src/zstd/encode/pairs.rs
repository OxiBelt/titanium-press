//! The matches at every position, for the optimal parser of the lower levels
//! that have one.
//!
//! There are two sets of [`Rows`]: one for matches of a few bytes, and one
//! for those of at least [`LONG`] bytes, which it finds much farther back. A
//! short match is worth something only if it is nearer than all long ones, so
//! most of the search is among the latter.

use alloc::vec::Vec;

use super::block::BlockWriter;
use super::blocks::{Blocks, Part};
use super::level::Rounds;
use super::matches::{LOAD, Parse, common, load_u32};
use super::optimal::{Choices, Finder};
use super::rows::Rows;

/// The bytes of the hash for short matches, and for long ones.
const SHORT: u32 = 5;
const LONG: u32 = 8;

/// The matches at a position end with one of this length, if they are inside
/// of a match that was long enough to look no further.
const REST: usize = 5;

/// How far to look among the rows for short matches and for long ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Depths {
    pub(super) short: u32,
    pub(super) long: u32,
}

#[derive(Clone, Debug)]
pub(super) struct Pairs {
    short: Rows<16>,
    long: Rows<64>,
    /// Where the matches of each position end, with a 0 before the first.
    ends: Vec<u32>,
    /// The length of each match and its offset less one.
    matches: Vec<[u32; 2]>,
    blocks: Blocks,
}

impl Pairs {
    /// Rows with `1 << short` and `1 << long` positions.
    pub(super) fn new(short: u32, long: u32) -> Self {
        Self {
            short: Rows::new(short),
            long: Rows::new(long),
            ends: Vec::new(),
            matches: Vec::new(),
            blocks: Blocks::new(),
        }
    }

    /// Starts a segment, as [`Rows::start`].
    pub(super) fn start(&mut self, by: Option<usize>) {
        self.short.start(by);
        self.long.start(by);
        self.blocks.reset();
    }

    /// Appends the blocks for `part`, which ends where the data does.
    pub(super) fn write(
        &mut self,
        part: Part<'_>,
        depths: Depths,
        rounds: &Rounds,
        parse: &mut Parse,
        writer: &mut BlockWriter,
        out: &mut Vec<u8>,
    ) {
        let (blocks, found) = self.search(part, depths, rounds);
        blocks.write(part, rounds, &found, parse, writer, out);
    }

    /// Finds the matches of a part, ready for parsing.
    pub(super) fn search(
        &mut self,
        part: Part<'_>,
        depths: Depths,
        rounds: &Rounds,
    ) -> (&mut Blocks, Found<'_>) {
        let low = part.end.saturating_sub(part.window);
        self.find(part.data, part.start, low, depths, rounds.nice as usize);
        let found = Found {
            ends: &self.ends,
            matches: &self.matches,
        };
        (&mut self.blocks, found)
    }

    /// Finds the matches of the block `data[start..]`, from `low` on. Inside
    /// of a match of `nice` bytes there is no other than its rest.
    fn find(&mut self, data: &[u8], start: usize, low: usize, depths: Depths, nice: usize) {
        self.ends.clear();
        self.matches.clear();
        self.ends.push(0);
        let limit = data.len().saturating_sub(LOAD);
        let mut long = [0; 64];
        let mut short = [0; 16];
        let mut found = [[0; 2]; 64];
        let mut at = start;
        while at < limit {
            let count = self
                .long
                .visit::<LONG>(data, at, low, depths.long, &mut long);
            let mut n = 0;
            let mut longest = LONG as usize - 1;
            for &earlier in &long[..count] {
                let len = longer(data, earlier as usize, at, longest);
                if len > longest {
                    longest = len;
                    found[n % 64] = [len as u32, at as u32 - earlier - 1];
                    n += 1;
                    if at + len == data.len() {
                        break;
                    }
                }
            }
            let low = if n > 0 {
                at - found[0][1] as usize
            } else {
                low
            };
            let count = self
                .short
                .visit::<SHORT>(data, at, low, depths.short, &mut short);
            let first = self.matches.len();
            let mut best = 3;
            for &earlier in &short[..count] {
                let distance = at as u32 - earlier - 1;
                if best >= LONG as usize - 1 {
                    break;
                }
                let len = longer(data, earlier as usize, at, best);
                if len > best {
                    best = len;
                    self.matches.push([len as u32, distance]);
                }
            }
            for &[len, distance] in &found[..n.min(64)] {
                if len as usize > best {
                    self.matches.push([len, distance]);
                }
            }
            self.ends.push(self.matches.len() as u32);
            at += 1;
            // To compare the rest again at every position would take far too
            // long, whichever rows have found the match.
            if let Some(&[len, distance]) = self.matches[first..].last()
                && len as usize >= nice
            {
                for len in (REST as u32..len).rev().take(limit - at) {
                    self.matches.push([len, distance]);
                    self.ends.push(self.matches.len() as u32);
                    at += 1;
                }
            }
        }
        self.short.catch_up::<SHORT>(data, limit);
        self.long.catch_up::<LONG>(data, limit);
        let size = data.len() - start;
        self.ends.resize(size + 1, self.matches.len() as u32);
    }
}

/// The length of the match between `earlier` and `at`, if it is more than
/// `known`, which is at least 3, or else 0.
#[inline(always)]
fn longer(data: &[u8], earlier: usize, at: usize, known: usize) -> usize {
    let tail = known - 3;
    if at + known < data.len() && load_u32(data, earlier + tail) == load_u32(data, at + tail) {
        common(data, earlier, at)
    } else {
        0
    }
}

/// Reads the matches of a block position by position.
#[derive(Clone, Copy, Debug)]
pub(super) struct Found<'a> {
    /// Where the matches of the position before end, and those of all others
    /// from the next one on.
    ends: &'a [u32],
    matches: &'a [[u32; 2]],
}

impl Finder for Found<'_> {
    #[inline(always)]
    fn next(&mut self) -> Choices<'_> {
        let [start, end, ..] = *self.ends else {
            return Choices {
                three: 0,
                matches: &[],
            };
        };
        self.ends = &self.ends[1..];
        Choices {
            three: 0,
            matches: &self.matches[start as usize..end as usize],
        }
    }

    fn skip(&mut self, count: usize) {
        self.ends = &self.ends[count..];
    }
}

#[cfg(test)]
mod tests {
    use super::super::segment::tests::sample;
    use super::*;

    const DEPTHS: Depths = Depths { short: 8, long: 30 };

    fn found(pairs: &Pairs) -> Vec<Vec<[u32; 2]>> {
        let mut found = Found {
            ends: &pairs.ends,
            matches: &pairs.matches,
        };
        let count = pairs.ends.len() - 1;
        let lists = (0..count).map(|_| found.next().matches.to_vec()).collect();
        assert!(found.next().matches.is_empty());
        lists
    }

    #[test]
    fn matches_are_real_and_get_longer() {
        let data = sample(60_000);
        for (start, low, nice) in [(0, 0, 30), (20_000, 0, 200), (40_000, 30_000, 4000)] {
            let mut pairs = Pairs::new(12, 13);
            pairs.find(&data, start, low, DEPTHS, nice);
            let lists = found(&pairs);
            assert_eq!(lists.len(), data.len() - start);
            let mut longest = 0;
            for (at, list) in (start..).zip(lists) {
                let mut before = [4, 0];
                for [len, distance] in list {
                    let earlier = at.checked_sub(distance as usize + 1).unwrap();
                    assert!(earlier >= low && len as usize <= data.len() - at);
                    assert_eq!(common(&data, earlier, at), len as usize);
                    assert!(len > before[0] && distance >= before[1], "{at}");
                    before = [len, distance + 1];
                    longest = longest.max(len);
                }
            }
            assert!(longest > 2000, "{start} {low} {nice}: {longest}");
        }
    }

    #[test]
    fn the_nearest_match_comes_first() {
        // Two long matches, and a short one that is nearer.
        let mut data = b"0123456789abcdefgh, ..".to_vec();
        data.extend_from_slice(b"0123456789abc, 01234, -");
        let at = data.len();
        data.extend_from_slice(b"0123456789abcdefgh, and more");
        let mut pairs = Pairs::new(10, 10);
        pairs.find(&data, at, 0, DEPTHS, 100);
        let expected = [[5, 7], [13, 22], [20, 44]];
        assert_eq!(found(&pairs)[0], expected);
        // A match is long enough to look no further.
        pairs = Pairs::new(10, 10);
        pairs.find(&data, at, 0, DEPTHS, 20);
        let lists = found(&pairs);
        assert_eq!(lists[0], expected);
        assert_eq!(lists[1], [[19, 44]]);
        assert_eq!(lists[15], [[5, 44]]);
        assert!(lists[16].is_empty());
    }

    #[test]
    fn a_long_match_of_the_short_rows_ends_the_search_too() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut noise = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        };
        let mut data: Vec<u8> = (0..8000).map(|_| noise()).collect();
        // One that is nearer than the rest of the long one.
        data.copy_within(1000..1006, 6000);
        data.extend_from_within(..3000);
        // The long rows are too few to have the start still.
        let mut pairs = Pairs::new(16, 10);
        pairs.find(&data, 8000, 0, DEPTHS, 100);
        let lists = found(&pairs);
        for (at, list) in lists[..2900].iter().enumerate() {
            assert_eq!(list, &[[3000 - at as u32, 7999]], "{at}");
        }
    }
}
