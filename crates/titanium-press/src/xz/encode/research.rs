//! Research only, not for a release: where to cut an input into blocks.
//!
//! A scan of the input estimates what each cut would cost, and a rule
//! chooses the cuts. The coefficients come from exact costs at every MiB of
//! seven files (Silesia, Linux sources, a root file system, a Rust
//! toolchain, a CSV file and two package lists) at level 6.
#![allow(
    missing_docs,
    clippy::all,
    clippy::pedantic,
    missing_debug_implementations
)]

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

use super::EncodeOptions;
use super::level::Level;

/// Compresses with blocks that end at the given places. Also returns the
/// number, the length and the compressed size of every segment.
pub fn compress_cuts(
    input: &[u8],
    options: &EncodeOptions,
    cuts: &[usize],
    threads: usize,
) -> (Vec<u8>, Vec<(usize, u32, u32)>) {
    super::parallel::compress_cuts(input, options, cuts, threads)
}

pub fn dictionary(level: Level) -> usize {
    level.settings().dictionary as usize
}

const MIB: usize = 1 << 20;
/// The scan counts by bins of this size.
const BIN: usize = 1 << 14;
/// One of so many strings of 8 bytes is looked at, chosen by its hash.
const SAMPLE: u32 = 5;
/// The strings are divided by their hash for the threads.
const PARTS_LOG: u32 = 6;
/// A repeat from this near is there again soon after a cut.
const NEAR: usize = 1 << 16;
/// The most bytes compared on each side of a string.
const SIDE: usize = 128;
/// Bytes per byte are counted in parts of this.
const UNIT: f32 = 4096.0;

/// What a scan tells about an input.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    /// The length of the input.
    pub len: usize,
    /// About the compressed size of each MiB.
    pub sizes: Vec<f64>,
    /// About the bytes that a cut at the start of each MiB costs.
    pub costs: Vec<f64>,
}

#[derive(Default)]
struct Chunk {
    /// By bin: what a byte costs as a literal, in bytes.
    literal: Vec<f32>,
    /// By bin: how many strings are looked at, and for how many bytes each
    /// of them stands.
    taken: Vec<u32>,
    weight: Vec<f32>,
    /// By part: the rest of the hash and the position.
    parts: Vec<Vec<(u32, u32)>>,
}

#[derive(Clone)]
struct Counts {
    /// By bin: the strings that are there before, those of them that are
    /// near, and what a byte of them costs as part of a match.
    all: Vec<u32>,
    near: Vec<u32>,
    matched: Vec<u32>,
    /// By bin and by how many MiB further back the last copy starts: what
    /// the matches save.
    back: Vec<u32>,
}

fn on_threads<R: Send>(threads: usize, job: impl Fn() -> R + Sync) -> Vec<R> {
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(&job)).collect();
        let mut all = vec![job()];
        all.extend(others.into_iter().map(|other| other.join().unwrap()));
        all
    })
}

fn look_at(input: &[u8], number: usize) -> Chunk {
    let start = number * MIB;
    let end = input.len().min(start + MIB);
    let mut chunk = Chunk::default();
    let most = (MIB >> SAMPLE >> PARTS_LOG) * 3 / 2;
    chunk
        .parts
        .resize_with(1 << PARTS_LOG, || Vec::with_capacity(most));
    let mut counts = vec![0_u32; 2048];
    for from in (start..end).step_by(BIN) {
        let to = end.min(from + BIN);
        // The entropy of the bytes, each after the top 3 bits of the one
        // before it, as LZMA codes its literals.
        counts.fill(0);
        let mut before = 0;
        for &byte in &input[from..to] {
            counts[usize::from(before >> 5) << 8 | usize::from(byte)] += 1;
            before = byte;
        }
        let mut bits = 0.0_f32;
        for set in counts.chunks(256) {
            let all: u32 = set.iter().sum();
            if all != 0 {
                let log = (all as f32).log2();
                let used = set.iter().filter(|&&n| n != 0);
                bits += used
                    .map(|&n| n as f32 * (log - (n as f32).log2()))
                    .sum::<f32>();
            }
        }
        // Strings that start in this bin.
        let (mut taken, mut runs) = (0, 0);
        for (k, bytes) in input[from..input.len().min(to + 7)].windows(8).enumerate() {
            let word = u64::from_le_bytes(bytes.try_into().unwrap());
            if word == word.rotate_left(8) {
                // A run costs nearly nothing, and if its string is one of
                // those that are looked at, it would count far too much.
                runs += 1;
                continue;
            }
            let hash = word.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let hash = hash ^ hash >> 32;
            if hash as u32 >> (32 - SAMPLE) == 0 {
                taken += 1;
                let part = hash as usize & ((1 << PARTS_LOG) - 1);
                let rest = (hash >> 32) as u32;
                chunk.parts[part].push((rest, (from + k) as u32));
            }
        }
        let len = ((to - from - runs) as f32).max(1.0);
        chunk.literal.push((bits / 8.0 / len).min(1.0));
        chunk.taken.push(taken);
        chunk.weight.push(len / (taken.max(1)) as f32);
    }
    chunk
}

/// The length of the repeat around two equal strings of 8 bytes.
fn length(input: &[u8], at: usize, from: usize) -> usize {
    let mut len = 8;
    let word = |at: usize| u64::from_le_bytes(input[at..at + 8].try_into().unwrap());
    let most = SIDE.min(input.len() - at - 8);
    let mut ahead = 0;
    while ahead + 8 <= most {
        let other = word(at + 8 + ahead) ^ word(from + 8 + ahead);
        if other != 0 {
            ahead += other.trailing_zeros() as usize / 8;
            break;
        }
        ahead += 8;
    }
    len += ahead;
    let most = SIDE.min(from);
    let mut before = 0;
    while before + 8 <= most {
        let other = word(at - before - 8) ^ word(from - before - 8);
        if other != 0 {
            before += other.leading_zeros() as usize / 8;
            break;
        }
        before += 8;
    }
    len + before
}

/// Estimates the sizes and the costs with matches from up to `window` bytes
/// back. With `ahead`, a cost counts only what the data up to so many MiB
/// behind the cut tells.
pub fn scan(input: &[u8], window: usize, ahead: Option<usize>, threads: usize) -> Scan {
    let mibs = input.len().div_ceil(MIB);
    let bins = mibs * (MIB / BIN);
    let reach = window.div_ceil(MIB) + 1;
    let next = AtomicUsize::new(0);
    let chunks: Vec<Mutex<Chunk>> = (0..mibs).map(|_| Mutex::default()).collect();
    on_threads(threads, || {
        loop {
            let number = next.fetch_add(1, Relaxed);
            let Some(chunk) = chunks.get(number) else {
                break;
            };
            *chunk.lock().unwrap() = look_at(input, number);
        }
    });
    let chunks: Vec<Chunk> = chunks
        .into_iter()
        .map(|chunk| chunk.into_inner().unwrap())
        .collect();

    // Find the latest copy of each string, one part after the other.
    let next = AtomicUsize::new(0);
    let log = ((window >> SAMPLE >> PARTS_LOG).max(256) * 4).ilog2();
    let counts = on_threads(threads, || {
        let mut counts = Counts {
            all: vec![0; bins],
            near: vec![0; bins],
            matched: vec![0; bins],
            back: vec![0; bins * reach],
        };
        let mut table: Vec<(u32, u32)> = Vec::new();
        loop {
            let part = next.fetch_add(1, Relaxed);
            if part >= 1 << PARTS_LOG {
                break;
            }
            table.clear();
            table.resize(1 << log, (0, u32::MAX));
            for chunk in &chunks {
                for &(hash, at) in &chunk.parts[part] {
                    let slot = (hash.wrapping_mul(0x9E37_79B1) >> (32 - log)) as usize;
                    let (old, from) = core::mem::replace(&mut table[slot], (hash, at));
                    let (at, from) = (at as usize, from as usize);
                    if old != hash || from >= at || at - from > window {
                        continue;
                    }
                    let bin = at / BIN;
                    let literal = chunks[at / MIB].literal[bin % (MIB / BIN)];
                    // A match costs its distance and some bits for the rest.
                    let bits = ((at - from) as f32).log2() + 14.0;
                    let matched = bits / 8.0 / length(input, at, from) as f32;
                    let matched = matched.min(literal);
                    counts.all[bin] += 1;
                    counts.near[bin] += u32::from(at - from <= NEAR);
                    counts.matched[bin] += (matched * UNIT) as u32;
                    counts.back[bin * reach + (at / MIB - from / MIB).min(reach - 1)] +=
                        ((literal - matched) * UNIT) as u32;
                }
            }
        }
        counts
    });

    // Weight the repeats with what their bytes would cost otherwise.
    let mut result = Scan {
        len: input.len(),
        sizes: vec![0.0; mibs],
        costs: vec![0.0; mibs + 1],
    };
    let ahead = ahead.unwrap_or(usize::MAX);
    for bin in 0..bins {
        let mib = bin / (MIB / BIN);
        let chunk = &chunks[mib];
        let Some(&literal) = chunk.literal.get(bin % (MIB / BIN)) else {
            break;
        };
        let (literal, taken) = (f64::from(literal), chunk.taken[bin % (MIB / BIN)]);
        let taken = f64::from(taken.max(1));
        let weight = f64::from(chunk.weight[bin % (MIB / BIN)]);
        let sum = |get: fn(&Counts) -> &Vec<u32>, index: usize| {
            f64::from(counts.iter().map(|counts| get(counts)[index]).sum::<u32>())
        };
        let unit = f64::from(UNIT);
        let new = literal * (taken - sum(|counts| &counts.all, bin));
        let matched = sum(|counts| &counts.matched, bin) / unit;
        result.sizes[mib] += weight * (0.768 * new + 0.483 * matched);
        // The strings of a table come back soon after a cut.
        let near = sum(|counts| &counts.near, bin) / taken;
        let weight = weight * (0.145 + 0.773 * (1.0 - near)) / unit;
        for back in 1..reach.min(mib + 1) {
            let cost = weight * sum(|counts| &counts.back, bin * reach + back);
            result.costs[(mib + 1 - back).max((mib + 1).saturating_sub(ahead))] += cost;
            result.costs[mib + 1] -= cost;
        }
    }
    let mut sum = 0.0;
    for cost in &mut result.costs {
        sum += *cost;
        *cost = sum + 28.0;
    }
    result.costs.truncate(mibs);
    result
}

/// How to choose the cuts.
#[derive(Clone, Copy, Debug)]
pub enum Rule {
    /// Blocks of about the same work, so many.
    Even(usize),
    /// The same with the cuts at the cheapest places that make no block
    /// longer than this by more than the given share.
    Near(usize, f64),
    /// What lets so many threads decode the fastest while the estimated
    /// costs stay below this share of the size.
    Whole { share: f64, threads: usize },
    /// The shortest longest block while the estimated costs stay below this
    /// share of the size. So it is good for any number of threads.
    Budget { share: f64 },
    /// Decided from the start on: a cut may cost at most this share of what
    /// is before it, less the cost of the earlier cuts.
    Causal { share: f64 },
}

struct Plan<'a> {
    scan: &'a Scan,
    /// The work of decoding what is before each MiB.
    work: Vec<f64>,
}

impl Plan<'_> {
    fn count(&self) -> usize {
        self.scan.sizes.len()
    }

    fn all(&self) -> f64 {
        self.work[self.count()]
    }

    /// The cheapest cuts with which no block has more work than `most`.
    fn cheapest(&self, most: f64) -> Option<(f64, Vec<usize>)> {
        let count = self.count();
        let mut sums = vec![0.0; count + 1];
        let mut from = vec![0; count + 1];
        let mut open = VecDeque::from([0]);
        for at in 1..=count {
            while let Some(&first) = open.front()
                && self.work[at] - self.work[first] > most
            {
                open.pop_front();
            }
            let &first = open.front()?;
            let own = if at == count {
                0.0
            } else {
                self.scan.costs[at]
            };
            sums[at] = sums[first] + own;
            from[at] = first;
            while let Some(&last) = open.back()
                && sums[last] >= sums[at]
            {
                open.pop_back();
            }
            open.push_back(at);
        }
        let mut cuts = Vec::new();
        let mut at = from[count];
        while at != 0 {
            cuts.push(at);
            at = from[at];
        }
        cuts.reverse();
        Some((sums[count], cuts))
    }

    /// The time that so many threads take, in the order of the decoder.
    fn time(&self, cuts: &[usize], threads: usize) -> f64 {
        let mut ends = cuts.to_vec();
        ends.push(self.count());
        let mut start = 0;
        let mut blocks: Vec<(f64, f64)> = Vec::new();
        for end in ends {
            let (at, work) = (self.work[start], self.work[end] - self.work[start]);
            let latest = (self.all() - work * threads as f64).max(0.0);
            blocks.push((at.min(latest), work));
            start = end;
        }
        blocks.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut free = vec![0.0_f64; threads];
        for (_, work) in blocks {
            let first = free.iter_mut().min_by(|a, b| a.total_cmp(b)).unwrap();
            *first += work;
        }
        free.into_iter().fold(0.0, f64::max)
    }
}

/// The places to cut, in bytes. The costs count `safety` times.
pub fn plan(scan: &Scan, rule: Rule, safety: f64) -> Vec<usize> {
    let mut work = vec![0.0];
    for (mib, size) in scan.sizes.iter().enumerate() {
        let len = scan.len.min((mib + 1) * MIB) - mib * MIB;
        work.push(work[mib] + size + len as f64 / 32.0);
    }
    let plan = Plan { scan, work };
    let (count, all) = (plan.count(), plan.all());
    if count < 2 {
        return Vec::new();
    }
    let cuts = match rule {
        Rule::Even(blocks) => {
            let mut cuts: Vec<usize> = (1..blocks)
                .map(|k| {
                    let goal = all * k as f64 / blocks as f64;
                    let at = plan.work.partition_point(|&work| work < goal);
                    let nearer = goal - plan.work[at - 1] < plan.work[at] - goal;
                    at - usize::from(nearer)
                })
                .filter(|&at| at != 0 && at < count)
                .collect();
            cuts.dedup();
            cuts
        }
        Rule::Near(blocks, slack) => {
            let most = all / blocks as f64 * (1.0 + slack);
            plan.cheapest(most).map_or(Vec::new(), |plan| plan.1)
        }
        Rule::Whole { share, threads } => {
            let budget = share * scan.sizes.iter().sum::<f64>();
            let (mut best, mut time) = (Vec::new(), all);
            for step in 0..64 {
                let parts = (2.5 * threads as f64).powf(f64::from(step) / 63.0);
                let Some((cost, cuts)) = plan.cheapest(all / parts) else {
                    continue;
                };
                if cost * safety <= budget && plan.time(&cuts, threads) < time * 0.997 {
                    time = plan.time(&cuts, threads);
                    best = cuts;
                }
            }
            best
        }
        Rule::Budget { share } => {
            let budget = share * scan.sizes.iter().sum::<f64>();
            let (mut low, mut high, mut best) = (0.0, all, Vec::new());
            for _ in 0..40 {
                let most = f64::midpoint(low, high);
                match plan.cheapest(most) {
                    Some((cost, cuts)) if cost * safety <= budget => (high, best) = (most, cuts),
                    _ => low = most,
                }
            }
            best
        }
        Rule::Causal { share } => causal(&plan, share, safety),
    };
    cuts.into_iter().map(|at| at * MIB).collect()
}

/// Cuts where that costs at most the share of the block before it, or, once
/// that block is longer than a sixteenth of all, where the share of all is
/// enough. It takes the best of the places in the next 4 MiB.
fn causal(plan: &Plan<'_>, share: f64, safety: f64) -> Vec<usize> {
    let (count, costs) = (plan.count(), &plan.scan.costs);
    let mut before = vec![0.0];
    for (mib, size) in plan.scan.sizes.iter().enumerate() {
        before.push(before[mib] + size);
    }
    let (mut cuts, mut start, mut spent, mut at) = (Vec::new(), 0, 0.0, 1);
    while at < count {
        let good = |place: usize| {
            let cost = costs[place] * safety;
            let left = share * before[place] - spent;
            place >= start + 8
                && cost <= left
                && (cost <= share * (before[place] - before[start])
                    || (plan.work[place] - plan.work[start]) * 16.0 >= plan.work[place])
        };
        if good(at) {
            let places = (at..count.min(at + 5)).filter(|&place| good(place));
            let value = |place: usize| costs[place] / (before[place] - before[start]);
            let place = places.min_by(|&a, &b| value(a).total_cmp(&value(b)));
            let place = place.unwrap_or(at);
            cuts.push(place);
            spent += costs[place] * safety;
            start = place;
            at = place;
        }
        at += 1;
    }
    cuts
}
