//! The parser of the higher levels: rows with the last positions of each
//! hash.
//!
//! A row has a byte for each of its positions, the tag, which is part of
//! the hash. One look at the tags tells which positions are worth a visit.
//! The first byte of a row says where its latest position is instead, and
//! the position that belongs to it is not used.
//!
//! Every position goes into the rows, whatever the matches are. So the rows
//! are the same for an encoder that comes from further back and one that
//! starts with the history of a segment, but for positions before that,
//! which a search does not use.

use alloc::vec::Vec;

use super::matches::{
    FOUND_MIN, LOAD, Parse, common, common_before, hash, load_u32, load_u64, repeat,
};
use crate::zstd::prefetch::prefetch;

/// After every `1 << SKIP` bytes without a match, the steps get longer.
const SKIP: u32 = 8;

/// How many positions ahead a row is asked for.
const AHEAD: usize = 8;

/// Past this position the rows are made anew at the next segment, so that
/// no position in the segment is too large.
const POSITIONS: u32 = 1 << 31;

/// Rows of `N` positions, a power of two from 16 to 64.
#[derive(Clone, Debug)]
pub(super) struct Rows<const N: usize> {
    tags: Vec<[u8; N]>,
    positions: Vec<[u32; N]>,
    /// The logarithm of the number of rows.
    log: u32,
    /// The position of the start of the data, plus 1.
    base: u32,
    /// The first index in the data that is not in the rows yet.
    next: usize,
}

/// A match, of length 0 if there is none.
#[derive(Clone, Copy)]
struct Match {
    len: usize,
    offset: usize,
}

/// One bit for each tag of a row that is the same as `tag`.
#[inline(always)]
fn matching<const N: usize>(tags: &[u8; N], tag: u8) -> u64 {
    let mut mask = 0;
    for (index, tags) in tags.as_chunks::<16>().0.iter().enumerate() {
        // The compiler makes one comparison of vectors of this loop.
        let mut bits = 0;
        let mut at = 0;
        while at < 16 {
            bits |= u16::from(tags[at] == tag) << at;
            at += 1;
        }
        mask |= u64::from(bits) << (16 * index);
    }
    mask
}

impl<const N: usize> Rows<N> {
    /// Rows with `1 << log` positions in all.
    pub(super) fn new(log: u32) -> Self {
        let log = log - N.ilog2();
        Self {
            tags: alloc::vec![[0; N]; 1 << log],
            positions: alloc::vec![[0; N]; 1 << log],
            log,
            base: 1,
            next: 0,
        }
    }

    /// Starts a segment. `by` says how much later than the data of the
    /// previous segment its data starts, if it follows that one.
    pub(super) fn start(&mut self, by: Option<usize>) {
        if let Some(by) = by.filter(|by| *by <= self.next)
            && let Some(base) = u32::try_from(by)
                .ok()
                .and_then(|by| self.base.checked_add(by))
            && base < POSITIONS
        {
            // The positions of the history are there already.
            self.base = base;
            self.next -= by;
            return;
        }
        self.tags.fill([0; N]);
        self.positions.fill([0; N]);
        self.base = 1;
        self.next = 0;
    }

    /// The row and the tag for the bytes at `at`.
    #[inline(always)]
    fn place<const BYTES: u32>(&self, data: &[u8], at: usize) -> (usize, u8) {
        let hash = hash::<BYTES>(load_u64(data, at), self.log + 8);
        (hash >> 8, hash as u8)
    }

    #[inline(always)]
    fn insert(&mut self, (row, tag): (usize, u8), at: usize) {
        let position = self.base + at as u32;
        let tags = &mut self.tags[row];
        let mut slot = (usize::from(tags[0]).wrapping_sub(1)) & (N - 1);
        if slot == 0 {
            slot = N - 1;
        }
        tags[0] = slot as u8;
        tags[slot] = tag;
        self.positions[row][slot] = position;
    }

    /// Inserts every position before `at`.
    #[inline(always)]
    pub(super) fn catch_up<const BYTES: u32>(&mut self, data: &[u8], at: usize) {
        while self.next < at {
            self.expect::<BYTES>(data, self.next + AHEAD);
            let place = self.place::<BYTES>(data, self.next);
            self.insert(place, self.next);
            self.next += 1;
        }
    }

    /// Asks for the row of the bytes at `at`, which will be needed soon.
    #[inline(always)]
    fn expect<const BYTES: u32>(&self, data: &[u8], at: usize) {
        let (row, _) = self.place::<BYTES>(data, at.min(data.len() - LOAD));
        prefetch(&self.tags[row]);
        prefetch(&self.positions[row]);
    }

    /// Inserts `at` and puts earlier positions that may have the same bytes
    /// into `candidates`, the latest first: at most `depth`, and none before
    /// `low`. Returns their number.
    #[inline(always)]
    pub(super) fn visit<const BYTES: u32>(
        &mut self,
        data: &[u8],
        at: usize,
        low: usize,
        depth: u32,
        candidates: &mut [u32; N],
    ) -> usize {
        self.catch_up::<BYTES>(data, at);
        self.expect::<BYTES>(data, at + AHEAD);
        let place = self.place::<BYTES>(data, at);
        let (row, tag) = place;
        let low = self.base + low as u32;
        let tags = &self.tags[row];
        let head = u32::from(tags[0]) & (N as u32 - 1);
        // Without the first byte, which is no tag.
        let mask = matching(tags, tag) & !1;
        // The latest position comes first: it gets the lowest bit.
        let mut mask = if N == 64 {
            mask.rotate_right(head)
        } else {
            (mask >> head | mask << (N as u32 - head)) & ((1 << (N % 64)) - 1)
        };
        let positions = &self.positions[row];
        let mut count = 0;
        while mask != 0 && count < depth as usize {
            let slot = (mask.trailing_zeros() + head) as usize & (N - 1);
            mask &= mask - 1;
            let position = positions[slot];
            if position < low {
                break;
            }
            let earlier = position - self.base;
            prefetch(&data[earlier as usize..]);
            candidates[count & (N - 1)] = earlier;
            count += 1;
        }
        self.insert(place, at);
        self.next = at + 1;
        count.min(N)
    }

    /// The longest match for the bytes at `at`, among at most `depth`
    /// candidates.
    #[inline(always)]
    fn search<const BYTES: u32>(
        &mut self,
        data: &[u8],
        at: usize,
        low: usize,
        depth: u32,
    ) -> Match {
        let mut candidates = [0; N];
        let count = self.visit::<BYTES>(data, at, low, depth, &mut candidates);
        let mut best = Match { len: 3, offset: 0 };
        for &earlier in &candidates[..count] {
            let earlier = earlier as usize;
            // It has to be longer than the best one so far.
            let tail = best.len - 3;
            if load_u32(data, earlier + tail) == load_u32(data, at + tail) {
                let len = common(data, earlier, at);
                if len > best.len {
                    best = Match {
                        len,
                        offset: at - earlier,
                    };
                    if at + len == data.len() {
                        break;
                    }
                }
            }
        }
        if best.offset == 0 {
            best.len = 0;
        }
        best
    }

    /// Parses the block `data[start..]`, with matches from `low` on, at most
    /// `depth` candidates for a match, and a look at up to `lazy` more
    /// positions for a better one.
    pub(super) fn parse<const BYTES: u32>(
        &mut self,
        data: &[u8],
        start: usize,
        low: usize,
        depth: u32,
        lazy: u32,
        parse: &mut Parse,
    ) {
        let limit = data.len().saturating_sub(LOAD);
        let mut from = start;
        let mut at = start;
        while at < limit {
            let first = parse.offsets.0[0] as usize;
            let mut found = at + 1;
            let mut best = Match { len: 0, offset: 0 };
            // Whether the best match has the most recent offset.
            let mut repeats = false;
            if let Some(len) = repeat(data, found, first) {
                best = Match { len, offset: first };
                repeats = true;
            }
            if lazy > 0 || !repeats {
                let other = self.search::<BYTES>(data, at, low, depth);
                if other.len > best.len {
                    best = other;
                    found = at;
                    repeats = false;
                }
            }
            if best.len < FOUND_MIN {
                at += 1 + ((at - from) >> SKIP);
                continue;
            }
            // Look for a better one at the next positions.
            let mut ahead = 1;
            while ahead <= lazy && at < limit {
                at += 1;
                let price = |repeats: bool, offset: usize| {
                    if repeats {
                        0
                    } else {
                        (offset as u32 + 3).ilog2() as usize
                    }
                };
                if !repeats && let Some(len) = repeat(data, at, first) {
                    let factor = if ahead == 1 { 3 } else { 4 };
                    if len * factor + price(repeats, best.offset) > best.len * factor + 1 {
                        best = Match { len, offset: first };
                        found = at;
                        repeats = true;
                    }
                }
                let other = self.search::<BYTES>(data, at, low, depth);
                let margin = if ahead == 1 { 4 } else { 7 };
                if other.len >= FOUND_MIN
                    && other.len * 4 + price(repeats, best.offset)
                        > best.len * 4 + margin + price(false, other.offset)
                {
                    best = other;
                    found = at;
                    repeats = false;
                    ahead = 1;
                    continue;
                }
                ahead += 1;
            }
            if !repeats {
                let earlier = found - best.offset;
                let before = common_before(data, earlier, found, low, found - from);
                found -= before;
                best.len += before;
            }
            parse.push(data, from, found, best.offset, best.len);
            at = found + best.len;
            from = at;
            // The second offset often goes on right after a match.
            while at < limit {
                let second = parse.offsets.0[1] as usize;
                let Some(len) = repeat(data, at, second) else {
                    break;
                };
                parse.push(data, at, at, second, len);
                at += len;
                from = at;
            }
        }
        parse.push_literals(data, from, data.len());
        self.catch_up::<BYTES>(data, limit);
    }
}

#[cfg(test)]
mod tests {
    use super::super::matches::Offsets;
    use super::*;

    #[test]
    fn rows_are_made_anew_before_positions_get_too_large() {
        let data: Vec<u8> = (0..60_000_u32).map(|i| ((i * i) >> 9) as u8).collect();
        let parse = |rows: &mut Rows<16>, data: &[u8], start| {
            let mut parse = Parse::new();
            parse.offsets = Offsets::UNKNOWN;
            parse.start(data.len() - start);
            rows.parse::<5>(data, start, 0, 16, 2, &mut parse);
            (parse.literals().to_vec(), parse.sequences().to_vec())
        };
        let second = &data[10_000..];
        let expected = parse(&mut Rows::new(12), second, 20_000);
        assert!(!expected.1.is_empty());
        for (base, after) in [
            (1, 10_001),
            (POSITIONS - 10_001, POSITIONS - 1),
            (POSITIONS - 10_000, 1),
        ] {
            let mut rows = Rows::new(12);
            rows.base = base;
            parse(&mut rows, &data[..30_000], 0);
            rows.start(Some(10_000));
            assert_eq!(rows.base, after);
            assert!(parse(&mut rows, second, 20_000) == expected, "{base}");
        }
    }

    #[test]
    fn matching_tags() {
        let mut tags = [3; 64];
        for index in [0, 1, 15, 16, 40, 63] {
            tags[index] = 200;
        }
        let expected = 1 | 1 << 1 | 1 << 15 | 1 << 16 | 1 << 40 | 1 << 63;
        assert_eq!(matching(&tags, 200), expected);
        assert_eq!(matching(&tags, 3), !expected);
        assert_eq!(matching(&tags, 0), 0);
    }
}
