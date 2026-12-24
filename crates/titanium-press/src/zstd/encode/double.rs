//! The parser with two tables: the last position of each hash of eight
//! bytes, and of fewer.
//!
//! It works like the one with a single table ([`super::fast`]), but prefers
//! the longer matches of the first table.

use alloc::vec::Vec;

use super::matches::{
    FOUND_MIN, Found, LOAD, Parse, common, common_before, hash, load_u32, load_u64, repeat,
};

/// Every how many positions of the history go into the tables.
const STEP: usize = 3;

/// After so many bytes without a match, the steps get longer.
const STEPS: usize = 256;

#[derive(Clone, Debug)]
pub(super) struct Double {
    long: Vec<u32>,
    long_log: u32,
    short: Vec<u32>,
    short_log: u32,
}

impl Double {
    /// Tables with `1 << long_log` and `1 << short_log` entries.
    pub(super) fn new(long_log: u32, short_log: u32) -> Self {
        Self {
            long: alloc::vec![0; 1 << long_log],
            long_log,
            short: alloc::vec![0; 1 << short_log],
            short_log,
        }
    }

    /// Forgets everything but positions of the history `data[..start]`.
    pub(super) fn start<const BYTES: u32>(&mut self, data: &[u8], start: usize) {
        self.long.fill(0);
        self.short.fill(0);
        let end = start.min(data.len().saturating_sub(LOAD - 1));
        for at in (0..end).step_by(STEP) {
            self.insert_long(data, at);
        }
        // Earlier positions would hardly stay in the second table.
        for at in (end.saturating_sub(4 << self.short_log)..end).step_by(STEP) {
            self.insert_short::<BYTES>(data, at);
        }
    }

    #[inline(always)]
    fn insert_long(&mut self, data: &[u8], at: usize) {
        let hash = hash::<8>(load_u64(data, at), self.long_log);
        self.long[hash] = at as u32 + 1;
    }

    #[inline(always)]
    fn insert_short<const BYTES: u32>(&mut self, data: &[u8], at: usize) {
        let hash = hash::<BYTES>(load_u64(data, at), self.short_log);
        self.short[hash] = at as u32 + 1;
    }

    /// Parses the block `data[start..]`. Matches start at `low` or later.
    pub(super) fn parse<const BYTES: u32>(
        &mut self,
        data: &[u8],
        start: usize,
        low: usize,
        parse: &mut Parse,
    ) {
        // The last position that is looked at is before this one.
        let limit = data.len().saturating_sub(LOAD);
        let mut from = start;
        let mut at = start;
        while let Some((searched, found)) = self.find::<BYTES>(data, (from, at), limit, low, parse)
        {
            parse.push(data, from, found.at, found.offset, found.len);
            at = found.at + found.len;
            from = at;
            if at >= limit {
                break;
            }
            self.insert_long(data, searched + 2);
            self.insert_short::<BYTES>(data, searched + 2);
            self.insert_long(data, at - 2);
            self.insert_short::<BYTES>(data, at - 1);
            // The second offset often goes on right after a match.
            while at < limit
                && let second = parse.offsets.0[1] as usize
                && let Some(len) = repeat(data, at, second)
            {
                self.insert_long(data, at);
                self.insert_short::<BYTES>(data, at);
                parse.push(data, at, at, second, len);
                at += len;
                from = at;
            }
        }
        parse.push_literals(data, from, data.len());
    }

    /// The next match at `at` or later, with literals from `from` on, and
    /// the last position that is in both tables.
    #[inline(always)]
    fn find<const BYTES: u32>(
        &mut self,
        data: &[u8],
        (from, mut at): (usize, usize),
        limit: usize,
        low: usize,
        parse: &Parse,
    ) -> Option<(usize, Found)> {
        let first = parse.offsets.0[0] as usize;
        let (long_log, short_log) = (self.long_log, self.short_log);
        let long = &mut self.long[..1 << long_log];
        let short = &mut self.short[..1 << short_log];
        let mut step = 1;
        let mut longer = at + STEPS;
        if at + 1 >= limit {
            return None;
        }
        let mut word = load_u64(data, at);
        let mut long_hash = hash::<8>(word, long_log);
        let mut entry = long[long_hash] as usize;
        loop {
            // What is needed for the next position is loaded before it is
            // known that it is.
            let next = at + step;
            let next_word = load_u64(data, next);
            let next_hash = hash::<8>(next_word, long_log);
            let short_hash = hash::<BYTES>(word, short_log);
            let short_entry = short[short_hash] as usize;
            long[long_hash] = at as u32 + 1;
            short[short_hash] = at as u32 + 1;

            if first != 0 && load_u32(data, at + 1 - first) == (word >> 8) as u32 {
                let len = common(data, at + 5 - first, at + 5);
                let found = Found {
                    at: at + 1,
                    offset: first,
                    len: FOUND_MIN + len,
                };
                return Some((at, found));
            }
            let (start, candidate, len);
            if entry > low && load_u64(data, entry - 1) == word {
                (start, candidate, len) = (at, entry - 1, 8);
            } else {
                entry = long[next_hash] as usize;
                if short_entry > low && load_u32(data, short_entry - 1) == word as u32 {
                    // A longer match may start with the next position.
                    if entry > low && load_u64(data, entry - 1) == next_word {
                        (start, candidate, len) = (next, entry - 1, 8);
                    } else {
                        (start, candidate, len) = (at, short_entry - 1, FOUND_MIN);
                    }
                    if step < 4 {
                        long[next_hash] = next as u32 + 1;
                    }
                } else {
                    if next >= longer {
                        step += 1;
                        longer += STEPS;
                    }
                    (at, word, long_hash) = (next, next_word, next_hash);
                    if at + step >= limit {
                        return None;
                    }
                    continue;
                }
            }
            let len = len + common(data, candidate + len, start + len);
            let before = common_before(data, candidate, start, low, start - from);
            let found = Found {
                at: start - before,
                offset: start - candidate,
                len: len + before,
            };
            return Some((at, found));
        }
    }
}
