//! What the parsers know about earlier data at a position.

use alloc::boxed::Box;

use super::model::{MAX_TREE_LEN, MIN_MATCH};
use super::trees::{common, read};

/// What a parser reads.
#[derive(Clone, Copy)]
pub(super) struct Source<'a> {
    /// The data, from the start of the block on or from a position before
    /// everything that a match can reach. Its length bounds what the
    /// matches are compared with.
    pub(super) block: &'a [u8],
    /// Where to stop. No token goes beyond it.
    pub(super) end: usize,
    /// The nice length.
    pub(super) nice: usize,
    /// The position that the first byte of `block` has for the search.
    pub(super) base: u32,
}

/// The matches at a position: each is longer than those before it and
/// farther back.
pub(super) struct Matches {
    count: usize,
    /// The length and the distance less one.
    all: [(usize, u32); MAX_TREE_LEN + 2],
}

impl Matches {
    pub(super) const NONE: Self = Self {
        count: 0,
        all: [(0, 0); MAX_TREE_LEN + 2],
    };

    /// Starts with the nearest short matches, for a place with `avail`
    /// bytes to the end.
    #[inline(always)]
    pub(super) fn start(&mut self, nearest: Nearest, avail: usize) {
        self.count = 0;
        if avail >= 3 && nearest.three != 0 {
            if nearest.two != 0 && nearest.two != nearest.three {
                self.push(2, nearest.two - 1);
            }
            self.push(3, nearest.three - 1);
        } else if avail >= 2 && nearest.two != 0 {
            self.push(2, nearest.two - 1);
        }
    }

    /// Adds a match unless it is not longer than those before it.
    #[inline(always)]
    pub(super) fn push(&mut self, len: usize, distance: u32) {
        if len >= MIN_MATCH
            && len > self.longest().0
            && let Some(entry) = self.all.get_mut(self.count)
        {
            *entry = (len, distance);
            self.count += 1;
        }
    }

    #[inline(always)]
    pub(super) fn count(&self) -> usize {
        self.count
    }

    #[inline(always)]
    pub(super) fn get(&self, index: usize) -> (usize, u32) {
        self.all[index]
    }

    /// The length and the distance less one of the longest match, or a
    /// length of 0.
    #[inline(always)]
    pub(super) fn longest(&self) -> (usize, u32) {
        match self.count {
            0 => (0, 0),
            count => self.all[count - 1],
        }
    }
}

/// The position at a distance less one before `at`, if there is one.
#[inline(always)]
pub(super) fn older(at: usize, distance: u32) -> Option<usize> {
    at.checked_sub(distance as usize)?.checked_sub(1)
}

/// How many bytes at `at` repeat those at a distance less one: 0, or from 2
/// to `limit`.
#[inline(always)]
pub(super) fn repeats(block: &[u8], at: usize, distance: u32, limit: usize) -> usize {
    match (older(at, distance), limit) {
        (Some(older), 2..) if block[older..older + 2] == block[at..at + 2] => {
            common(block, older, at, 2, limit)
        }
        _ => 0,
    }
}

const TWO_LOG: u32 = 12;
const THREE_LOG: u32 = 15;

/// The largest distance of a match of 2 bytes.
const TWO_REACH: u32 = 1 << 11;

/// The largest distance of a match of 3 bytes. A dictionary that is smaller
/// holds all of its block.
pub(super) const REACH: u32 = if cfg!(fuzzing) { 1 << 12 } else { 1 << 16 };

/// Finds the nearest matches of 2 and 3 bytes.
///
/// The searches with a hash find matches from 4 bytes on. Shorter ones pay
/// only if they are near, so two small tables of the latest positions are
/// enough. Their contents depend only on the bytes just before a position,
/// so that a parser that starts in the middle of a block fills them
/// quickly.
pub(super) struct Short {
    /// The latest position of each hash, plus `offset`.
    two: Box<[u32; 1 << TWO_LOG]>,
    three: Box<[u32; 1 << THREE_LOG]>,
    /// Makes everything of an earlier use too far away.
    offset: u32,
    /// More than all numbers in the tables.
    next: u32,
}

/// The distances of the nearest matches of 2 and 3 bytes, or 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Nearest {
    pub(super) two: u32,
    pub(super) three: u32,
}

impl Short {
    pub(super) fn new() -> Self {
        Self {
            two: Box::new([0; 1 << TWO_LOG]),
            three: Box::new([0; 1 << THREE_LOG]),
            offset: 0,
            next: 0,
        }
    }

    /// Forgets everything and adds the positions before `at` that can
    /// matter, for positions up to `end`.
    pub(super) fn start(&mut self, data: &[u8], at: usize, end: usize) {
        let first = at.saturating_sub(REACH as usize);
        let gap = REACH + 1;
        if self.next > u32::MAX - 2 * gap - (end - first) as u32 {
            self.two.fill(0);
            self.three.fill(0);
            self.next = 0;
        }
        self.offset = (self.next + gap).wrapping_sub(first as u32);
        self.next += gap + (end - first) as u32;
        for at in first..at {
            self.insert(data, at);
        }
    }

    /// Finds the same matches as another one from now on.
    pub(super) fn copy_from(&mut self, other: &Self) {
        self.two.copy_from_slice(&other.two[..]);
        self.three.copy_from_slice(&other.three[..]);
        (self.offset, self.next) = (other.offset, other.next);
    }

    #[inline(always)]
    fn slots(bytes: [u8; 4]) -> (usize, usize) {
        let bytes = u32::from_le_bytes(bytes);
        let two = (bytes << 16).wrapping_mul(0x9E37_79B1) >> (32 - TWO_LOG);
        let three = (bytes << 8).wrapping_mul(0x9E37_79B1) >> (32 - THREE_LOG);
        (two as usize, three as usize)
    }

    /// The number of a position in the tables.
    #[inline(always)]
    fn number(&self, at: usize) -> u32 {
        (at as u32).wrapping_add(self.offset)
    }

    /// Adds a position.
    #[inline(always)]
    pub(super) fn insert(&mut self, data: &[u8], at: usize) {
        if let Some(bytes) = read(data, at) {
            let (two, three) = Self::slots(bytes);
            self.two[two] = self.number(at);
            self.three[three] = self.number(at);
        }
    }

    /// Adds a position and finds the nearest matches there.
    #[inline(always)]
    pub(super) fn find(&mut self, data: &[u8], at: usize) -> Nearest {
        let Some(bytes) = read::<4>(data, at) else {
            return Nearest::default();
        };
        let (two, three) = Self::slots(bytes);
        let number = self.number(at);
        let two = number - core::mem::replace(&mut self.two[two], number);
        let three = number - core::mem::replace(&mut self.three[three], number);
        let mut nearest = Nearest::default();
        if two <= TWO_REACH && read(data, at - two as usize) == Some([bytes[0], bytes[1]]) {
            nearest.two = two;
        }
        if three <= REACH && read(data, at - three as usize) == Some([bytes[0], bytes[1], bytes[2]])
        {
            nearest.three = three;
        }
        nearest
    }
}

#[cfg(test)]
pub(super) mod tests {
    use alloc::vec::Vec;

    use super::*;

    /// Deterministic data of a few letters with many repeats.
    pub(in super::super) fn sample(len: usize, mut seed: u64) -> Vec<u8> {
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % bound
        };
        let mut data = Vec::with_capacity(len + 200);
        while data.len() < len {
            if next(6) == 0 && !data.is_empty() {
                let from = next(data.len());
                for at in from..from + 2 + next(90) {
                    data.push(data[at]);
                }
            } else {
                data.push(b'a' + next(5) as u8);
            }
        }
        data.truncate(len);
        data
    }

    /// The matches at `at` that are longer than all nearer ones, from
    /// `shortest` to `limit` bytes and at most `reach` back.
    pub(in super::super) fn naive(
        data: &[u8],
        at: usize,
        reach: usize,
        shortest: usize,
        limit: usize,
    ) -> Vec<(usize, u32)> {
        let limit = limit.min(data.len() - at);
        let mut matches = Vec::new();
        let mut best = shortest - 1;
        for distance in 0..reach.min(at) {
            let older = &data[at - distance - 1..];
            let pairs = older.iter().zip(&data[at..]).take(limit);
            let len = pairs.take_while(|(a, b)| a == b).count();
            if len > best {
                best = len;
                matches.push((len, distance as u32));
                if len == limit {
                    break;
                }
            }
        }
        matches
    }

    #[test]
    fn common_counts_equal_bytes() {
        let mut data = vec![7; 200];
        for limit in 1..80 {
            for known in 0..=limit {
                assert_eq!(common(&data, 0, 100, known, limit), limit);
            }
            for different in 0..limit {
                data[100 + different] = 8;
                assert_eq!(common(&data, 0, 100, 0, limit), different);
                assert_eq!(common(&data, 0, 100, different, limit), different);
                data[100 + different] = 7;
            }
        }
    }

    #[test]
    fn repeats_need_two_bytes_and_a_distance_in_the_data() {
        let data = b"abcabcabd";
        assert_eq!(repeats(data, 3, 2, 6), 5);
        assert_eq!(repeats(data, 3, 2, 4), 4);
        assert_eq!(repeats(data, 3, 2, 1), 0);
        assert_eq!(repeats(data, 3, 3, 6), 0);
        assert_eq!(repeats(data, 8, 0, 1), 0);
        assert_eq!(repeats(data, 3, u32::MAX, 6), 0);
    }

    #[test]
    fn matches_grow_in_length() {
        let mut matches = Matches::NONE;
        matches.start(Nearest { two: 1, three: 9 }, 5);
        matches.push(3, 20);
        matches.push(5, 30);
        assert_eq!(matches.count(), 3);
        assert_eq!(matches.get(0), (2, 0));
        assert_eq!(matches.get(1), (3, 8));
        assert_eq!(matches.longest(), (5, 30));
        matches.start(Nearest { two: 1, three: 9 }, 2);
        assert_eq!((matches.count(), matches.longest()), (1, (2, 0)));
        matches.start(Nearest { two: 1, three: 1 }, 1);
        assert_eq!((matches.count(), matches.longest()), (0, (0, 0)));
    }

    /// The tables can lose a match, but what they find is the nearest one,
    /// and it does not depend on what they were used for before.
    #[test]
    fn short_matches_are_the_nearest() {
        let data = sample(6000, 5);
        let mut used = Short::new();
        used.start(&data, 0, 4000);
        for at in 0..4000 {
            used.insert(&data, at);
        }
        used.next = u32::MAX - 3 * REACH;
        let mut found = 0;
        for start in [0, 1500, 5000] {
            let mut short = Short::new();
            short.start(&data, start, start + 1000);
            used.start(&data, start, start + 1000);
            for at in start..start + 1000 {
                let nearest = short.find(&data, at);
                assert_eq!(used.find(&data, at), nearest);
                for (len, distance) in [(2, nearest.two), (3, nearest.three)] {
                    if distance != 0 {
                        let exact = naive(&data[..at + len], at, 6000, len, len);
                        let nearest = exact.first().map(|&(_, distance)| distance + 1);
                        assert_eq!(nearest, Some(distance));
                        found += 1;
                    }
                }
            }
        }
        assert!(found > 4000, "{found}");
    }
}
