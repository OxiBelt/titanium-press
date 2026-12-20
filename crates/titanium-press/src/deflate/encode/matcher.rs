//! The LZ77 stage: a sliding window with hash chains, the match search and
//! the greedy and lazy parsers.
//!
//! The window buffer holds up to 64 KiB. Positions are indices into it and
//! fit in `u16`; position 0 doubles as the empty chain link. Once the
//! parse position reaches [`SLIDE_AT`], the buffer and the chain tables
//! slide down by 32 KiB.
//!
//! The parse advances only while at least [`MIN_LOOKAHEAD`] bytes follow
//! the current position, except when flushing or finishing. Every search
//! then sees the same bytes and every slide happens at the same position,
//! so the output does not depend on how the input was split into calls.

use super::block::Block;
use super::level::{Config, Parser};
use super::writer::BitWriter;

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
/// [`BUF_SIZE`] can read a few bytes ahead without a bounds check.
const BUF_PADDED: usize = BUF_SIZE + 8;
/// The parse position at which the window slides.
const SLIDE_AT: usize = WSIZE + MAX_DIST;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// Lazy parsing drops 3-byte matches farther than this, as zlib does.
const TOO_FAR: usize = 4096;
/// The empty chain link.
const NIL: u16 = 0;

// Positions fit in `u16`, and a slide keeps the full match distance.
const _: () = assert!(BUF_SIZE <= 1 << 16);
const _: () = assert!(SLIDE_AT + MIN_LOOKAHEAD == BUF_SIZE);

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

/// The hash of the 3 bytes at `p` in `buf`.
#[inline(always)]
fn hash3(buf: &[u8; BUF_PADDED], p: usize) -> usize {
    let v = read_u32(buf, p) & 0x00ff_ffff;
    (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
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
    /// The most recent position of each hash value.
    head: Box<[u16; HASH_SIZE]>,
    /// The previous position with the same hash, by position mod 32 KiB.
    prev: Box<[u16; WSIZE]>,
    /// The first position not inserted into the chains because fewer
    /// than 3 bytes followed it at the time, if any.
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
            uninserted: None,
            match_available: false,
            match_len: MIN_MATCH - 1,
            match_dist: 0,
            block: Block::new(),
            block_start: Some(0),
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
    /// head of the chain. `p + 3` is at most the input end.
    #[inline(always)]
    fn insert(&mut self, p: usize) -> usize {
        debug_assert!(p + MIN_MATCH <= self.end);
        let h = hash3(&self.buf, p);
        let old = self.head[h];
        self.prev[p & WMASK] = old;
        self.head[h] = p as u16;
        usize::from(old)
    }

    /// Inserts `p` when 3 bytes follow it, or records it as uninserted.
    #[inline(always)]
    fn try_insert(&mut self, p: usize) {
        if p + MIN_MATCH <= self.end {
            self.insert(p);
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
        match self.config.parser {
            Parser::Lazy => self.parse_lazy(w, out, flush),
            Parser::Greedy | Parser::Stored => self.parse_greedy(w, out, flush),
        }
    }

    /// The longest match at `pos` longer than `best_len`, following the
    /// hash chain from `candidate`: `(length, distance)`, or `(0, 0)`.
    /// Every candidate is compared byte by byte, so hash collisions never
    /// produce a false match. A candidate is only compared in full when
    /// its 2 bytes at the start and the 2 bytes ending at `best_len`
    /// match, which any longer match must (`best_len` is at least 2).
    #[inline(always)]
    fn longest_match(
        &self,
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
        let prev = &*self.prev;
        let scan = &buf[pos..pos + max_len];
        let scan_start = read_u16(buf, pos);
        let mut scan_end = read_u16(buf, pos + best_len - 1);
        let mut best_dist = 0;
        loop {
            debug_assert!(candidate < pos && candidate >= limit);
            if read_u16(buf, candidate + best_len - 1) == scan_end
                && read_u16(buf, candidate) == scan_start
            {
                let len = common_prefix(scan, &buf[candidate..candidate + max_len]);
                if len > best_len {
                    best_len = len;
                    best_dist = pos - candidate;
                    if len >= nice {
                        break;
                    }
                    scan_end = read_u16(buf, pos + best_len - 1);
                }
            }
            let next = usize::from(prev[candidate % WSIZE]);
            chain -= 1;
            if next <= limit || next >= candidate || chain == 0 {
                break;
            }
            candidate = next;
        }
        if best_dist == 0 {
            (0, 0)
        } else {
            (best_len, best_dist)
        }
    }

    /// Levels 1-3: take the longest match at each position.
    fn parse_greedy(&mut self, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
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
            if lookahead >= MIN_MATCH {
                let head = self.insert(pos);
                if head != 0 && head < pos && pos - head <= MAX_DIST {
                    found = self.longest_match(pos, head, MIN_MATCH - 1);
                }
            }
            let (len, dist) = found;
            if len >= MIN_MATCH {
                self.push_match(pos, len, dist, w, out);
                if len <= insert_limit && lookahead - len >= MIN_MATCH {
                    for p in pos + 1..pos + len {
                        self.insert(p);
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
    fn parse_lazy(&mut self, w: &mut BitWriter, out: &mut Vec<u8>, flush: bool) {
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
            if lookahead >= MIN_MATCH {
                let head = self.insert(pos);
                if head != 0 && head < pos && prev_len < max_lazy && pos - head <= MAX_DIST {
                    let (len, dist) = self.longest_match(pos, head, prev_len);
                    if len >= MIN_MATCH && !(len == MIN_MATCH && dist > TOO_FAR) {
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
                for p in pos + 1..next {
                    if p + MIN_MATCH <= self.end {
                        self.insert(p);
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
        let first = self.end.saturating_sub(MIN_MATCH - 1);
        if self.uninserted.is_none() && first < self.end {
            self.uninserted = Some(first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_prefix_lengths() {
        let a: Vec<u8> = (0..300).map(|i| (i % 7) as u8).collect();
        for len in [0usize, 1, 7, 8, 9, 15, 16, 17, 258] {
            for diff in 0..=len {
                let mut b = a[..len].to_vec();
                if diff < len {
                    b[diff] ^= 0x80;
                }
                assert_eq!(common_prefix(&a[..len], &b), diff, "{len} {diff}");
            }
        }
    }

    #[test]
    fn hash_stays_in_range() {
        for v in [[0u8; 3], [255; 3], [1, 2, 3]] {
            let mut buf = Box::new([0; BUF_PADDED]);
            buf[BUF_SIZE - 1..BUF_SIZE + 2].copy_from_slice(&v);
            assert!(hash3(&buf, BUF_SIZE - 1) < HASH_SIZE);
            assert!(hash3(&buf, 0) < HASH_SIZE);
        }
    }
}
