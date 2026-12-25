//! The parser of the fastest levels: one table with the last position of
//! each hash.
//!
//! It takes the first match it finds, and moves on faster the longer it has
//! found none. The levels below 0 start with longer steps. Not every position
//! is in the table, and which ones are depends on the matches before. So that
//! a segment does not depend on the ones before, the table is made anew from
//! the history at its start.
//!
//! Kernels for some processors ([`crate::accel`], family `ZstdEncode`) do
//! the same as the portable code, with the same table.

use alloc::vec::Vec;

use super::matches::{
    FOUND_MIN, Found, LOAD, Parse, common, common_before, hash, load_u32, load_u64, repeat,
};

use crate::accel::{self, Backend, Candidate};

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(titanium_press_force_soft)
))]
mod x86_64;

#[cfg(test)]
mod tests;

/// Every how many positions of the history go into the table.
const STEP: usize = 3;

/// After so many bytes without a match, the steps get longer.
const STEPS: usize = 128;

/// The kernels of [`Fast::parse`], the best first.
#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(titanium_press_force_soft)
))]
const CANDIDATES: &[Candidate<Kernel>] = &x86_64::CANDIDATES;
/// The kernels of [`Fast::parse`], the best first.
#[cfg(not(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    not(titanium_press_force_soft)
)))]
const CANDIDATES: &[Candidate<Kernel>] = &[];

/// A kernel: [`Fast::parse`], given the number of bytes for a hash. If it
/// returns `false`, it has done nothing.
type Kernel = fn(&mut Fast, u32, &[u8], usize, usize, &mut Parse) -> bool;

/// The backend of [`Fast::parse`] now ([`crate::accel`]).
pub(crate) fn backend() -> Backend {
    accel::select(CANDIDATES).map_or(Backend::PORTABLE, |(backend, _)| backend)
}

#[derive(Clone, Debug)]
pub(super) struct Fast {
    table: Vec<u32>,
    log: u32,
    /// How far it is from one pair of positions to the next one, at first.
    step: usize,
}

impl Fast {
    /// A table with `1 << log` entries, for a parser that starts with steps
    /// of `step` positions, at least 2.
    pub(super) fn new(log: u32, step: u32) -> Self {
        debug_assert!(step >= 2);
        Self {
            table: alloc::vec![0; 1 << log],
            log,
            step: step as usize,
        }
    }

    /// Forgets everything but positions of the history `data[..start]`.
    pub(super) fn start<const BYTES: u32>(&mut self, data: &[u8], start: usize) {
        self.table.fill(0);
        let end = start.min(data.len().saturating_sub(LOAD - 1));
        for at in (0..end).step_by(STEP) {
            self.insert::<BYTES>(data, at);
        }
    }

    #[inline(always)]
    fn insert<const BYTES: u32>(&mut self, data: &[u8], at: usize) {
        let hash = hash::<BYTES>(load_u64(data, at), self.log);
        self.table[hash] = at as u32 + 1;
    }

    /// Parses the block `data[start..]`. Matches start at `low` or later.
    pub(super) fn parse<const BYTES: u32>(
        &mut self,
        data: &[u8],
        start: usize,
        low: usize,
        parse: &mut Parse,
    ) {
        let done = accel::select(CANDIDATES)
            .is_some_and(|(_, kernel)| kernel(self, BYTES, data, start, low, parse));
        if !done {
            self.portable::<BYTES>(data, start, low, parse);
        }
    }

    /// [`parse`](Self::parse) in portable code.
    fn portable<const BYTES: u32>(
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
        while let Some(found) = self.find::<BYTES>(data, (from, at), limit, low, parse) {
            parse.push(data, from, found.at, found.offset, found.len);
            at = found.at + found.len;
            from = at;
            if at >= limit {
                break;
            }
            self.insert::<BYTES>(data, found.at + 2);
            self.insert::<BYTES>(data, at - 2);
            // The second offset often goes on right after a match.
            while at < limit
                && let second = parse.offsets.0[1] as usize
                && let Some(len) = repeat(data, at, second)
            {
                self.insert::<BYTES>(data, at);
                parse.push(data, at, at, second, len);
                at += len;
                from = at;
            }
        }
        parse.push_literals(data, from, data.len());
    }

    /// The next match at `at` or later, with literals from `from` on.
    #[inline(always)]
    fn find<const BYTES: u32>(
        &mut self,
        data: &[u8],
        (from, mut at): (usize, usize),
        limit: usize,
        low: usize,
        parse: &Parse,
    ) -> Option<Found> {
        let first = parse.offsets.0[0] as usize;
        let log = self.log;
        let table = &mut self.table[..1 << log];
        // The steps are over two positions at a time, `at` and the next one.
        // What is needed for the ones after them is loaded before it is
        // known that they are.
        let mut step = self.step;
        let mut longer = at + (STEPS << 1);
        if at + step + 1 >= limit {
            return None;
        }
        let mut words = [load_u64(data, at), load_u64(data, at + 1)];
        let mut hashes = words.map(|word| hash::<BYTES>(word, log));
        let mut entry = table[hashes[0]] as usize;
        loop {
            table[hashes[0]] = at as u32 + 1;
            let next = at + step;
            let after = load_u64(data, next);
            let candidate;
            if first != 0 && load_u32(data, next - first) == after as u32 {
                table[hashes[1]] = at as u32 + 2;
                let len = FOUND_MIN + common(data, next - first + FOUND_MIN, next + FOUND_MIN);
                let before = common_before(data, next - first, next, low, (next - from).min(1));
                return Some(Found {
                    at: next - before,
                    offset: first,
                    len: len + before,
                });
            }
            if entry > low && load_u32(data, entry - 1) == words[0] as u32 {
                table[hashes[1]] = at as u32 + 2;
                candidate = entry - 1;
            } else {
                at += 1;
                entry = table[hashes[1]] as usize;
                table[hashes[1]] = at as u32 + 1;
                if entry > low && load_u32(data, entry - 1) == words[1] as u32 {
                    candidate = entry - 1;
                } else {
                    at = next;
                    if at >= longer {
                        step += 1;
                        longer += STEPS;
                    }
                    if at + step + 1 >= limit {
                        return None;
                    }
                    words = [after, load_u64(data, at + 1)];
                    hashes = words.map(|word| hash::<BYTES>(word, log));
                    entry = table[hashes[0]] as usize;
                    continue;
                }
            }
            let len = FOUND_MIN + common(data, candidate + FOUND_MIN, at + FOUND_MIN);
            let before = common_before(data, candidate, at, low, at - from);
            return Some(Found {
                at: at - before,
                offset: at - candidate,
                len: len + before,
            });
        }
    }
}
