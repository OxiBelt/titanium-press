//! The LZ77 stage: a sliding window with hash chains, the match search and
//! the greedy and lazy parsers.
//!
//! The window buffer holds up to 64 KiB. Positions are indices into it and
//! fit in `u16`; position 0 doubles as the empty chain link. Once the
//! parse position reaches [`SLIDE_AT`], the buffer and the chain tables
//! slide down by 32 KiB.
//!
//! The hash chains link the positions whose next 4 bytes hash alike.
//! Lazy levels also keep the latest position of each 3-byte hash, for the
//! 3-byte matches the chains miss. Levels with a chain depth of at least
//! [`SWITCH_CHAIN`] switch chains during a search: a longer match must
//! also match the 4 bytes at every offset `i` within the current best
//! match, so the search may follow the chain of whichever offset skips
//! the most candidates (as zlib-ng does at level 9). Every candidate is
//! still compared byte by byte.
//!
//! The parse advances only while at least [`MIN_LOOKAHEAD`] bytes follow
//! the current position, except when flushing or finishing. Every search
//! then sees the same bytes and every slide happens at the same position,
//! so the output does not depend on how the input was split into calls.
//!
//! The parse is generic over the two steps of the search that SIMD
//! speeds up ([`Search`]): the length of a match and the bound from the
//! chain links of a match when switching chains. When [`crate::accel`]
//! selects a kernel, the whole parse of a lazy level (4 to 9) runs as that
//! kernel's copy, compiled for its processor features (`x86_64`,
//! `aarch64`); every kernel gives exactly the portable steps' results, so
//! the output stays the same.

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(test)]
mod tests;
#[cfg(target_arch = "x86_64")]
mod x86_64;

use super::block::Block;
use super::level::{Config, Parser};
use super::writer::BitWriter;
use crate::accel::{self, Backend, Candidate};

/// A kernel: [`Lz::parse_with`] run with its own [`Search`] steps.
type Kernel = fn(&mut Lz, &mut BitWriter, &mut Vec<u8>, bool);

/// The kernels of this target, the best first.
#[cfg(target_arch = "x86_64")]
const CANDIDATES: &[Candidate<Kernel>] = &x86_64::CANDIDATES;
#[cfg(target_arch = "aarch64")]
const CANDIDATES: &[Candidate<Kernel>] = &aarch64::CANDIDATES;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const CANDIDATES: &[Candidate<Kernel>] = &[];

/// The backend of the match search now ([`crate::accel`]) at the lazy
/// levels (4 to 9); the greedy levels always use the portable code.
pub(crate) fn backend() -> Backend {
    accel::select(CANDIDATES).map_or(Backend::PORTABLE, |(backend, _)| backend)
}

/// The kernel that [`Lz::parse`] uses now, or `None` for the portable
/// code. Tests may choose one for the current thread (`tests::FORCE`).
fn kernel() -> Option<Kernel> {
    #[cfg(test)]
    if let Some(forced) = tests::FORCE.get() {
        return forced;
    }
    accel::select(CANDIDATES).map(|(_, kernel)| kernel)
}

/// The steps of the match search that kernels implement. Each kernel
/// returns exactly what [`Portable`] returns, for any arguments that meet
/// the documented conditions, and stays in bounds for any arguments.
trait Search: Copy {
    /// The length of the common prefix of `buf[a..]` and `buf[b..]`, at
    /// most `max_len`. `a + max_len` and `b + max_len` are at most
    /// [`BUF_SIZE`]; the bytes after them, up to [`BUF_PADDED`], may be
    /// read.
    fn common_prefix(self, buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize;

    /// The bound on the next candidate from the chain links of the `n`
    /// positions from `candidate` ([`Lz::switch_chain`]): `None` when a
    /// link `p = prev[(candidate + i) % WSIZE]` below `candidate + i`
    /// (not stale) is at most `limit + i`, which leaves no candidate in
    /// the window; otherwise the least `(p - i) << 8 | i` over the links
    /// below `candidate + i`, or `u32::MAX` without one. `n` is at most
    /// 255 and `candidate + n` at most `BUF_SIZE`.
    fn chain_bound(
        self,
        prev: &[u16; WSIZE],
        candidate: usize,
        n: usize,
        limit: usize,
    ) -> Option<u32>;
}

/// The portable [`Search`] steps.
#[derive(Clone, Copy, Debug)]
struct Portable;

impl Search for Portable {
    #[inline(always)]
    fn common_prefix(self, buf: &[u8; BUF_PADDED], a: usize, b: usize, max_len: usize) -> usize {
        let (x, y) = (&buf[a..], &buf[b..]);
        common_prefix(&x[..max_len], &y[..max_len])
    }

    #[inline(always)]
    fn chain_bound(
        self,
        prev: &[u16; WSIZE],
        candidate: usize,
        n: usize,
        limit: usize,
    ) -> Option<u32> {
        let mut next = usize::MAX;
        let mut off = 0;
        for i in 0..n {
            let p = usize::from(prev[(candidate + i) % WSIZE]);
            if p >= candidate + i {
                // A stale link: no bound from this offset.
                continue;
            }
            if p <= limit + i {
                return None;
            }
            if p - i < next {
                next = p - i;
                off = i;
            }
        }
        Some(if next == usize::MAX {
            u32::MAX
        } else {
            (next << 8 | off) as u32
        })
    }
}

/// The DEFLATE window size.
const WSIZE: usize = 1 << 15;
const WMASK: usize = WSIZE - 1;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
/// The lookahead the parse needs before a step, as in zlib.
const MIN_LOOKAHEAD: usize = MAX_MATCH + MIN_MATCH + 1;
/// The farthest match distance, as in zlib: the window minus the
/// lookahead, which keeps the source of every match inside the buffer
/// across a slide.
const MAX_DIST: usize = WSIZE - MIN_LOOKAHEAD;
/// The window buffer size.
const BUF_SIZE: usize = 2 * WSIZE;
/// The window buffer with padding past its end, so that a position below
/// [`BUF_SIZE`] can read a few bytes ahead without a bounds check, and a
/// [`Search::common_prefix`] kernel a whole vector of up to 64 bytes.
const BUF_PADDED: usize = BUF_SIZE + 64;
/// The parse position at which the window slides.
const SLIDE_AT: usize = WSIZE + MAX_DIST;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// The bytes a chain hash covers: a position is inserted into the chains
/// once this many bytes follow it.
const HASH_BYTES: usize = 4;
const HASH3_BITS: u32 = 12;
const HASH3_SIZE: usize = 1 << HASH3_BITS;
/// The least chain depth of the levels that switch chains (6 to 9).
const SWITCH_CHAIN: usize = 128;
/// Lazy parsing drops 3-byte matches farther than this, as zlib does.
const TOO_FAR: usize = 4096;
/// Lazy parsing leaves the positions inside matches longer than this out
/// of the 3-byte table.
const LONG_MATCH: usize = 128;
/// The empty chain link.
const NIL: u16 = 0;

// Positions fit in `u16`, and a slide keeps the full match distance.
const _: () = assert!(BUF_SIZE <= 1 << 16);
const _: () = assert!(SLIDE_AT + MIN_LOOKAHEAD == BUF_SIZE);
// The positions inside a greedy match are inserted when 3 bytes follow
// the match, which `HASH_BYTES` needs.
const _: () = assert!(HASH_BYTES == MIN_MATCH + 1);

/// The 2 bytes at `p` in `buf`, little-endian. `p` is taken modulo
/// [`BUF_SIZE`], which with the padding needs no bounds check.
#[inline(always)]
fn read_u16(buf: &[u8; BUF_PADDED], p: usize) -> u16 {
    let p = p % BUF_SIZE;
    u16::from_le_bytes([buf[p], buf[p + 1]])
}

/// The 4 bytes at `p` in `buf`, little-endian, as for [`read_u16`].
#[inline(always)]
fn read_u32(buf: &[u8; BUF_PADDED], p: usize) -> u32 {
    let p = p % BUF_SIZE;
    u32::from_le_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]])
}

/// The chain hash of the 4 bytes at `p` in `buf`.
#[inline(always)]
fn hash4(buf: &[u8; BUF_PADDED], p: usize) -> usize {
    (read_u32(buf, p).wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

/// The hash of the 3 bytes at `p` in `buf` and an entry of the 3-byte
/// table for them: the position in the low 16 bits and their last two
/// bytes, a tag that rules out most collisions, in the high 16 bits.
#[inline(always)]
fn hash3(buf: &[u8; BUF_PADDED], p: usize) -> (usize, u32) {
    let v = read_u32(buf, p) & 0x00ff_ffff;
    let h = (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH3_BITS)) as usize;
    (h, (v >> 8) << 16 | p as u32 & 0xffff)
}

/// The length of the common prefix of `a` and `b` (of equal length),
/// compared eight bytes at a time.
#[inline(always)]
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let (a_words, a_rest) = a.as_chunks::<8>();
    let (b_words, b_rest) = b.as_chunks::<8>();
    for (i, (x, y)) in a_words.iter().zip(b_words).enumerate() {
        let diff = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if diff != 0 {
            return i * 8 + (diff.trailing_zeros() / 8) as usize;
        }
    }
    let done = a_words.len() * 8;
    done + a_rest
        .iter()
        .zip(b_rest)
        .take_while(|(x, y)| x == y)
        .count()
}

/// The LZ77 state of a compressing [`Deflater`](super::Deflater).
#[derive(Clone)]
pub(super) struct Lz {
    config: Config,
    /// The window: history followed by unparsed input, in `buf[..end]`;
    /// the rest is zero or stale.
    buf: Box<[u8; BUF_PADDED]>,
    /// The end of the input in `buf`.
    end: usize,
    /// The parse position in `buf`.
    pos: usize,
    /// The most recent position of each chain hash.
    head: Box<[u16; HASH_SIZE]>,
    /// The previous position with the same chain hash, by position mod
    /// 32 KiB.
    prev: Box<[u16; WSIZE]>,
    /// Lazy levels: the most recent entry (see [`hash3`]) of each 3-byte
    /// hash.
    head3: Option<Box<[u32; HASH3_SIZE]>>,
    /// The entry that the last insertion replaced in `head3`.
    last3: u32,
    /// The first position not inserted into the chains because fewer
    /// than [`HASH_BYTES`] bytes followed it at the time, if any.
    uninserted: Option<usize>,
    /// Lazy parsing: whether the byte before `pos` is still pending.
    match_available: bool,
    /// Lazy parsing: the match found at the previous position.
    match_len: usize,
    match_dist: usize,
    /// The symbols of the current block.
    block: Block,
    /// Where the current block's input starts in `buf`, unless a slide
    /// dropped it.
    block_start: Option<usize>,
    /// The search steps so far: candidates and chain offsets examined.
    #[cfg(test)]
    work: core::cell::Cell<u64>,
}

impl core::fmt::Debug for Lz {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Lz")
            .field("config", &self.config)
            .field("pos", &self.pos)
            .field("block", &self.block)
            .finish_non_exhaustive()
    }
}

impl Lz {
    pub(super) fn new(config: Config) -> Self {
        Self {
            config,
            buf: Box::new([0; BUF_PADDED]),
            end: 0,
            pos: 0,
            head: Box::new([NIL; HASH_SIZE]),
            prev: Box::new([NIL; WSIZE]),
            head3: (config.parser == Parser::Lazy).then(|| Box::new([0; HASH3_SIZE])),
            last3: 0,
            uninserted: None,
            match_available: false,
            match_len: MIN_MATCH - 1,
            match_dist: 0,
            block: Block::new(),
            block_start: Some(0),
            #[cfg(test)]
            work: core::cell::Cell::new(0),
        }
    }

    /// Primes the window with the end of `dictionary`, before any input.
    pub(super) fn set_dictionary(&mut self, dictionary: &[u8]) {
        debug_assert!(self.end == 0);
        let start = dictionary.len().saturating_sub(MAX_DIST);
        let dictionary = &dictionary[start..];
        self.buf[..dictionary.len()].copy_from_slice(dictionary);
        self.end = dictionary.len();
        for p in 0..self.end {
            self.try_insert(p);
        }
        self.pos = self.end;
        self.block_start = Some(self.pos);
    }

    /// Parses `input`, emitting every block that fills up.
    pub(super) fn write(&mut self, mut input: &[u8], w: &mut BitWriter, out: &mut Vec<u8>) {
        while !input.is_empty() {
            // The parse leaves fewer than MIN_LOOKAHEAD bytes, and slides
            // once it is past SLIDE_AT, so there is room.
            let room = BUF_SIZE - self.end;
            let (now, later) = input.split_at(room.min(input.len()));
            self.buf[self.end..self.end + now.len()].copy_from_slice(now);
            self.end += now.len();
            input = later;
            self.parse(w, out, false);
        }
    }

    /// Parses the rest of the input and emits the current block, if any,
    /// then an empty stored block, which ends byte-aligned.
    pub(super) fn flush(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
        self.parse(w, out, true);
        if !self.block.is_empty() {
            self.emit_block(self.pos, false, w, out);
        }
        super::block::write_stored(w, out, &[], false);
    }

    /// Parses the rest of the input and emits the final block.
    pub(super) fn finish(&mut self, w: &mut BitWriter, out: &mut Vec<u8>) {
        self.parse(w, out, true);
        self.emit_block(self.pos, true, w, out);
        w.align(out);
    }

    /// Emits the current block, which covers the input up to `end`.
    fn emit_block(&mut self, end: usize, last: bool, w: &mut BitWriter, out: &mut Vec<u8>) {
        debug_assert!(end <= self.end);
        let raw = self.block_start.and_then(|start| self.buf.get(start..end));
        self.block.emit(w, out, raw, last);
        self.block_start = Some(end);
    }

    #[inline(always)]
    fn push_literal(&mut self, at: usize, w: &mut BitWriter, out: &mut Vec<u8>) {
        if self.block.is_full() {
            self.emit_block(at, false, w, out);
        }
        self.block.literal(self.buf[at % BUF_SIZE]);
    }

    #[inline(always)]
    fn push_match(
        &mut self,
        at: usize,
        len: usize,
        dist: usize,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
    ) {
        if self.block.is_full() {
            self.emit_block(at, false, w, out);
        }
        self.block.matched(len, dist);
    }

    /// Inserts position `p` into its hash chain and returns the previous
    /// head of the chain; with `LAZY`, also into the 3-byte table, noting
    /// the entry it replaces in `last3`. `p + HASH_BYTES` is at most the
    /// input end.
    #[inline(always)]
    fn insert<const LAZY: bool>(&mut self, p: usize) -> usize {
        debug_assert!(p + HASH_BYTES <= self.end);
        let h = hash4(&self.buf, p);
        let old = self.head[h];
        self.prev[p & WMASK] = old;
        self.head[h] = p as u16;
        if LAZY && let Some(head3) = &mut self.head3 {
            let (h3, entry) = hash3(&self.buf, p);
            self.last3 = head3[h3];
            head3[h3] = entry;
        }
        usize::from(old)
    }

    /// Inserts `p` when enough bytes follow it, or records it as
    /// uninserted.
    #[inline(always)]
    fn try_insert(&mut self, p: usize) {
        if p + HASH_BYTES <= self.end {
            if self.config.parser == Parser::Lazy {
                self.insert::<true>(p);
            } else {
                self.insert::<false>(p);
            }
        } else if self.uninserted.is_none() {
            self.uninserted = Some(p);
        }
    }

    /// Slides the window down by 32 KiB.
    fn slide(&mut self) {
        self.buf.copy_within(WSIZE..self.end, 0);
        self.end -= WSIZE;
        self.pos -= WSIZE;
        self.block_start = self.block_start.and_then(|s| s.checked_sub(WSIZE));
        self.uninserted = self.uninserted.and_then(|p| p.checked_sub(WSIZE));
        let shift = |v: &mut u16| {
            *v = v.saturating_sub(WSIZE as u16);
        };
        self.head.iter_mut().for_each(shift);
        self.prev.iter_mut().for_each(shift);
        if let Some(head3) = &mut self.head3 {
            for entry in head3.iter_mut() {
                let p = (*entry & 0xffff).saturating_sub(WSIZE as u32);
                *entry = *entry & !0xffff | p;
            }
        }
    }

    /// Parses while enough lookahead remains, or to the end of the input
    /// when `flush` is set.
    fn parse(&mut self, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
        // Insert the positions left out by a flush or a dictionary, now
        // that more bytes may follow them.
        if let Some(first) = self.uninserted.take() {
            for p in first..self.pos {
                self.try_insert(p);
            }
        }
        // The greedy levels spend their time in insertion and short chain
        // walks, where the kernels gained nothing (level 1 lost 3.5% on a
        // Zen 5), so only the lazy levels use them.
        let kernel = match self.config.parser {
            Parser::Lazy => kernel(),
            Parser::Greedy | Parser::Stored | Parser::Fast => None,
        };
        match kernel {
            Some(kernel) => kernel(self, w, out, flush),
            None => self.parse_with(Portable, w, out, flush),
        }
    }

    /// [`Lz::parse`] with the search steps of `search`. Kernels call it
    /// from a function compiled for their processor features, into which
    /// it is inlined with the whole parse.
    #[inline(always)]
    fn parse_with<S: Search>(
        &mut self,
        search: S,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        flush: bool,
    ) {
        match self.config.parser {
            Parser::Lazy if self.config.chain >= SWITCH_CHAIN => {
                self.parse_lazy::<S, true>(search, w, out, flush);
            }
            Parser::Lazy => self.parse_lazy::<S, false>(search, w, out, flush),
            Parser::Greedy | Parser::Stored | Parser::Fast => {
                self.parse_greedy(search, w, out, flush);
            }
        }
    }

    /// The longest match at `pos` longer than `best_len`, following the
    /// hash chain from `candidate`: `(length, distance)`, or `(0, 0)`.
    /// Every candidate is compared byte by byte, so hash collisions never
    /// produce a false match. A candidate is only compared in full when
    /// its 2 bytes at the start and the 2 bytes ending at `best_len`
    /// match, which any longer match must (`best_len` is at least 2).
    ///
    /// With `SWITCH`, all positions before `pos` are in the chains (lazy
    /// parsing inserts them all), and the search follows the chain of
    /// `candidate + off` for the offset `off` whose chain reaches back
    /// the farthest, which skips candidates that cannot match at `off`.
    #[inline(always)]
    fn longest_match<S: Search, const SWITCH: bool>(
        &self,
        search: S,
        pos: usize,
        mut candidate: usize,
        mut best_len: usize,
    ) -> (usize, usize) {
        debug_assert!(best_len >= MIN_MATCH - 1);
        let config = &self.config;
        let max_len = MAX_MATCH.min(self.end - pos);
        if best_len >= max_len {
            return (0, 0);
        }
        let nice = config.nice.min(max_len);
        let mut chain = config.chain;
        if best_len >= config.good {
            chain = (chain >> 2).max(1);
        }
        let limit = pos.saturating_sub(MAX_DIST);
        let buf = &*self.buf;
        let head = &*self.head;
        let prev = &*self.prev;
        let scan_start = read_u16(buf, pos);
        let mut scan_end = read_u16(buf, pos + best_len - 1);
        let mut best_dist = 0;
        // The chain followed holds `candidate + off`.
        let mut off = 0;
        if SWITCH && best_len >= HASH_BYTES {
            // A longer match also matches the 4 bytes at each offset up
            // to `best_len - 3`. The latest position with those bytes
            // bounds where it can start; without one, there is none.
            // Matches starting less than `i` bytes back are not in the
            // chain of offset `i` yet, and may be missed.
            #[cfg(test)]
            self.work.set(self.work.get() + best_len as u64);
            for i in 1..=best_len - 3 {
                let p = usize::from(head[hash4(buf, pos + i)]);
                if p <= limit + i {
                    return (0, 0);
                }
                if p - i < candidate {
                    candidate = p - i;
                    off = i;
                }
            }
        }
        loop {
            debug_assert!(candidate < pos && candidate >= limit);
            #[cfg(test)]
            self.work.set(self.work.get() + 1);
            if read_u16(buf, candidate + best_len - 1) == scan_end
                && read_u16(buf, candidate) == scan_start
            {
                let len = search.common_prefix(buf, pos, candidate, max_len);
                if len > best_len {
                    best_len = len;
                    best_dist = pos - candidate;
                    if len >= nice {
                        break;
                    }
                    scan_end = read_u16(buf, pos + best_len - 1);
                    if SWITCH && candidate + len < pos {
                        // The positions of this match are all in the
                        // chains: switch to the farthest-reaching one.
                        let Some(next) = self.switch_chain(search, pos, candidate, len, &mut off)
                        else {
                            break;
                        };
                        chain -= 1;
                        if len >= config.good {
                            // A good match is in hand: search less.
                            chain = chain.min(config.chain >> 3);
                        }
                        if chain == 0 {
                            break;
                        }
                        candidate = next;
                        continue;
                    }
                }
            }
            let next = usize::from(prev[(candidate + off) % WSIZE]);
            chain -= 1;
            if next <= limit + off || next >= candidate + off || chain == 0 {
                break;
            }
            candidate = next - off;
        }
        if best_dist == 0 {
            (0, 0)
        } else {
            (best_len, best_dist)
        }
    }

    /// After a match of `len` bytes at `candidate` for `pos`, which ends
    /// before `pos`, the next candidate that can match longer and the
    /// chain offset to reach it from, or `None` when no such candidate is
    /// in the window. For each offset `i` up to `len - 4` the previous
    /// position of `candidate + i` in its chain bounds the next candidate
    /// to that position minus `i`; so does the latest position with the
    /// 4 bytes at `len - 3`, which include the byte a longer match needs.
    #[inline(always)]
    fn switch_chain<S: Search>(
        &self,
        search: S,
        pos: usize,
        candidate: usize,
        len: usize,
        off: &mut usize,
    ) -> Option<usize> {
        let limit = pos.saturating_sub(MAX_DIST);
        #[cfg(test)]
        self.work.set(self.work.get() + len as u64);
        // Every candidate on a chain shares the 4-byte hash of its
        // position, and two 4-byte strings that differ in one byte never
        // hash alike, so a match from a chain is at least 4 bytes long.
        debug_assert!(len >= HASH_BYTES && candidate + len < pos);
        let bound = search.chain_bound(&self.prev, candidate, len - HASH_BYTES + 1, limit)?;
        let mut next = usize::MAX;
        if bound != u32::MAX {
            next = (bound >> 8) as usize;
            *off = (bound & 0xff) as usize;
        }
        let i = len - 3;
        let p = usize::from(self.head[hash4(&self.buf, pos + i)]);
        if p < candidate + i && p > limit + i && p - i < next {
            next = p - i;
            *off = i;
        }
        (next != usize::MAX).then_some(next)
    }

    /// A match of at least 3 bytes at `pos`, at most `max_dist` back,
    /// from `entry` of the 3-byte table: `(length, distance)`, or
    /// `(0, 0)`. At least 4 bytes follow `pos`.
    #[inline(always)]
    fn match3<S: Search>(
        &self,
        search: S,
        pos: usize,
        entry: u32,
        max_dist: usize,
    ) -> (usize, usize) {
        let max_len = MAX_MATCH.min(self.end - pos);
        debug_assert!(max_len >= HASH_BYTES);
        let buf = &*self.buf;
        let c = (entry & 0xffff) as usize;
        let dist = pos.wrapping_sub(c);
        let (_, own) = hash3(buf, pos);
        // A single branch, rarely taken on data without matches.
        let far = u32::from(dist.wrapping_sub(1) >= max_dist);
        if far | (entry ^ own) >> 16 != 0
            || (read_u32(buf, c) ^ read_u32(buf, pos)) & 0x00ff_ffff != 0
        {
            return (0, 0);
        }
        (search.common_prefix(buf, pos, c, max_len), dist)
    }

    /// Levels 1-3: take the longest match at each position.
    #[inline(always)]
    fn parse_greedy<S: Search>(
        &mut self,
        search: S,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        flush: bool,
    ) {
        let insert_limit = self.config.lazy;
        loop {
            if self.pos >= SLIDE_AT {
                self.slide();
            }
            let pos = self.pos;
            let lookahead = self.end - pos;
            if lookahead < MIN_LOOKAHEAD && (!flush || lookahead == 0) {
                break;
            }
            let mut found = (0, 0);
            if lookahead >= HASH_BYTES {
                let head = self.insert::<false>(pos);
                if head != 0 && head < pos && pos - head <= MAX_DIST {
                    found = self.longest_match::<S, false>(search, pos, head, MIN_MATCH - 1);
                }
            }
            let (len, dist) = found;
            if len >= MIN_MATCH {
                self.push_match(pos, len, dist, w, out);
                if len <= insert_limit && lookahead - len >= HASH_BYTES - 1 {
                    for p in pos + 1..pos + len {
                        self.insert::<false>(p);
                    }
                }
                self.pos = pos + len;
            } else {
                self.push_literal(pos, w, out);
                self.pos = pos + 1;
            }
        }
        if flush {
            self.note_uninserted();
        }
    }

    /// Levels 4-9: defer each match by one position and keep it only when
    /// the next position has no longer match (zlib's lazy evaluation).
    /// `SWITCH` selects chain switching in the search.
    #[inline(always)]
    fn parse_lazy<S: Search, const SWITCH: bool>(
        &mut self,
        search: S,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        flush: bool,
    ) {
        let max_lazy = self.config.lazy;
        loop {
            if self.pos >= SLIDE_AT {
                self.slide();
            }
            let pos = self.pos;
            let lookahead = self.end - pos;
            if lookahead < MIN_LOOKAHEAD && (!flush || lookahead == 0) {
                break;
            }
            let prev_len = self.match_len;
            let prev_dist = self.match_dist;
            self.match_len = MIN_MATCH - 1;
            self.match_dist = 0;
            if lookahead >= HASH_BYTES {
                let head = self.insert::<true>(pos);
                let entry3 = self.last3;
                if head != 0 && head < pos && prev_len < max_lazy && pos - head <= MAX_DIST {
                    let (len, dist) = self.longest_match::<S, SWITCH>(search, pos, head, prev_len);
                    if len >= MIN_MATCH && !(len == MIN_MATCH && dist > TOO_FAR) {
                        self.match_len = len;
                        self.match_dist = dist;
                    }
                }
                if prev_len < MIN_MATCH && self.match_len < MIN_MATCH {
                    // The chains only hold 4-byte hashes: look for a
                    // nearby 3-byte match.
                    let (len, dist) = self.match3(search, pos, entry3, TOO_FAR);
                    if len >= MIN_MATCH {
                        self.match_len = len;
                        self.match_dist = dist;
                    }
                }
            }
            if prev_len >= MIN_MATCH && self.match_len <= prev_len {
                // The match at pos - 1 wins: emit it and insert the
                // positions it covers.
                self.push_match(pos - 1, prev_len, prev_dist, w, out);
                let next = pos - 1 + prev_len;
                // The 3-byte table leaves out the positions inside a
                // long match: it serves nearby short matches, and
                // updating it costs more than it gains there.
                let table3 = prev_len <= LONG_MATCH;
                for p in pos + 1..next {
                    if p + HASH_BYTES <= self.end {
                        if table3 {
                            self.insert::<true>(p);
                        } else {
                            self.insert::<false>(p);
                        }
                    }
                }
                self.pos = next;
                self.match_available = false;
                self.match_len = MIN_MATCH - 1;
                self.match_dist = 0;
            } else {
                if self.match_available {
                    self.push_literal(pos - 1, w, out);
                }
                self.match_available = true;
                self.pos = pos + 1;
            }
        }
        if flush {
            if self.match_available {
                self.push_literal(self.pos - 1, w, out);
                self.match_available = false;
            }
            self.match_len = MIN_MATCH - 1;
            self.match_dist = 0;
            self.note_uninserted();
        }
    }

    /// After parsing to the end of the input, records the last positions
    /// that could not be inserted for lack of following bytes.
    fn note_uninserted(&mut self) {
        let first = self.end.saturating_sub(HASH_BYTES - 1);
        if self.uninserted.is_none() && first < self.end {
            self.uninserted = Some(first);
        }
    }
}
