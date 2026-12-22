//! Levels 2 to 9: greedy or lazy parsing with hash chains.
//!
//! The tables hold positions in the ring of the [`Window`]. A 3-byte
//! hash finds nearby triples. A chain normally links positions with the
//! same 4-byte hash. When very few symbols make literals cheap and
//! 4-byte prefixes common, the parser switches to an 8-byte key.
//! Entries from another key width can give false candidates. Every
//! match still needs a valid distance and a byte comparison.
//!
//! A position is only 16 bits, so a chain head more than a ring size
//! old would read as a recent position, and so would every position
//! that its chain leads to. The heads are therefore clamped regularly,
//! before any can turn the ring, and a chain normally ends at its first
//! position more than a window back. A link may still keep a position
//! that later turns the ring, which is common on binary input, where a
//! hash recurs after more than a window. Such a chain costs search time
//! up to the level's depth, and its candidates are checked like any
//! other. Clearing links too would cost more on every input than it
//! saves on these.
//!
//! The preceding block predicts the useful match length. A small
//! sample of the actual lookahead can override this prediction within
//! the block. Probes are tied to parse positions, never write sizes.

mod search;

use alloc::boxed::Box;
use alloc::vec;

use super::block::MatchCosts;
use super::huffman::build_lengths;
use super::level::{Config, Strategy};
use super::ring::{RING_SIZE, Ring, SPAN, View};
use super::window::{BLOCK_BYTES, BLOCK_SEQS, MAX_MATCH, Parser, WSIZE, Window};

const MIN_MATCH: usize = 3;
/// For four equally likely symbols, nine literals cost about as much
/// as the fallback 18-bit match. Index most of that prefix at once.
const LONG_KEY: usize = 8;
const LONG_MIN: usize = 9;
const PROBE_INTERVAL: usize = 4096;
const PROBE_BYTES: usize = 256;
const HASH3_BITS: u32 = 15;
const HASH3_SIZE: usize = 1 << HASH3_BITS;
/// A 3-byte match counts only this near: farther back it costs more
/// bits than its literals.
const NEAR: usize = 8192;

/// Fewer literals than this say too little about a block.
const LITERAL_SAMPLE: u32 = 256;
/// About as many bytes of a block are counted beside its literals, and
/// a block of fewer bytes says too little.
const INPUT_SAMPLE: usize = 4096;
/// The bits, in sixteenths, of a short match in a block that had too
/// few matches to tell.
const MATCH_BITS: u32 = 18 * 16;

/// The chain heads are clamped again at least this many positions later.
const SWEEP_INTERVAL: usize = 24 << 10;
/// A position as far back as this is outside the window.
const BEYOND: u16 = WSIZE as u16 + 1;

const _: () = assert!(MAX_MATCH + 8 <= SPAN);
// A sweep waits until a probe of the key width is due, or a flush ends
// the block: at most a probe interval and the lookahead. A head clamped
// just outside the window is then still less than a ring size back when
// it is next entered or clamped again.
const _: () =
    assert!((BEYOND as usize) + SWEEP_INTERVAL + PROBE_INTERVAL + MAX_MATCH + LONG_KEY < RING_SIZE);
const _: () = assert!(PROBE_BYTES <= MAX_MATCH);

/// The hashes of the 3 and of the 4 bytes of `bytes`, little-endian.
#[inline(always)]
fn hashes(bytes: u32) -> (usize, u16) {
    let h3 = (bytes << 8).wrapping_mul(0x9E37_79B1) >> (32 - HASH3_BITS);
    let h4 = bytes.wrapping_mul(0x9E37_79B1) >> 16;
    (h3 as usize % HASH3_SIZE, h4 as u16)
}

/// The length of the common prefix of `x` and `y`, whose first `len`
/// bytes are equal: at most [`MAX_MATCH`].
#[inline(always)]
fn extend(x: &[u8; SPAN], y: &[u8; SPAN], mut len: usize) -> usize {
    while len < MAX_MATCH {
        let p: [u8; 8] = x[len..len + 8].try_into().unwrap_or([0; 8]);
        let q: [u8; 8] = y[len..len + 8].try_into().unwrap_or([0; 8]);
        let diff = u64::from_le_bytes(p) ^ u64::from_le_bytes(q);
        if diff != 0 {
            len += (diff.trailing_zeros() / 8) as usize;
            break;
        }
        len += 8;
    }
    len.min(MAX_MATCH)
}

/// The 4 bytes of `span` from `at`, little-endian.
#[inline(always)]
fn u32_in(span: &[u8; SPAN], at: usize) -> u32 {
    match span.get(at..at + 4) {
        Some(&[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}

/// What the tables held for a position when it was entered.
#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(PartialEq))]
struct Heads {
    /// The latest position with its 3-byte hash.
    near: u16,
    /// Its link: the four latest positions with its chain hash.
    link: u64,
}

/// The hash tables.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
struct Tables<const N: usize = WSIZE> {
    /// The latest position of each 3-byte hash.
    head3: Box<[u16; HASH3_SIZE]>,
    /// The latest position of each chain hash.
    head4: Box<[u16; RING_SIZE]>,
    /// Each link holds the four preceding positions in its chain,
    /// nearest first in the low 16 bits. A walk reads memory once
    /// in four steps and can read ahead.
    links: Box<[u64; N]>,
}

fn table<T: Copy + Default, const N: usize>() -> Box<[T; N]> {
    let table: Box<[T]> = vec![T::default(); N].into_boxed_slice();
    table
        .try_into()
        .unwrap_or_else(|_| Box::new([T::default(); N]))
}

impl<const N: usize> Tables<N> {
    /// Moves every chain head that is more than a window before `pos`,
    /// the latest position entered, to just outside the window, so that
    /// none stays long enough to turn the ring and look recent again.
    /// No head may be after `pos`: it would read as old and be moved.
    fn sweep(&mut self, pos: u16) {
        let clamp = pos.wrapping_sub(BEYOND);
        // A select rather than a conditional store, so that the loop
        // compiles to vector instructions.
        for head in self.head4.iter_mut() {
            *head = if pos.wrapping_sub(*head) >= BEYOND {
                clamp
            } else {
                *head
            };
        }
    }

    fn refs(&mut self) -> Refs<'_, N> {
        Refs {
            head3: &mut self.head3,
            head4: &mut self.head4,
            links: &mut self.links,
        }
    }
}

/// The tables of [`Tables`]. A parser works through this, so that their
/// addresses stay in registers.
struct Refs<'a, const N: usize> {
    head3: &'a mut [u16; HASH3_SIZE],
    head4: &'a mut [u16; RING_SIZE],
    links: &'a mut [u64; N],
}

impl<const N: usize> Refs<'_, N> {
    /// The link at `at` if still in the last `N` positions.
    #[inline(always)]
    fn link(&self, at: u16) -> u64 {
        self.links[usize::from(at) % N]
    }

    /// Enters the position `at`, where `bytes` are the next 4 bytes.
    #[inline(always)]
    fn insert(&mut self, at: u16, bytes: u32) -> Heads {
        let (h3, h4) = hashes(bytes);
        let near = core::mem::replace(&mut self.head3[h3], at);
        self.push(at, h4, near)
    }

    // Reuse the chain table across key changes. A position entered
    // one step ahead may still have the preceding key. Skipping the
    // near table here saves a write per byte when triples cannot win.
    #[inline(always)]
    fn enter<const LONG: bool>(&mut self, at: u16, ring: View<'_>) -> Heads {
        if LONG {
            let hash = ring.u64_at(at).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 48;
            self.push(at, hash as u16, 0)
        } else {
            self.insert(at, ring.u32_at(at))
        }
    }

    #[inline(always)]
    fn push(&mut self, at: u16, h4: u16, near: u16) -> Heads {
        let first = core::mem::replace(&mut self.head4[usize::from(h4)], at);
        let link = self.link(first) << 16 | u64::from(first);
        self.links[usize::from(at) % N] = link;
        Heads { near, link }
    }
}

/// Search at stream offset `p` with a full key available. Enter the
/// next position if its key also fits. With `TAIL`, cap the match at
/// the actual input end.
#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "the state of the hot loop, in registers"
)]
fn search<const TAIL: bool, const LONG: bool, const N: usize>(
    tables: &mut Refs<'_, N>,
    ring: View<'_>,
    ahead: &mut Ahead,
    end: usize,
    p: usize,
    best: usize,
    depth: u32,
    nice: usize,
) -> (usize, u16) {
    let at = p as u16;
    let heads = if ahead.entered {
        ahead.heads
    } else {
        tables.enter::<LONG>(at, ring)
    };
    ahead.entered = !TAIL || end - p > key_len::<LONG>();
    if ahead.entered {
        let after = at.wrapping_add(1);
        ahead.heads = tables.enter::<LONG>(after, ring);
    }
    let (len, dist) = tables.longest_match::<LONG>(ring, p, heads, best, depth, nice);
    if TAIL {
        (len.min(end - p), dist)
    } else {
        (len, dist)
    }
}

/// Save the heads of the next position to start its table reads
/// early. The current search starts from the preceding snapshot.
/// An interior key may use the new entry but must still point back
/// after subtracting the key offset.
#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(PartialEq))]
struct Ahead {
    entered: bool,
    /// What the tables held for it.
    heads: Heads,
}

/// Streaming always keeps a whole window of links.
pub(super) type Chain = Chains<WSIZE>;

/// The short one-shot parser can only enter positions below this bound.
pub(super) const SHORT_INPUT: usize = NEAR;
pub(super) type ShortChain = Chains<SHORT_INPUT>;

/// The parser of levels 2 to 9, with one link per possible position
/// up to the window size. All other tables have their usual sizes.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Chains<const N: usize> {
    tables: Tables<N>,
    /// Whether the tables have the parse position.
    ahead: Ahead,
    /// The length of the match found one position back that is not
    /// chosen yet, or 0.
    held_len: usize,
    /// The distance of that match.
    held_dist: u16,
    /// The most links followed per search.
    depth: u32,
    /// The search stops at a match this long.
    nice: usize,
    /// Whether a match waits for the search at the next position.
    lazy: bool,
    /// The minimum predicted from the preceding block.
    min_len: usize,
    /// The bits, in sixteenths, of a literal of the block that ends, in
    /// a code of literals alone; 0 if the block is too short to tell,
    /// under 4096 bytes.
    literal_bits: u32,
    /// Next probe relative to the block, independent of ring rebasing.
    next_sample: usize,
    /// Key width until the next probe, including a possible short tail.
    long: bool,
    /// The parse position of the last sweep of the chain heads, in the
    /// ring, which the rebasing of stream offsets does not change.
    swept: u16,
}

impl<const N: usize> Chains<N> {
    pub(super) fn new(config: Config) -> Self {
        Self {
            tables: Tables {
                head3: table(),
                head4: table(),
                links: table(),
            },
            ahead: Ahead::default(),
            held_len: 0,
            held_dist: 0,
            depth: config.depth.div_ceil(4),
            nice: config.nice,
            lazy: config.strategy == Strategy::Lazy,
            min_len: MIN_MATCH,
            literal_bits: 0,
            next_sample: 0,
            long: false,
            swept: 0,
        }
    }
}

impl<const N: usize> Parser for Chains<N> {
    /// The rest of a longest match that starts one position back, and
    /// the longest hash key at the following position.
    const LOOKAHEAD: usize = MAX_MATCH + LONG_KEY;
    /// A match that starts one position back reaches 32 KiB before it.
    const BACK: usize = WSIZE + 1;

    fn reset(&mut self) {
        // Names every field, so that none can be forgotten.
        let Self {
            tables,
            ahead,
            held_len,
            held_dist,
            depth: _,
            nice: _,
            lazy: _,
            min_len,
            literal_bits,
            next_sample,
            long,
            swept,
        } = self;
        tables.head3.fill(0);
        tables.head4.fill(0);
        tables.links.fill(0);
        *ahead = Ahead::default();
        (*held_len, *held_dist) = (0, 0);
        (*min_len, *literal_bits) = (MIN_MATCH, 0);
        (*next_sample, *long, *swept) = (0, false, 0);
    }

    fn prime(&mut self, ring: &Ring, len: usize) {
        let mut tables = self.tables.refs();
        for p in 0..len.saturating_sub(3) {
            tables.insert(p as u16, ring.u32_at(p as u16));
        }
    }

    fn block_parsed(&mut self, literals: &[u32; 256], ring: &Ring, start: usize, len: usize) {
        // A short block, as between two flushes, says too little.
        if len < INPUT_SAMPLE {
            self.literal_bits = 0;
            return;
        }
        // The bytes under the short matches are not always like the
        // literals between them, and a run of one byte is no measure of
        // the rest: the larger of the literals' bits and of the bits of
        // some bytes of the block counts. Where the block kept too few
        // literals to tell, its bytes decide alone.
        let mut sample = [0; 256];
        for p in (start..start + len).step_by((len / INPUT_SAMPLE) | 1) {
            sample[usize::from(ring.u32_at(p as u16) as u8)] += 1;
        }
        self.literal_bits = code_bits(literals).max(code_bits(&sample));
    }

    fn block_written(&mut self, costs: Option<MatchCosts>) {
        self.next_sample = 0;
        self.min_len = shortest_match(self.literal_bits, costs);
    }

    #[inline(always)]
    fn run<const TAIL: bool>(&mut self, window: &mut Window, stop: usize) -> bool {
        loop {
            let at = window.pos as u16;
            let relative = window.pos - window.block_start;
            // Only where a probe is due: the parse also stops where a
            // write ends, and a sweep there would make the chains, and
            // with them the output, depend on how the input is split.
            if relative >= self.next_sample
                && usize::from(at.wrapping_sub(self.swept)) >= SWEEP_INTERVAL
            {
                // Every entered position is at most the parse position.
                self.tables.sweep(at);
                self.swept = at;
            }
            let mut limit = stop;
            if !TAIL {
                // Only normal parsing guarantees the entire sample.
                // Recheck after the sampled span, at the next parse
                // position. A short run of zeroes may be followed by
                // quite different bytes.
                if relative >= self.next_sample {
                    self.long = few_symbols(window.ring.view().span(window.pos as u16));
                    self.next_sample = relative
                        + if self.long {
                            PROBE_BYTES
                        } else {
                            PROBE_INTERVAL
                        };
                }
                limit = limit.min(window.block_start + self.next_sample - 1);
            }
            let full = if self.long {
                self.parse::<TAIL, true>(window, limit)
            } else {
                self.parse::<TAIL, false>(window, limit)
            };
            if full || window.pos > stop {
                return full;
            }
        }
    }
}

const fn key_len<const LONG: bool>() -> usize {
    if LONG { LONG_KEY } else { 4 }
}

/// A fifth symbol allows occasional outliers. Stop at the sixth,
/// usually after just a few bytes of a heterogeneous input.
fn few_symbols(span: &[u8; SPAN]) -> bool {
    let mut seen = [false; 256];
    let mut count = 0;
    for &byte in &span[..PROBE_BYTES] {
        if !core::mem::replace(&mut seen[usize::from(byte)], true) {
            count += 1;
            if count > 5 {
                return false;
            }
        }
    }
    true
}

impl<const N: usize> Chains<N> {
    fn parse<const TAIL: bool, const LONG: bool>(
        &mut self,
        window: &mut Window,
        stop: usize,
    ) -> bool {
        let ring = window.ring.view();
        let tables = &mut self.tables.refs();
        let block = &mut window.block;
        let end = window.end;
        let (depth, nice, lazy) = (self.depth, self.nice, self.lazy);
        // On leaving a small alphabet, an eight- or nine-byte
        // prediction can hide useful matches for almost a full block.
        let min_len = if LONG {
            LONG_MIN
        } else if self.min_len >= LONG_KEY {
            MIN_MATCH
        } else {
            self.min_len
        };
        let block_end = window.block_start + BLOCK_BYTES;
        let mut pos = window.pos;
        let mut run_start = window.run_start;
        let (mut held_len, mut held_dist) = (self.held_len, self.held_dist);
        let mut ahead = self.ahead;
        let full = loop {
            // At the tail a whole key may no longer fit.
            let short = TAIL && end - pos < key_len::<LONG>();
            if held_len == 0 {
                if pos >= block_end || block.seq_count() >= BLOCK_SEQS {
                    break true;
                }
                if pos > stop {
                    break false;
                }
                let (len, dist) = if short {
                    (0, 0)
                } else {
                    search::<TAIL, LONG, N>(
                        tables,
                        ring,
                        &mut ahead,
                        end,
                        pos,
                        min_len - 1,
                        depth,
                        nice,
                    )
                };
                pos += 1;
                if len < min_len {
                    block.count_literal(ring.u32_at((pos - 1) as u16) as u8);
                    continue;
                }
                held_len = len;
                held_dist = dist;
                if lazy && len < nice {
                    continue;
                }
            }
            // The held match starts one position back.
            let start = pos - 1;
            if lazy && held_len < nice && pos < block_end {
                // A better match at this position replaces it, and its
                // first byte becomes a literal. No match starts past the
                // bytes of a block, so the last position of a block
                // keeps the match it has.
                if pos > stop {
                    break false;
                }
                if !short {
                    let (len, dist) = search::<TAIL, LONG, N>(
                        tables,
                        ring,
                        &mut ahead,
                        end,
                        pos,
                        held_len - 1,
                        depth / 2,
                        nice,
                    );
                    pos += 1;
                    if better(len, dist, held_len, held_dist) {
                        block.count_literal(ring.u32_at(start as u16) as u8);
                        held_len = len;
                        held_dist = dist;
                        continue;
                    }
                }
            }
            // Choose the held match and enter the positions inside it
            // that the tables do not have, and the one after it.
            block.seq(start - run_start, held_len, usize::from(held_dist));
            let next = start + held_len;
            let last = if TAIL {
                next.min(end.saturating_sub(key_len::<LONG>() - 1))
            } else {
                next
            };
            for p in pos + usize::from(ahead.entered)..last {
                tables.enter::<LONG>(p as u16, ring);
            }
            ahead.entered = !TAIL || end - next >= key_len::<LONG>();
            if ahead.entered {
                ahead.heads = tables.enter::<LONG>(next as u16, ring);
            }
            pos = next;
            run_start = next;
            held_len = 0;
        };
        window.pos = pos;
        window.run_start = run_start;
        self.held_len = held_len;
        self.held_dist = held_dist;
        self.ahead = ahead;
        full
    }
}

/// The bits, in sixteenths, that one of the bytes counted in `counts`
/// takes on average in a code of its own, or 0 if they are too few to
/// tell.
fn code_bits(counts: &[u32; 256]) -> u32 {
    let total: u32 = counts.iter().sum();
    if total < LITERAL_SAMPLE {
        return 0;
    }
    let mut lens = [0; 256];
    build_lengths(counts, 15, &mut lens);
    let bits: u64 = (counts.iter().zip(lens))
        .map(|(&count, len)| u64::from(count) * u64::from(len))
        .sum();
    (16 * bits / u64::from(total)) as u32
}

/// The shortest match worth taking in the block after one whose
/// literals take `literal_bits` each and whose short matches cost
/// `costs`: the shortest that costs less than its bytes as literals, up
/// to 9. Where the literals are of few byte values, as in DNA or digits,
/// their codes are short, and a short match costs more than the
/// literals it replaces.
fn shortest_match(literal_bits: u32, costs: Option<MatchCosts>) -> usize {
    if literal_bits == 0 {
        return MIN_MATCH;
    }
    let costs = costs.unwrap_or([MATCH_BITS; 6]);
    (MIN_MATCH..)
        .zip(costs)
        .find(|&(len, cost)| cost < len as u32 * literal_bits)
        .map_or(9, |(len, _)| len)
}

/// Whether a match of `len` bytes at `dist` is worth more than the match
/// of `held_len` bytes at `held_dist` one position before it, which then
/// costs a literal: a byte of length counts as 4 bits, and a distance as
/// the bits of its magnitude.
#[inline(always)]
fn better(len: usize, dist: u16, held_len: usize, held_dist: u16) -> bool {
    let gain = 4 * (len as i32 - held_len as i32);
    let cost = dist.max(1).ilog2() as i32 - held_dist.max(1).ilog2() as i32;
    len >= held_len && gain - cost > 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: u32) -> impl FnMut() -> u32 {
        let mut state = seed | 1;
        move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        }
    }

    fn tables() -> Tables {
        Tables {
            head3: table(),
            head4: table(),
            links: table(),
        }
    }

    /// The longest common prefix of the bytes at `p` and at an earlier
    /// position at most 32 KiB back, up to 258 bytes.
    fn brute_force(data: &[u8], p: usize) -> usize {
        let max = MAX_MATCH.min(data.len() - p);
        (p.saturating_sub(WSIZE)..p)
            .map(|c| (0..max).take_while(|&i| data[c + i] == data[p + i]).count())
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn the_local_probe_counts_the_whole_span() {
        let mut data = [0; SPAN];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 5) as u8;
        }
        data[PROBE_BYTES] = 6;
        assert!(few_symbols(&data));
        data[PROBE_BYTES - 1] = 5;
        assert!(!few_symbols(&data));
        // A stride-three sample would see only the zeroes.
        for (i, b) in data.iter_mut().enumerate() {
            *b = if i % 3 == 0 { 0 } else { i as u8 };
        }
        assert!(!few_symbols(&data));
    }

    #[test]
    fn hashes_stay_in_range() {
        let mut next = rng(1);
        for _ in 0..10_000 {
            let bytes = next();
            let (h3, _) = hashes(bytes);
            assert!(h3 < HASH3_SIZE);
            // The 3-byte hash does not see the fourth byte.
            assert_eq!(hashes(bytes ^ 0xff00_0000).0, h3);
        }
    }

    #[test]
    fn a_deep_search_finds_the_longest_match() {
        // Words and noise, several times the ring.
        let mut next = rng(42);
        let mut data = Vec::new();
        while data.len() < 150_000 {
            match next() % 8 {
                0 => data.extend((0..next() % 6).map(|_| next() as u8)),
                _ => {
                    let from = next() as usize % 64;
                    let word: Vec<u8> = (from..from + 2 + next() as usize % 9)
                        .map(|i| b'a' + (i * i % 23) as u8)
                        .collect();
                    data.extend_from_slice(&word);
                }
            }
        }
        let mut ring = Ring::new();
        let mut tables = tables();
        let mut written = 0;
        let mut checked = 0;
        for p in 0..data.len() - MAX_MATCH {
            if written < p + SPAN {
                let piece = &data[written..data.len().min(written + 16_384)];
                ring.write(written, piece);
                written += piece.len();
            }
            let at = p as u16;
            let view = ring.view();
            let mut tables = tables.refs();
            let heads = tables.insert(at, view.u32_at(at));
            if p % 61 != 0 {
                continue;
            }
            // More links than a chain can have.
            let (len, dist) = tables.longest_match::<false>(view, p, heads, 2, 10_000, MAX_MATCH);
            let expected = brute_force(&data, p);
            if expected >= 4 {
                assert_eq!(len, expected, "{p}");
                checked += 1;
            } else {
                assert!(len <= 3, "{p}");
            }
            if len > 2 {
                let from = p - usize::from(dist);
                assert!((1..=WSIZE).contains(&usize::from(dist)), "{p}");
                assert_eq!(data[from..from + len], data[p..p + len], "{p}");
            } else {
                assert_eq!((len, dist), (2, 0), "{p}");
            }
        }
        assert!(checked > 1000);
    }

    #[test]
    fn a_search_stops_at_its_depth_and_at_a_nice_match() {
        // The same 300 bytes every 1000 bytes: each copy starts a chain
        // position, the nearest first.
        let mut next = rng(7);
        let phrase: Vec<u8> = (0..300).map(|_| next() as u8).collect();
        let mut data = Vec::new();
        for i in 0..30u32 {
            data.extend_from_slice(&phrase);
            // The copies differ after the phrase: the first copy that a
            // search reaches is as good as any.
            data.extend((0..700).map(|j| (j as u32 * 31 + i * 7919) as u8 | 0x80));
        }
        let mut ring = Ring::new();
        ring.write(0, &data);
        let mut tables = tables();
        let mut tables = tables.refs();
        let view = ring.view();
        let last = 29_000u16;
        let mut heads = Heads::default();
        for p in 0..=last {
            heads = tables.insert(p, view.u32_at(p));
        }
        let search = |depth, nice| {
            tables.longest_match::<false>(view, usize::from(last), heads, 2, depth, nice)
        };
        assert_eq!(search(1, MAX_MATCH), (MAX_MATCH, 1000));
        assert_eq!(search(8, MAX_MATCH), (MAX_MATCH, 1000));
        // Without the chain, the 3-byte table still finds its match.
        assert_eq!(search(0, MAX_MATCH), (3, 1000));
        assert_eq!(search(8, 4), (MAX_MATCH, 1000));
        // A match of the best length so far or less is no result.
        let held = |best| {
            tables.longest_match::<false>(view, usize::from(last), heads, best, 8, MAX_MATCH)
        };
        assert_eq!(held(MAX_MATCH - 1), (MAX_MATCH, 1000));
        assert_eq!(held(MAX_MATCH), (MAX_MATCH, 0));
    }

    #[test]
    fn three_byte_matches_stay_near() {
        for (dist, found) in [(4, true), (NEAR, true), (NEAR + 1, false)] {
            let mut data = vec![0u8; 20_000];
            for (i, byte) in data.iter_mut().enumerate() {
                *byte = (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3] | 1;
            }
            let pos = 15_000;
            data[pos - dist..pos - dist + 4].copy_from_slice(b"\0\0\0?");
            data[pos..pos + 4].copy_from_slice(b"\0\0\0!");
            let mut ring = Ring::new();
            ring.write(0, &data);
            let mut tables = tables();
            let mut tables = tables.refs();
            let view = ring.view();
            let mut heads = Heads::default();
            for p in 0..=pos as u16 {
                heads = tables.insert(p, view.u32_at(p));
            }
            let result = tables.longest_match::<false>(view, pos, heads, 2, 8, MAX_MATCH);
            let expected = if found { (3, dist as u16) } else { (2, 0) };
            assert_eq!(result, expected, "{dist}");
            // A held match of 3 bytes or more needs a longer one.
            let result = tables.longest_match::<false>(view, pos, heads, 3, 8, MAX_MATCH);
            assert_eq!(result, (3, 0), "{dist}");
        }
    }

    #[test]
    fn any_table_contents_are_safe() {
        // Whatever the tables and links hold, a result is a match in
        // the window, and the search ends.
        let mut next = rng(99);
        let mut ring = Ring::new();
        let low: Vec<u8> = (0..RING_SIZE)
            .map(|_| b"ab\0"[next() as usize % 3])
            .collect();
        ring.write(0, &low);
        let view = ring.view();
        let mut tables = tables();
        for entry in tables.head3.iter_mut().chain(tables.head4.iter_mut()) {
            *entry = next() as u16;
        }
        for link in tables.links.iter_mut() {
            *link = u64::from(next()) << 32 | u64::from(next());
        }
        let tables = tables.refs();
        for round in 0..20_000 {
            let at = next() as u16;
            let mut link = u64::from(next()) << 32 | u64::from(next());
            if round % 4 == 0 {
                // A chain that leads to the position itself and around.
                link = u64::from(at) * 0x0001_0001_0001_0001;
            }
            let heads = Heads {
                near: next() as u16,
                link,
            };
            let best = 2 + next() as usize % 8;
            let (len, dist) = tables.longest_match::<false>(
                view,
                RING_SIZE + usize::from(at),
                heads,
                best,
                40,
                MAX_MATCH,
            );
            if dist == 0 {
                assert_eq!(len, best);
                continue;
            }
            assert!(len > best && len <= MAX_MATCH);
            assert!(usize::from(dist) <= WSIZE);
            let (x, y) = (view.span(at), view.span(at.wrapping_sub(dist)));
            assert_eq!(x[..len], y[..len]);
        }
    }

    #[test]
    fn a_stream_survives_any_table_contents() {
        // Once the ring is full, whatever the tables hold, the output
        // decodes to the input. (Before that, the tables only name
        // positions that the input has reached.)
        use super::super::level::Level;
        use super::super::window::Stream;
        use super::super::writer::BitWriter;
        let mut next = rng(5);
        let input: Vec<u8> = (0..300_000)
            .map(|i| b"abcd\0"[(next() % 5) as usize] ^ (i / 50_000) as u8)
            .collect();
        for level in [Level::new(2), Some(Level::DEFAULT)].into_iter().flatten() {
            let mut stream = Stream::new(Chain::new(level.config()));
            let mut w = BitWriter::new();
            let mut out = Vec::new();
            for piece in input.chunks(70_000) {
                stream.write(piece, &mut w, &mut out);
                let chain = stream.parser_mut();
                let tables = &mut chain.tables;
                for entry in tables.head3.iter_mut().chain(tables.head4.iter_mut()) {
                    *entry = next() as u16;
                }
                for link in tables.links.iter_mut() {
                    *link = u64::from(next()) << 32 | u64::from(next());
                }
                chain.ahead.heads.near = next() as u16;
                chain.ahead.heads.link = u64::from(next()) * 0x0001_0000_0001;
            }
            stream.finish(&mut w, &mut out);
            let options = crate::deflate::InflateOptions::default();
            let decoded = crate::deflate::inflate(&out, &options);
            assert!(decoded.is_ok_and(|d| d == input), "{level:?}");
        }
    }

    #[test]
    fn no_match_starts_past_the_bytes_of_a_block() {
        // Every position of the text starts a match one byte longer and
        // nearer than the position before it, so that a lazy parse
        // would put off its choice 200 times, across the block's end.
        use super::super::block::Block;
        use super::super::level::Level;
        let mut next = rng(3);
        let text: Vec<u8> = (0..600).map(|_| next() as u8).collect();
        let mut copies = Vec::new();
        for k in 0..200 {
            copies.extend_from_slice(&text[k..2 * k + 4]);
            copies.push(!text[2 * k + 4]);
        }
        let lead = 50;
        let noise = BLOCK_BYTES - lead - copies.len();
        let mut data: Vec<u8> = (0..noise).map(|_| next() as u8).collect();
        data.extend_from_slice(&copies);
        data.extend_from_slice(&text);
        data.extend((0..600).map(|_| next() as u8));
        for level in 4..=9 {
            let config = Level::new(level).map(Level::config);
            let mut chain = Chain::new(config.unwrap_or(Level::DEFAULT.config()));
            let mut window = Window {
                ring: Ring::new(),
                end: data.len(),
                pos: 0,
                block: Block::with_matches(BLOCK_SEQS),
                block_start: 0,
                run_start: 0,
            };
            window.ring.write(0, &data);
            let stop = data.len() - Chain::LOOKAHEAD;
            assert!(chain.run::<false>(&mut window, stop), "{level}");
            assert!(window.pos < BLOCK_BYTES + MAX_MATCH, "{level}");
            if chain.nice == MAX_MATCH {
                // The match of the block's last position ends it.
                assert_eq!(window.pos, BLOCK_BYTES + lead + 2, "{level}");
            }
        }
    }

    #[test]
    fn a_code_of_few_values_is_short() {
        let counts = |values: usize, each: u32| {
            let mut counts = [0; 256];
            counts[..values].fill(each);
            counts
        };
        // Too few to tell.
        assert_eq!(code_bits(&[0; 256]), 0);
        assert_eq!(code_bits(&counts(4, 63)), 0);
        assert_eq!(code_bits(&counts(4, 64)), 2 * 16);
        assert_eq!(code_bits(&counts(16, 100)), 4 * 16);
        assert_eq!(code_bits(&[9; 256]), 8 * 16);
        // Half of the bytes take one bit, the others three.
        let mut skewed = counts(5, 100);
        skewed[0] = 400;
        assert_eq!(code_bits(&skewed), 2 * 16);
    }

    #[test]
    fn a_match_must_cost_less_than_its_bytes() {
        // Nothing known about the literals: every match is taken.
        assert_eq!(shortest_match(0, None), 3);
        assert_eq!(shortest_match(0, Some([1000; 6])), 3);
        // Matches of 18 bits against literals of 8, 5, 4 and 2 bits.
        assert_eq!(shortest_match(8 * 16, None), 3);
        assert_eq!(shortest_match(5 * 16, None), 4);
        assert_eq!(shortest_match(4 * 16, None), 5);
        assert_eq!(shortest_match(2 * 16, None), 9);
        // The cost of each length counts: here 3 bytes cost 14 bits,
        // and 4 to 8 bytes 20.
        let costs = Some([14 * 16, 20 * 16, 20 * 16, 20 * 16, 20 * 16, 20 * 16]);
        assert_eq!(shortest_match(5 * 16, costs), 3);
        assert_eq!(shortest_match(14 * 16 / 3, costs), 5);
        assert_eq!(shortest_match(3 * 16, costs), 7);
        assert_eq!(shortest_match(5 * 8, costs), 9);
    }

    #[test]
    fn four_letters_compress_without_short_matches() {
        // Random letters of four hold 2 bits each, and a short match
        // costs more than that: from the second block on, none is taken.
        // At level 2 the first block is all matches, and its bytes are
        // counted in place of its literals.
        use super::super::level::Level;
        use super::super::window::Stream;
        use super::super::writer::BitWriter;
        let mut next = rng(21);
        let input: Vec<u8> = (0..400_000)
            .map(|_| b"ACGT"[(next() >> 7) as usize % 4])
            .collect();
        for level in [Level::new(2), Some(Level::DEFAULT)].into_iter().flatten() {
            let mut stream = Stream::new(Chain::new(level.config()));
            let mut w = BitWriter::new();
            let mut out = Vec::new();
            stream.write(&input, &mut w, &mut out);
            assert!(stream.parser_mut().min_len >= 8, "{level:?}");
            stream.finish(&mut w, &mut out);
            let options = crate::deflate::InflateOptions::default();
            let decoded = crate::deflate::inflate(&out, &options);
            assert!(decoded.is_ok_and(|d| d == input), "{level:?}");
            // With matches of 3 bytes and more it takes over 118 000.
            assert!(out.len() < 114_000, "{level:?} {}", out.len());
        }
    }

    #[test]
    fn a_better_match_is_longer_or_much_nearer() {
        assert!(better(5, 100, 4, 100));
        assert!(!better(4, 100, 4, 100));
        assert!(!better(3, 1, 4, 100));
        // One byte more is worth a distance up to twice as far.
        assert!(better(5, 2 * 100, 4, 100));
        assert!(!better(5, 8 * 100, 4, 100));
        // The same length is worth it from an eighth of the distance.
        assert!(better(4, 100, 4, 800));
        assert!(!better(4, 100, 4, 400));
    }
}
