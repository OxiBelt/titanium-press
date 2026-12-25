//! Estimates what a new block costs, by the place where it starts.
//!
//! A cut is dear if the data behind it repeats what is before it. So the
//! scan takes one of 64 strings of 8 bytes, chosen by a hash, so that they
//! are the same ones wherever they are, and finds the latest copy of each
//! within the reach of a match. What the match around the two saves is lost
//! with any cut between them. The loss of a cut is the sum of that for all
//! matches across it, but each counts less if many strings around it have a
//! copy nearby: then there are often other matches in its place.
//!
//! The latest copy of 8 bytes is often one by chance if the data has only a
//! few different ones, as a genome or text in UTF-16. So the scan also looks
//! for the latest copies of the 16 and 32 bytes from the same place. They
//! can be farther away, and a cut before the nearer copy loses only what the
//! longer match saves more. Matches of 4 to 7 bytes are found from one of
//! 256 strings of 4 bytes. They matter only where there are hardly any
//! longer ones.
//!
//! In a genome without repeats, or among random numbers, even the best
//! matches are ones by chance, and hardly any string of 8 bytes tells of
//! them. They get longer with the data before them. So there a cut loses a
//! small share of the data for which the window reaches across it. A window
//! of 1 MiB is too short for that to count.
//!
//! The cost of a match is that of its own distance. The encoder takes less
//! for one with the distance of a match just before it. So where a copy
//! differs in one of every few bytes, the estimates are far too high for the
//! size and too low for the loss.
//!
//! All weights come from the sizes of 22 files of 5 to 671 MB, at levels 1
//! and 6, and from the real costs of a cut at every MiB of them: the Silesia
//! corpus and its files, archives of sources, of programs and of a root file
//! system, and long tables, logs and JSON. Most estimates are one to three
//! times as high as the real costs, and for a few files many times, but they
//! tell the cheap places from the dear ones.
//!
//! All numbers are integers, so the result is the same on every machine. It
//! does not depend on the number of threads either.

use alloc::vec;
use alloc::vec::Vec;
use core::mem;
#[cfg(feature = "std")]
use std::sync::{Mutex, PoisonError};

use super::super::segment::SEGMENT;
#[cfg(feature = "std")]
use crate::deflate::parallel::{lock, on_threads};

/// Blocks have whole segments, so there can be a cut after each of them.
pub(super) const UNIT: usize = SEGMENT;
/// What the strings tell is weighted for this many bytes at a time.
const BIN: usize = UNIT / BINS;
const BINS: usize = 64;

/// One of `1 << LONG_RATE` strings of 8 bytes is taken, and one of
/// `1 << SHORT_RATE` of those of 4 bytes.
const LONG_RATE: u32 = 6;
const SHORT_RATE: u32 = 8;
/// The strings of each length are divided by their hash into parts, which
/// the threads share. The table of a part fits into the cache. The first
/// `PARTS` have the strings of 8 bytes, and as many others those of 4.
const PARTS_LOG: u32 = 6;
const PARTS: usize = 1 << PARTS_LOG;

/// A string with a copy from this near, in the same unit, is likely to come
/// again soon after a cut.
const NEAR: usize = 4 * BIN;
/// The most bytes that are compared on each side of two equal strings. A
/// match that is longer than `LONG` has reached that on both sides.
const SIDE: usize = 128;
const LONG: usize = 2 * SIDE + 7;

/// The unit of all costs, logarithms and weights is `1 / ONE`.
const ONE: u64 = 1 << ONE_LOG;
const ONE_LOG: u32 = 12;
/// The unit for the edges of matches is `1 / EDGE` of a string.
const EDGE: u64 = 16;

/// The weights of the literals and of the matches in the size of the output.
const LITERALS: u64 = ONE * 943 / 1000;
const MATCHES: u64 = ONE * 1155 / 1000;
/// What a byte costs at least as a literal in data that cannot be
/// compressed. The encoder stores most of that.
const STORED: u64 = ONE * 98 / 100;
/// What a byte costs at most as a literal where matches by chance are of use.
const CHANCE: u64 = ONE * 47 / 100;
/// The bits that a match takes besides those of its distance, and those of
/// one that is shorter than 8 bytes.
const MATCH_BITS: u64 = 14;
const SHORT_BITS: u64 = 8;

/// What a scan tells about each unit of the input.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Estimate {
    /// About how many bytes the unit becomes.
    pub(super) sizes: Vec<u64>,
    /// About how many of these a decoder has to decode, and not only to
    /// copy.
    pub(super) coded: Vec<u64>,
    /// About how many bytes the matches save that a cut before the unit
    /// makes impossible.
    pub(super) losses: Vec<u64>,
}

/// What a bin tells without the data before it.
struct Bin {
    /// What a byte costs as a literal, in bytes.
    literal: u64,
    /// How many bytes are not in runs.
    len: u64,
    /// How many strings of 8 bytes are taken.
    taken: u64,
}

/// A string that is taken.
struct Taken {
    /// Some bits of the hashes of the 8, 16 and 32 bytes from its start. For
    /// a string of 4 bytes, only the first one counts and is of these.
    hashes: [u32; 3],
    /// Where it starts in the unit.
    at: u32,
}

/// What a unit tells without the data before it.
struct Unit {
    bins: Vec<Bin>,
    /// The strings that are taken, by parts.
    strings: Vec<Vec<Taken>>,
}

/// The latest string for each value of the first bits of a hash: its hash,
/// and the low bits of its position in the input.
type Table = Vec<(u32, u32)>;

/// The sum of something over strings with copies, and the sum of the same
/// for the edges of the matches: only `len - 7` strings of 8 bytes are within
/// a match of `len` bytes, so each stands for a part of the other 7 as well.
type Sums = [u32; 2];

/// What the copies of the strings tell, by the bins of these.
struct Copies {
    /// How many strings of 8 bytes have a copy that saves something.
    found: Vec<Sums>,
    /// For how many of them the best one is near.
    near: Vec<Sums>,
    /// What a byte costs with the best matches of these.
    matched: Vec<Sums>,
    /// How much more a byte costs after a cut behind the copy. There is a
    /// place for each number of units from the copy to the string.
    saved: Vec<Sums>,
}

/// Takes one of `1 << RATE` strings of `BITS / 8` bytes in a unit.
struct Sample<const BITS: u32, const RATE: u32> {
    /// Some of the strings that were taken last.
    latest: [(u32, u32); 256],
    /// How many of a bin are taken.
    taken: usize,
}

impl<const BITS: u32, const RATE: u32> Sample<BITS, RATE> {
    /// No more strings are taken in a bin than four times as many as usual.
    const MOST: usize = (4 * BIN).div_ceil(1 << RATE);
    /// A string is not taken again within so many bytes. Where a few strings
    /// come again and again, they would take the place of all others.
    const APART: u32 = 4 << RATE;

    fn new() -> Self {
        Self {
            latest: [(0, 0); 256],
            taken: 0,
        }
    }

    /// Whether the string at `at`, which `word` starts with, is taken. If it
    /// is, returns its part and some bits of its hash.
    fn take(&mut self, word: u64, at: u32) -> Option<(usize, u32)> {
        let string = word << (64 - BITS);
        let hash = mix(string ^ string >> 32);
        if hash >> (64 - RATE) != 0 || self.taken == Self::MOST {
            return None;
        }
        // A run costs next to nothing, but its string would stand for many
        // others.
        if is_run(word, BITS) {
            return None;
        }
        let bits = (hash >> 16) as u32;
        let latest = &mut self.latest[(hash >> 40) as usize % 256];
        if latest.0 == bits && at - latest.1 < Self::APART {
            return None;
        }
        *latest = (bits, at);
        self.taken += 1;
        Some(((hash >> (64 - RATE - PARTS_LOG)) as usize, bits))
    }
}

/// A hash, of which the high bits are the best.
fn mix(bits: u64) -> u64 {
    bits.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// Some bits of the hashes of the 8, 16 and 32 bytes at `at`, of which
/// `hash` is the first one. Words that are not whole, at the end of the
/// input, count as zero.
fn hashes(input: &[u8], at: usize, hash: u32) -> [u32; 3] {
    let mut bits = u64::from(hash);
    let mut add = |to: usize| {
        let bytes = input.get(at + to..).and_then(|rest| rest.first_chunk());
        let word = bytes.copied().map_or(0, u64::from_le_bytes);
        bits = mix(bits ^ bits >> 32 ^ word);
        (bits >> 32) as u32
    };
    let second = add(8);
    add(16);
    [hash, second, add(24)]
}

/// The binary logarithms of `1 + n / 256`.
static LOG2: [u16; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        // From 1 to 2, in units of `1 / (1 << 31)`. Each squaring gives one
        // more bit of the logarithm.
        let mut mantissa = (256 + n as u64) << 23;
        let mut bit = 0;
        while bit < ONE_LOG {
            mantissa = (mantissa * mantissa) >> 31;
            let two = mantissa >> 32;
            mantissa >>= two;
            table[n] = table[n] << 1 | two as u16;
            bit += 1;
        }
        n += 1;
    }
    table
};

/// The binary logarithm of `n`, which is not 0.
fn log2(n: u32) -> u64 {
    let whole = n.ilog2();
    let rest = (n << (31 - whole)) >> 23;
    (u64::from(whole) << ONE_LOG) + u64::from(LOG2[rest as usize % LOG2.len()])
}

/// The 8 bytes at `at`.
fn word(input: &[u8], at: usize) -> u64 {
    let bytes = input[at..].first_chunk().copied();
    u64::from_le_bytes(bytes.unwrap_or_default())
}

/// Whether the bytes in the first `bits` of a word are equal.
fn is_run(word: u64, bits: u32) -> bool {
    (word ^ word >> 8) << (72 - bits) == 0
}

/// About how many bits the bytes of `data` take as literals of LZMA: their
/// entropy, given the three highest bits of the byte before each.
fn literal_bits(data: &[u8], counts: &mut [[u32; 256]; 8]) -> u64 {
    *counts = [[0; 256]; 8];
    let mut before = 0;
    for &byte in data {
        counts[usize::from(before >> 5)][usize::from(byte)] += 1;
        before = byte;
    }
    let mut bits = 0;
    for counts in counts {
        let all = counts.iter().sum();
        if all != 0 {
            let used = counts.iter().filter(|&&count| count != 0);
            let used = used.map(|&count| u64::from(count) * log2(count));
            bits += u64::from(all) * log2(all) - used.sum::<u64>();
        }
    }
    bits
}

/// The length of the match around the 4 bytes at `at` and those at `from`,
/// before them, or `None` if these are not equal or it has 8 bytes or more.
fn short_match_len(input: &[u8], at: usize, from: usize) -> Option<u64> {
    let other = word(input, at) ^ word(input, from);
    let after = other.trailing_zeros() / 8;
    let mut before = 0;
    if from >= 8 {
        let other = word(input, at - 8) ^ word(input, from - 8);
        before = other.leading_zeros() / 8;
    }
    let len = before + after;
    (after >= 4 && len < 8).then(|| len.into())
}

/// The length of the match around the 8 bytes at `at` and those at `from`,
/// before them, or 0 if these are not equal. Where the input starts or ends,
/// it can be a few bytes too short.
fn match_len(input: &[u8], at: usize, from: usize) -> usize {
    if word(input, at) != word(input, from) {
        return 0;
    }
    let mut after = 8;
    let most = (input.len() - at).min(8 + SIDE);
    while after + 8 <= most {
        let other = word(input, at + after) ^ word(input, from + after);
        if other != 0 {
            after += other.trailing_zeros() as usize / 8;
            break;
        }
        after += 8;
    }
    let mut before = 0;
    let most = from.min(SIDE);
    while before + 8 <= most {
        let start = before + 8;
        let other = word(input, at - start) ^ word(input, from - start);
        if other != 0 {
            before += other.leading_zeros() as usize / 8;
            break;
        }
        before = start;
    }
    before + after
}

impl Unit {
    fn new(input: &[u8], number: usize) -> Self {
        let data = &input[number * UNIT..];
        let strings = [LONG_RATE, SHORT_RATE].map(|rate| {
            let usual = UNIT >> rate >> PARTS_LOG;
            [(); PARTS].map(|()| Vec::with_capacity(usual * 3 / 2))
        });
        let mut strings: Vec<_> = strings.into_iter().flatten().collect();
        let mut counts = [[0; 256]; 8];
        let mut bins = Vec::with_capacity(BINS);
        let mut long = Sample::<64, LONG_RATE>::new();
        let mut short = Sample::<32, SHORT_RATE>::new();
        for (k, bin) in data.chunks(BIN).take(BINS).enumerate() {
            let from = k * BIN;
            let end = data.len().min(from + bin.len() + 7);
            (long.taken, short.taken) = (0, 0);
            // The strings that start in the bin.
            for (at, bytes) in (from as u32..).zip(data[from..end].windows(8)) {
                let word = word(bytes, 0);
                if let Some((part, hash)) = long.take(word, at) {
                    let hashes = hashes(data, at as usize, hash);
                    strings[part].push(Taken { hashes, at });
                }
                if let Some((part, hash)) = short.take(word, at) {
                    let hashes = [hash, 0, 0];
                    strings[PARTS + part].push(Taken { hashes, at });
                }
            }
            let words = bin.as_chunks().0.iter();
            let runs = words.filter(|&&word| is_run(u64::from_le_bytes(word), 64));
            let len = (bin.len() - 8 * runs.count()).max(1) as u64;
            let literal = literal_bits(bin, &mut counts) / 8 / len;
            bins.push(Bin {
                literal: literal.min(ONE),
                len,
                taken: long.taken.max(1) as u64,
            });
        }
        Self { bins, strings }
    }
}

/// Looks for copies of the strings of some units.
struct Finder<'a> {
    input: &'a [u8],
    window: usize,
    /// The number of the first unit.
    first: usize,
    units: &'a [Unit],
    /// So many different numbers of units can be from a copy to a string.
    reach: usize,
}

impl Finder<'_> {
    fn start(&self) -> Copies {
        let bins = self.units.len() * BINS;
        Copies {
            found: vec![[0; 2]; bins],
            near: vec![[0; 2]; bins],
            matched: vec![[0; 2]; bins],
            saved: vec![[0; 2]; bins * self.reach],
        }
    }

    /// The number of bytes of the match around the string at `at` and the one
    /// so far before it, and what it costs, if there is one.
    fn find_match(&self, short: bool, at: usize, distance: usize) -> Option<(u64, u64)> {
        let bits = log2(distance as u32);
        let from = at - distance;
        if short {
            let len = short_match_len(self.input, at, from)?;
            return Some((len, (bits + SHORT_BITS * ONE) / 8));
        }
        match match_len(self.input, at, from) {
            0 => None,
            len @ 1..=LONG => Some((len as u64, (bits + MATCH_BITS * ONE) / 8)),
            // It can be much longer.
            len => Some((len as u64, 0)),
        }
    }

    /// Takes the strings of a part into its tables, one after the other, and
    /// counts what the copies in there tell.
    fn find(&self, part: usize, tables: &mut [Table], copies: &mut Copies) {
        let short = part >= PARTS;
        let add = |[inside, edges]: &mut Sums, value: u64, edge: u64| {
            *inside += value as u32;
            *edges += (value * edge) as u32;
        };
        for (number, unit) in self.units.iter().enumerate() {
            let start = (self.first + number) * UNIT;
            for &Taken { ref hashes, at } in &unit.strings[part] {
                let bin = at as usize / BIN;
                let at = start + at as usize;
                let literal = unit.bins[bin].literal;
                let bin = number * BINS + bin;
                // What a byte costs without the matches that are farther.
                let mut cost = literal;
                let (mut near, mut nearer, mut edge) = (false, 0, 0);
                for (table, &hash) in tables.iter_mut().zip(hashes) {
                    let slot = hash >> (32 - table.len().ilog2());
                    let latest = &mut table[slot as usize];
                    let (other, from) = mem::replace(latest, (hash, at as u32));
                    let distance = (at as u32).wrapping_sub(from) as usize;
                    let known = other == hash && distance != nearer;
                    if !known || !(1..=self.window.min(at)).contains(&distance) {
                        continue;
                    }
                    nearer = distance;
                    let Some((len, bytes)) = self.find_match(short, at, distance) else {
                        continue;
                    };
                    let units = at / UNIT - (at - distance) / UNIT;
                    let matched = bytes / len;
                    if matched < cost {
                        let mut saved = cost - matched;
                        if short {
                            // So many strings stand for the match, but fewer
                            // of these are taken.
                            saved = ((saved * len) << (SHORT_RATE - LONG_RATE)) / (len - 3);
                        }
                        edge = if short { 0 } else { EDGE * 7 / (len - 7) };
                        add(&mut copies.saved[bin * self.reach + units], saved, edge);
                        cost = matched;
                        near = units == 0 && distance <= NEAR;
                    }
                }
                if cost < literal && !short {
                    add(&mut copies.found[bin], 1, edge);
                    add(&mut copies.near[bin], u64::from(near), edge);
                    add(&mut copies.matched[bin], cost, edge);
                }
            }
        }
    }
}

/// Does all jobs on up to `threads` threads, each of which has a state of
/// its own, and returns the states.
fn share<J: Send, S: Send>(
    jobs: Vec<J>,
    threads: usize,
    start: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, J) + Sync,
) -> Vec<S> {
    #[cfg(feature = "std")]
    if threads > 1 && jobs.len() > 1 {
        let threads = threads.min(jobs.len());
        let (jobs, states) = (Mutex::new(jobs.into_iter()), Mutex::new(Vec::new()));
        on_threads(threads, || {
            let mut state = start();
            let next = || lock(&jobs).next();
            while let Some(job) = next() {
                work(&mut state, job);
            }
            lock(&states).push(state);
        });
        return states.into_inner().unwrap_or_else(PoisonError::into_inner);
    }
    #[cfg(not(feature = "std"))]
    let _ = threads;
    let mut state = start();
    jobs.into_iter().for_each(|job| work(&mut state, job));
    vec![state]
}

/// Scans `input` on up to `threads` threads, for matches from up to `window`
/// bytes back.
pub(super) fn scan(input: &[u8], window: usize, threads: usize) -> Estimate {
    // The strings of so many units are in memory at a time.
    let round = 8 * threads.clamp(1, 16);
    scan_in_rounds(input, window.min(input.len()), threads, round)
}

fn scan_in_rounds(input: &[u8], window: usize, threads: usize, round: usize) -> Estimate {
    let count = input.len().div_ceil(UNIT);
    let reach = window.div_ceil(UNIT) + 1;
    let tables = |part| {
        let (count, rate) = if part < PARTS {
            (3, LONG_RATE)
        } else {
            (1, SHORT_RATE)
        };
        // Four times as many slots as there are strings in a window.
        let slots = (window >> rate >> PARTS_LOG).next_power_of_two().max(256);
        let tables = (0..count).map(|_| vec![(0, 0); 4 * slots]);
        tables.collect::<Vec<Table>>()
    };
    let mut tables: Vec<_> = (0..2 * PARTS).map(tables).collect();
    let mut estimate = Estimate {
        sizes: Vec::with_capacity(count),
        coded: Vec::with_capacity(count),
        // At first, how much more a cut before each unit loses than one
        // before the last unit.
        losses: vec![0; count + 1],
    };
    for first in (0..count).step_by(round) {
        let numbers = (first..count.min(first + round)).collect();
        let units = share(numbers, threads, Vec::new, |units, number| {
            units.push((number, Unit::new(input, number)));
        });
        let units = in_order(units.into_iter().flatten());

        let finder = Finder {
            input,
            window,
            first,
            units: &units,
            reach,
        };
        let jobs = mem::take(&mut tables).into_iter().enumerate().collect();
        let start = || (Vec::new(), finder.start());
        let done = share(jobs, threads, start, |(tables, copies), (part, own)| {
            let mut own: Vec<Table> = own;
            finder.find(part, &mut own, copies);
            tables.push((part, own));
        });
        let (parts, copies): (Vec<_>, Vec<_>) = done.into_iter().unzip();
        tables = in_order(parts.into_iter().flatten());

        for (number, unit) in units.iter().enumerate() {
            weigh(unit, number, first + number, reach, &copies, &mut estimate);
        }
    }
    estimate.losses.truncate(count);
    let mut all = 0_u64;
    for loss in &mut estimate.losses {
        all = all.wrapping_add(*loss);
        *loss = all >> ONE_LOG;
    }
    estimate
}

/// The items in the order of their numbers.
fn in_order<T>(items: impl Iterator<Item = (usize, T)>) -> Vec<T> {
    let mut items: Vec<_> = items.collect();
    items.sort_unstable_by_key(|&(number, _)| number);
    items.into_iter().map(|(_, item)| item).collect()
}

/// Adds unit `at` to the estimate. It has this number among the units that
/// `copies` count.
fn weigh(
    unit: &Unit,
    number: usize,
    at: usize,
    reach: usize,
    copies: &[Copies],
    estimate: &mut Estimate,
) {
    let (mut size, mut coded) = (0, 0);
    let losses = &mut estimate.losses;
    for (k, bin) in unit.bins.iter().enumerate() {
        let k = number * BINS + k;
        let sums = |get: fn(&Copies) -> &[Sums], k: usize| {
            let sums = copies.iter().map(|copies| get(copies)[k].map(u64::from));
            sums.fold([0; 2], |a, b| [a[0] + b[0], a[1] + b[1]])
        };
        // The strings without a copy are those at the edges, as far as there
        // are so many. There can be fewer, as matches overlap.
        let [found, edges] = sums(|copies| &copies.found, k);
        let room = (EDGE * (bin.taken - found)).min(edges);
        let sum = |get: fn(&Copies) -> &[Sums], k: usize| {
            let [inside, edge] = sums(get, k);
            inside + edge * room / edges.max(1) / EDGE
        };
        let found = sum(|copies| &copies.found, k);
        let literals = (bin.taken - found) * bin.literal;
        let matches = sum(|copies| &copies.matched, k);
        // So many bytes stand behind a string, or fewer if there are more
        // strings than usual.
        let weight = ((bin.len << ONE_LOG) / bin.taken).min(ONE << LONG_RATE);
        let own = weight * ((LITERALS * literals + MATCHES * matches) >> ONE_LOG);
        size += own;
        // Some of what looks like stored data is not, as it is in one chunk
        // with other data.
        let stored = bin.literal >= STORED && 16 * found <= bin.taken;
        coded += if stored { own / 8 } else { own };
        // The more strings come again soon, the more likely there is another
        // match in place of one that is lost.
        let far = bin.taken - sum(|copies| &copies.near, k);
        let share = ((far << (2 * ONE_LOG)) / bin.taken).isqrt();
        let weight = (weight * share) >> ONE_LOG;
        // What all cuts lose of the matches by chance. Those from the unit
        // before are soon replaced.
        let by_chance = bin.literal < CHANCE && 4 * found <= bin.taken;
        let chance = if by_chance {
            own / (36 * reach as u64)
        } else {
            0
        };
        for units in 1..reach.min(at + 1) {
            // Any cut from behind the copy to this unit loses this.
            let saved = sum(|copies| &copies.saved, k * reach + units);
            let more = if units > 1 { chance >> ONE_LOG } else { 0 };
            let loss = ((weight * saved) >> ONE_LOG) + more;
            let first = at + 1 - units;
            losses[first] = losses[first].wrapping_add(loss);
            losses[at + 1] = losses[at + 1].wrapping_sub(loss);
        }
    }
    estimate.sizes.push(size >> (2 * ONE_LOG));
    estimate.coded.push(coded >> (2 * ONE_LOG));
}

#[cfg(test)]
pub(super) mod tests;
